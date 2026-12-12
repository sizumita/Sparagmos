//! Proof battery for the `mem::swap` /
//! `ptr::swap_nonoverlapping` tranche of phase 2:
//! both measured remainders that kept
//! `Builtin::MemSwap` and
//! `Builtin::SwapNonoverlapping` claimed are
//! cured, and the pair retires under a MIR
//! sysroot.
//!
//! The bodies exchange two regions through
//! `swap_nonoverlapping_bytes`' chunk loop
//! (`MaybeUninit<[u8; N]>` chunk loads and stores
//! at displacements inside the elements'
//! storage). The first remainder was the bodies'
//! own non-overlap precondition: it prices its
//! pointer captures through the type-erased
//! `*const ()` pointee, and a bare `Vec` place
//! priced with that leaf used to denote the
//! vector's element storage, so two distinct
//! `Vec` locals priced over their buffers -- a
//! few bytes apart in the allocator's dense
//! carve domain -- and a header-sized range over
//! each read as overlapping: the guest aborted
//! before the exchange. The erased capture now
//! names the pointer's own target object, so a
//! bare `Vec` place prices at its header (slot)
//! address whatever the leaf, and the
//! precondition's arithmetic holds. The first
//! test pins that price in guest code (the
//! erased price equals the typed header price,
//! differs from the buffer price, and two
//! headers price a full header apart) in both
//! configurations.
//!
//! The second remainder was the pointer word
//! itself. The byte view now carries a pointer
//! leaf as its own byte kind -- its storage is
//! the address word, priced through the address
//! model, and a byte splice into a pointer slot
//! rebuilds the reference in its raw-address
//! form (an integer leaf of the same width
//! cannot stand in: a value constructed under
//! it holds an integer where the pointer
//! belongs, and a later dereference finds no
//! payload pointer). The field-layout reduction
//! and the stored form agree: a niche newtype's
//! field reduced to its scalar leaf is stored
//! under a one-field wrapper, and the byte
//! walks peel the wrapper on read and write.
//! Two frameless prices decline, by design: a
//! pointer the address model can only price by
//! interning the pointer value itself (an
//! identity slot, which resolves back to the
//! pointer, never to the pointee), and a
//! place-rooted pointer (its address is a frame
//! slot's, and whether the denoted value has a
//! byte image there depends on the slot
//! promotion the framed walk performs on
//! escape, which the frameless view cannot
//! perform or verify -- pricing one anyway is
//! what disturbed a `String` local's length
//! word in the earlier experiment: the
//! composition replaced a working place
//! reference with an address whose storage held
//! no image of the value). A `Vec` header's
//! chunk positions, which the pointer arithmetic
//! denominates in the root local's recorded
//! element size (`[Index(k), View, ..]`), are
//! respelled as the byte displacement they
//! count to in the byte view's position walks,
//! and a view span's root layout denominates a
//! bare ADT birth by the instance the target's
//! own evidence names (the root body's recorded
//! instance name, else the one instance
//! spanning the recorded size), so a program
//! holding several instances of one ADT no
//! longer leaves the header's field rows
//! unrecorded. With those judgements the
//! body-served exchange is exact over `String`,
//! `Vec` (byte- and wide-element), `Box` and
//! nested-header values, and a displaced read
//! and write across a header's pointer word is
//! observed by the structural reads that follow
//! it, which the tests below pin (in the
//! default configuration a guest's own
//! displaced access over a header still stops
//! at the value-boundary guard, as on the base
//! commit -- the bodies' service is what
//! retires).
//!
//! One property is recorded, not cured: the
//! header's stored buffer pointer and the
//! answer `Vec::as_ptr`'s claimed builtin
//! returns are two spellings of one buffer (an
//! allocation-rooted reference and a
//! place-rooted one) and price differently;
//! the contents are cross-visible in both
//! directions, and the body-served swap
//! preserves pointer-identity relationships
//! exactly. The byte view prices the stored
//! spelling, the only well-defined choice at
//! its layer.
//!
//! Each test writes a guest program and checks
//! the exact stdout it produces. The MIR sysroot
//! is a host artifact, not a repo one: the tests
//! locate it through `SPARAGMOS_MIR_SYSROOT`,
//! falling back to `~/sysroot-mir-1.100.0-rel`.
//! The default half always runs; the MIR half
//! runs where a sysroot is built (CI has none,
//! and its behaviour must stay the default one).
//! Under the MIR half the swap pair's bodies
//! serve the exchange; under the default half
//! the models do, and both agree with the
//! native compiler everywhere below.

#![cfg(unix)]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn driver_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_sparagmos-driver"))
}

/// The MIR sysroot to test against: the
/// `SPARAGMOS_MIR_SYSROOT` environment variable,
/// or the conventional build location when it
/// exists. `None` runs only the default half.
fn mir_sysroot() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("SPARAGMOS_MIR_SYSROOT") {
        let path = PathBuf::from(path);
        if path.is_dir() {
            return Some(path);
        }
    }
    let home = std::env::var("HOME").ok()?;
    let path = PathBuf::from(home).join("sysroot-mir-1.100.0-rel");
    path.is_dir().then_some(path)
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-memswap-{}-{tag}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Run the driver on the guest at `src`.
fn run_driver(src: &Path, cwd: &Path, extra: &[&str]) -> Output {
    Command::new(driver_bin())
        .arg("run")
        .arg(src)
        .args(extra)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("failed to run sparagmos-driver")
}

/// Write `src` as the guest in a fresh work
/// directory tagged `tag`, run it in one
/// configuration and return the raw output.
fn run_guest(tag: &str, src: &str, mir: Option<&PathBuf>) -> Output {
    let dir = temp_dir(tag);
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let guest = dir.join("guest.rs");
    std::fs::File::create(&guest)
        .unwrap()
        .write_all(src.as_bytes())
        .unwrap();
    match mir {
        None => run_driver(&guest, &work, &[]),
        Some(sysroot) => run_driver(
            &guest,
            &work,
            &["--mir-sysroot", sysroot.to_str().unwrap()],
        ),
    }
}

fn assert_output(tag: &str, out: &Output, expected: &str) {
    assert_eq!(
        out.status.code(),
        Some(0),
        "guest {tag} exited wrong: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "guest {tag} printed the wrong stdout"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "",
        "guest {tag} printed the wrong stderr"
    );
}

/// The guest runs to completion with exactly
/// `expected` on stdout and nothing on stderr,
/// under both the default configuration and a
/// MIR sysroot (when one is available).
fn assert_both(tag: &str, src: &str, expected: &str) {
    let out = run_guest(&format!("{tag}-default"), src, None);
    assert_output(&format!("{tag}/default"), &out, expected);
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_guest(&format!("{tag}-mir"), src, Some(&sysroot));
    assert_output(&format!("{tag}/mir"), &out, expected);
}

/// The non-overlap precondition's own pricing,
/// spelled out in guest code: two distinct `Vec`
/// locals priced through the type-erased
/// `*const ()` capture the precondition forms.
/// On the base commit the erased price is the
/// buffer's address (the typed and erased prices
/// differ, the erased price equals the buffer
/// price, and the two captures price a few bytes
/// apart); the erased capture now names the
/// header itself.
#[test]
fn vec_header_erased_price() {
    assert_both(
        "vec_header_erased_price",
        r##"fn main() {
    let v1: Vec<u8> = vec![1, 2, 3];
    let v2: Vec<u8> = vec![4, 5];
    let a = &v1 as *const Vec<u8> as *const ();
    let b = &v2 as *const Vec<u8> as *const ();
    let (a, b) = (a as usize, b as usize);
    println!(
        "erased==typed: {} diff>=24: {} erased==buffer: {}",
        a == (&v1 as *const Vec<u8> as usize),
        a.abs_diff(b) >= 24,
        a == (v1.as_ptr() as usize)
    );
}
"##,
        "erased==typed: true diff>=24: true erased==buffer: false\n",
    );
}

/// The pair's surface in both configurations:
/// `mem::swap` and `ptr::swap_nonoverlapping`
/// over `Box`, `String` and `Vec` values
/// exchange the whole values exactly as the
/// native compiler does -- served by the models
/// in the default configuration and by the
/// collected bodies under a MIR sysroot.
#[test]
fn swap_pair_surface() {
    assert_both(
        "swap_pair_surface_modelled",
        r##"fn main() {
    let mut x = Box::new(10u64);
    let mut y = Box::new(20u64);
    std::mem::swap(&mut x, &mut y);
    println!("box: {} {}", *x, *y);
    let mut s1 = String::from("aaa");
    let mut s2 = String::from("bbbbb");
    std::mem::swap(&mut s1, &mut s2);
    println!("str: {} {}", s1, s2);
    let mut v1: Vec<u8> = vec![1, 2, 3];
    let mut v2: Vec<u8> = vec![9, 8];
    std::mem::swap(&mut v1, &mut v2);
    println!("vec: {:?} {:?}", v1, v2);
    let mut w1: Vec<i32> = vec![100, 200, 300, 400];
    let mut w2: Vec<i32> = vec![7];
    unsafe {
        std::ptr::swap_nonoverlapping(&mut w1, &mut w2, 1);
    }
    println!("ptr: {:?} {:?}", w1, w2);
}
"##,
        "box: 20 10\nstr: bbbbb aaa\nvec: [9, 8] [1, 2, 3]\nptr: [7] [100, 200, 300, 400]\n",
    );
}

/// The chunk loop over a `Vec` whose elements
/// are wider than a byte: the pointer arithmetic
/// denominates the header's chunk positions in
/// the root local's recorded element size, and
/// the byte view respells them as the byte
/// displacements they count to. On the base
/// commit the exchange stops with an element
/// index past the end of the stored header.
#[test]
fn swap_vec_wide_elements() {
    assert_both(
        "swap_vec_wide_elements",
        r##"fn main() {
    let mut a: Vec<i32> = vec![1, 2, 3];
    let mut b: Vec<i32> = vec![9, 8, 7, 6, 5];
    std::mem::swap(&mut a, &mut b);
    println!("a: {:?} b: {:?}", a, b);
    let mut c: Vec<u64> = vec![100, 200];
    let mut d: Vec<u64> = vec![7, 8, 9, 10];
    std::mem::swap(&mut c, &mut d);
    println!("c: {:?} d: {:?}", c, d);
}
"##,
        "a: [9, 8, 7, 6, 5] b: [1, 2, 3]\nc: [7, 8, 9, 10] d: [100, 200]\n",
    );
}

/// The exchange over a `Vec` of header values:
/// the outer header's words move as bytes, and
/// the inner headers' contents read back
/// exactly through the structural paths.
#[test]
fn swap_vec_of_strings() {
    assert_both(
        "swap_vec_of_strings",
        r##"fn main() {
    let mut a: Vec<String> = vec![String::from("hello"), String::from("w")];
    let mut b: Vec<String> = vec![String::from("xyz")];
    std::mem::swap(&mut a, &mut b);
    println!("a: {:?} b: {:?}", a, b);
}
"##,
        "a: [\"xyz\"] b: [\"hello\", \"w\"]\n",
    );
}

/// A displaced read and write across a header's
/// pointer word, under a MIR sysroot: the
/// pointer word of one `String`'s header is
/// copied into another's through byte-displaced
/// raw pointers, and the structural reads that
/// follow observe the new buffer exactly. On
/// the base commit the displaced read over the
/// pointer word stops at the value boundary in
/// both configurations. In the default
/// configuration the guest's own displaced
/// access still stops there -- the boundary the
/// modelled surface keeps for raw displaced
/// accesses, unchanged by this tranche; what
/// retires is the bodies' service under a MIR
/// sysroot, where the same access is the swap
/// chunk loop's own shape.
#[test]
fn displaced_pointer_word_roundtrip() {
    let src = r##"fn main() {
    let a = String::from("hello");
    let mut b = String::from("world!");
    unsafe {
        let ap = &a as *const String as *const u8;
        let bp = &mut b as *mut String as *mut u8;
        let word = *(ap.add(8) as *const usize);
        *(bp.add(8) as *mut usize) = word;
        let len = *(ap.add(16) as *const usize);
        *(bp.add(16) as *mut usize) = len;
    }
    std::mem::forget(a);
    println!("b: {} len: {}", b, b.len());
}
"##;
    // The default half stops at the displaced
    // access, as on the base commit.
    let out = run_guest(
        "displaced_pointer_word_roundtrip-default",
        src,
        None,
    );
    assert_eq!(out.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(
            "read through a pointer displaced 8 bytes \
             from a value boundary"
        ),
        "default half stopped elsewhere: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    // The MIR half serves the round trip.
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_guest(
        "displaced_pointer_word_roundtrip-mir",
        src,
        Some(&sysroot),
    );
    assert_output(
        "displaced_pointer_word_roundtrip/mir",
        &out,
        "b: hello len: 5\n",
    );
}
/// A constant array's element 0, borrowed as a
/// `Display` argument: the element pointer the
/// borrow forms is flattened to the interned
/// aggregate's base address on its way through
/// the format machinery's raw data pointer, and
/// the typed read at that address denotes the
/// aggregate's first component, not the whole
/// aggregate. On the base commit the MIR half
/// stops with a type mismatch in assignment
/// (expected `Int(I32)`, found tuple); the
/// default half serves the modelled surface.
/// Element 1 and a by-value read of element 0
/// passed all along.
#[test]
fn const_array_first_element_display() {
    assert_both(
        "const_array_first_element_display",
        r##"fn main() { let s = format!("{}", [3, 1, 4, 0, 2][0]); println!("{}", s); }
"##,
        "3\n",
    );
    assert_both(
        "const_array_first_element_println",
        r##"fn main() { println!("{}", [3, 1, 4, 0, 2][0]); }
"##,
        "3\n",
    );
}
