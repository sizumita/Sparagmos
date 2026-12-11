//! Proof battery for the `mem::swap` /
//! `ptr::swap_nonoverlapping` tranche of phase 2:
//! one of the two measured remainders that kept
//! `Builtin::MemSwap` and
//! `Builtin::SwapNonoverlapping` claimed is
//! cured here; the other is measured one level
//! deeper and stays open.
//!
//! The bodies exchange two regions through
//! `swap_nonoverlapping_bytes`' chunk loop. The
//! cured remainder is the bodies' own non-overlap
//! precondition: it prices its pointer captures
//! through the type-erased `*const ()` pointee,
//! and a bare `Vec` place priced with that leaf
//! used to denote the vector's element storage,
//! so two distinct `Vec` locals priced over
//! their buffers -- a few bytes apart in the
//! allocator's dense carve domain -- and a
//! header-sized range over each read as
//! overlapping: the guest aborted before the
//! exchange. The erased capture now names the
//! pointer's own target object, so a bare `Vec`
//! place prices at its header (slot) address
//! whatever the leaf, and the precondition's
//! arithmetic holds. The first test pins that
//! price in guest code (the erased price equals
//! the typed header price, differs from the
//! buffer price, and two headers price a full
//! header apart) in both configurations.
//!
//! The pointer-word remainder stays open, with
//! its mechanism measured one level deeper (the
//! registry records the full account): the byte
//! view's root-layout computation declines on a
//! pointer leaf, so no displaced access over a
//! `String` header is served at all. An
//! experimental pointer layout priced through
//! the address model opened the displaced reads
//! over both built forms of the header, but a
//! successful displaced read over a `String`
//! local leaves a following structural `len()`
//! reading an address word, and behind that wall
//! a displaced chunk write over a
//! pointer-carrying local does not reach the
//! store the structural reads observe, so the
//! body-served exchange is unfaithful past the
//! offset-zero word. A `Vec` value's header
//! positions also still denominate in the
//! element domain in the byte view. Both kinds
//! therefore stay claimed in both
//! configurations, and the models exchange the
//! whole values and agree with the native
//! compiler everywhere -- so the last test pins
//! the pair's surface, `mem::swap` and
//! `ptr::swap_nonoverlapping` over `Box`,
//! `String` and `Vec` values, as modelled in
//! both configurations.
//!
//! Each test writes a guest program and checks
//! the exact stdout it produces. The MIR sysroot
//! is a host artifact, not a repo one: the tests
//! locate it through `SPARAGMOS_MIR_SYSROOT`,
//! falling back to `~/sysroot-mir-1.100.0-rel`.
//! The default half always runs; the MIR half
//! runs where a sysroot is built (CI has none,
//! and its behaviour must stay the default one).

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

/// The pair's claimed surface, modelled in both
/// configurations: `mem::swap` and
/// `ptr::swap_nonoverlapping` over `Box`,
/// `String` and `Vec` values exchange the whole
/// values exactly as the native compiler does.
#[test]
fn swap_pair_surface_modelled() {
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
