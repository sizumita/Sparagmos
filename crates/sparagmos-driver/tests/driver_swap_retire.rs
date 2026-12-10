//! Proof battery for the swap / rotation tranche of
//! phase 2: the byte-chunk denomination the swap
//! machinery of `core::ptr` stands on, and the
//! retirement of the slice rotation claim
//! (`Builtin::PtrRotate`) under a MIR sysroot.
//!
//! The collected body of `ptr::swap_nonoverlapping`
//! (and with it `mem::swap`, whose body is the
//! typed intrinsic) exchanges regions through
//! `swap_nonoverlapping_bytes`: `MaybeUninit<[u8; N]>`
//! chunk loads and stores at byte displacements
//! inside element-shaped storage. The pointer
//! formation that produces a chunk target casts
//! through `*mut u8`, so the displacement the walk
//! recorded denominates in the birth type's
//! elements, and the access executed structurally
//! against the whole value: chunk zero exchanged
//! the whole values, each later chunk exchanged
//! one field back, and only the first eight bytes
//! stayed swapped. The byte view now records the
//! denomination such a dereference denotes -- a
//! byte-chunk pointee (a byte array, or a
//! `MaybeUninit` of one, read off the instance the
//! executing body names) regroups the storage in
//! bytes whatever stepped type the walk recorded --
//! and prices spans and layouts in bytes over
//! tuple storage as it already did over ADT
//! storage, constructing and extracting the
//! `MaybeUninit` values through their payloads.
//! Over scalar-shaped storage the body-served
//! exchange is now exact, which the first test
//! below pins through a guest-written replica of
//! the chunk exchange (no claim serves guest code,
//! so the replica runs the machinery itself in
//! both configurations).
//!
//! The rotation branches stand on the same
//! exchange: with the denomination in place, the
//! conversion diversion that claims
//! `ptr_rotate_gcd` / `ptr_rotate_swap` disengages
//! under a MIR sysroot and the branches' bodies
//! serve the rotation there, so the `PtrRotate`
//! claim retires in that configuration (the
//! diversion alone carries the retirement; the
//! names stay out of `mir_std_retires_claim`,
//! where retiring them is measured to change the
//! service of the text rotation composition). The
//! second test pins the rotation surface -- the
//! gcd and swap branches over words, bytes, text
//! and wide elements, the memmove branch
//! alongside, the subslice, no-op and ZST
//! spellings -- at the native output in both
//! configurations.
//!
//! The swap pair itself stays claimed in both
//! configurations, for two measured remainders
//! the registry records: a chunk spanning a
//! handle's pointer word cannot be byte-priced,
//! because a pointer leaf has no byte image in
//! value-form storage (a `String` element's first
//! chunk stops at the displaced read past its
//! pointer word), and a `Vec` value is the
//! element-sequence fiction whose locals price in
//! the identity domain at sub-header spacing, so
//! the bodies' own non-overlap precondition
//! judges two distinct `Vec` locals overlapping
//! and the guest aborts before the exchange. The
//! models exchange the whole values and agree
//! with the native compiler everywhere, so the
//! remaining tests pin the swap surface -- wide
//! scalar elements and tails, and the
//! handle-carrying elements -- as modelled in
//! both configurations. (The guest replica's own
//! formation has one further measured boundary,
//! not a body remainder: a byte pointer passed
//! through guest call layers over a
//! padding-bearing tuple stops at the displaced
//! read the bodies' own formation serves; the
//! replica below stays on the shapes it serves
//! exactly.)
//!
//! Each test writes a guest program, runs it
//! under the default configuration and under
//! `--mir-sysroot` and checks the exact stdout
//! both runs produce. The MIR sysroot is a host
//! artifact, not a repo one: the tests locate it
//! through `SPARAGMOS_MIR_SYSROOT`, falling back
//! to `~/sysroot-mir-1.100.0-rel`. The default
//! half always runs; the MIR half runs where a
//! sysroot is built (CI has none, and its
//! behaviour must stay the default one).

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
        "sparagmos-driver-swap-{}-{tag}",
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

/// The guest runs to completion with exactly
/// `expected` on stdout and nothing on stderr,
/// under both the default configuration and a
/// MIR sysroot (when one is available).
fn assert_both(tag: &str, src: &str, expected: &str) {
    let out = run_guest(&format!("{tag}-default"), src, None);
    assert_eq!(
        out.status.code(),
        Some(0),
        "guest {tag}/default exited wrong: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "guest {tag}/default printed the wrong stdout"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "",
        "guest {tag}/default printed the wrong stderr"
    );
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_guest(&format!("{tag}-mir"), src, Some(&sysroot));
    assert_eq!(
        out.status.code(),
        Some(0),
        "guest {tag}/mir exited wrong: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "guest {tag}/mir printed the wrong stdout"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "",
        "guest {tag}/mir printed the wrong stderr"
    );
}

/// The chunk exchange itself, written out in the
/// guest so no claim serves it: 8-byte
/// `MaybeUninit` chunks over pointers cast through
/// `*mut u8`, then the shrinking-chunk tail the
/// body's short-swap helper forms. On the base
/// commit the multi-chunk shapes exchange only
/// their first eight bytes in both configurations;
/// the denomination fix makes the replica exact.
#[test]
fn guest_chunk_exchange() {
    assert_both("guest_chunk_exchange", r##"use std::mem::MaybeUninit;

fn swap_chunk<const N: usize>(x: *mut u8, y: *mut u8, i: usize) {
    unsafe {
        let cx = x.add(i) as *mut MaybeUninit<[u8; N]>;
        let cy = y.add(i) as *mut MaybeUninit<[u8; N]>;
        let a = *cx;
        let b = *cy;
        *cx = b;
        *cy = a;
    }
}

fn swap_bytes(x: *mut u8, y: *mut u8, n: usize) {
    unsafe {
        let mut i = 0;
        while i + 8 <= n {
            swap_chunk::<8>(x, y, i);
            i += 8;
        }
        if i + 4 <= n {
            swap_chunk::<4>(x, y, i);
            i += 4;
        }
        if i + 2 <= n {
            swap_chunk::<2>(x, y, i);
            i += 2;
        }
        if i < n {
            swap_chunk::<1>(x, y, i);
        }
    }
}

fn swap_vals<T>(a: &mut T, b: &mut T) {
    swap_bytes(
        a as *mut T as *mut u8,
        b as *mut T as *mut u8,
        std::mem::size_of::<T>(),
    );
}

#[derive(Debug)]
struct S12(u32, u32, u32);

fn main() {
    let mut t1 = (10u64, 20u64, 30u64);
    let mut t2 = (40u64, 50u64, 60u64);
    swap_vals(&mut t1, &mut t2);
    println!("tuple3: {:?} {:?}", t1, t2);
    let mut a = [[1u64, 2, 3, 4], [5, 6, 7, 8]];
    let mut b = [[9u64, 10, 11, 12], [13, 14, 15, 16]];
    swap_bytes(a.as_mut_ptr() as *mut u8, b.as_mut_ptr() as *mut u8, 64);
    println!("arr2d: {:?} {:?}", a, b);
    let mut s1 = S12(1, 2, 3);
    let mut s2 = S12(9, 8, 7);
    swap_vals(&mut s1, &mut s2);
    println!("s12: {:?} {:?}", s1, s2);
    let mut u1: u128 = 111;
    let mut u2: u128 = 222;
    swap_vals(&mut u1, &mut u2);
    println!("u128: {} {}", u1, u2);
}
"##, r#"tuple3: (40, 50, 60) (10, 20, 30)
arr2d: [[9, 10, 11, 12], [13, 14, 15, 16]] [[1, 2, 3, 4], [5, 6, 7, 8]]
s12: S12(9, 8, 7) S12(1, 2, 3)
u128: 222 111
"#);
}

/// The rotation surface: under a MIR sysroot the
/// conversion diversion disengages and the
/// branches' bodies serve every shape below; the
/// default configuration serves the same output
/// through the model. The gcd branch (word and
/// wide elements, text), the swap branch (bytes),
/// the memmove branch (the array rotation), the
/// subslice, no-op and ZST spellings.
#[test]
fn ptr_rotate_retires() {
    assert_both("ptr_rotate_retires", r##"fn main() {
    let mut v: Vec<u64> = (1..=12).collect();
    v.rotate_left(8);
    println!("rotl8: {:?}", v);
    v.rotate_right(5);
    println!("rotr5: {:?}", v);
    let mut a = [1u32, 2, 3, 4, 5, 6, 7, 8, 9];
    a.rotate_left(6);
    println!("arr rotl6: {:?}", a);
    let mut b: Vec<u8> = (0..30u8).collect();
    b.rotate_left(12);
    println!("swap30: {:?}", b);
    let mut w: Vec<[u64; 5]> = (0..30u64).map(|i| [i, i, i, i, i]).collect();
    w.rotate_left(7);
    println!("big-elem gcd: {} {} {}", w[0][0], w[23][0], w[24][0]);
    let mut s: Vec<String> = (0..30).map(|i| format!("s{i}")).collect();
    s.rotate_left(12);
    println!("str rot: {} {} {}", s[0], s[18], s[29]);
    let mut z: Vec<()> = vec![(); 10];
    z.rotate_left(3);
    println!("zst: {}", z.len());
    let mut one = vec![42];
    one.rotate_left(1);
    println!("one: {:?}", one);
    let mut e: Vec<u8> = Vec::new();
    e.rotate_left(0);
    println!("empty: {:?}", e);
    let mut sub = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
    sub[2..8].rotate_left(2);
    println!("subslice: {:?}", sub);
}
"##, r#"rotl8: [9, 10, 11, 12, 1, 2, 3, 4, 5, 6, 7, 8]
rotr5: [4, 5, 6, 7, 8, 9, 10, 11, 12, 1, 2, 3]
arr rotl6: [7, 8, 9, 1, 2, 3, 4, 5, 6]
swap30: [12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]
big-elem gcd: 7 0 1
str rot: s12 s0 s11
zst: 10
one: [42]
empty: []
subslice: [0, 1, 4, 5, 6, 7, 2, 3, 8, 9]
"#);
}

/// The wide scalar swap surface -- elements of
/// several chunks, chunk tails, mixed and padded
/// tuples, the count spellings -- pinned as
/// modelled in both configurations (the bodies
/// now exchange this surface exactly too; the
/// claim stays for the handle remainders below).
#[test]
fn swap_wide_scalar_surface_modelled() {
    assert_both("swap_wide_scalar_surface_modelled", r##"#[derive(Debug)]
struct S12(u32, u32, u32);
#[derive(Debug)]
struct S24(u64, u64, u64);
fn main() {
    let mut s1 = S12(1, 2, 3);
    let mut s2 = S12(9, 8, 7);
    std::mem::swap(&mut s1, &mut s2);
    println!("s12: {:?} {:?}", s1, s2);
    let mut t1 = (10u64, 20u64, 30u32);
    let mut t2 = (40u64, 50u64, 60u32);
    std::mem::swap(&mut t1, &mut t2);
    println!("t20: {:?} {:?}", t1, t2);
    let mut u1: u128 = 111;
    let mut u2: u128 = 222;
    std::mem::swap(&mut u1, &mut u2);
    println!("u128: {} {}", u1, u2);
    let mut r1 = S24(1, 2, 3);
    let mut r2 = S24(9, 8, 7);
    unsafe {
        std::ptr::swap_nonoverlapping(&mut r1, &mut r2, 1);
    }
    println!("s24: {:?} {:?}", r1, r2);
    let mut a = [1u64, 2, 3, 4, 5];
    let mut b = [6u64, 7, 8, 9, 10];
    unsafe {
        std::ptr::swap_nonoverlapping(a.as_mut_ptr(), b.as_mut_ptr(), 0);
        println!("count0: {:?} {:?}", a, b);
        std::ptr::swap_nonoverlapping(a.as_mut_ptr(), b.as_mut_ptr(), 3);
        println!("count3: {:?} {:?}", a, b);
    }
    let mut p1 = (1u8, 2u8);
    let mut p2 = (9u8, 8u8);
    std::mem::swap(&mut p1, &mut p2);
    println!("tiny: {:?} {:?}", p1, p2);
    let mut q1 = 100u8;
    let mut q2 = 200u8;
    std::mem::swap(&mut q1, &mut q2);
    println!("one: {} {}", q1, q2);
    let mut f1 = (1.5f64, true);
    let mut f2 = (2.5f64, false);
    std::mem::swap(&mut f1, &mut f2);
    println!("pad: {:?} {:?}", f1, f2);
}
"##, r#"s12: S12(9, 8, 7) S12(1, 2, 3)
t20: (40, 50, 60) (10, 20, 30)
u128: 222 111
s24: S24(9, 8, 7) S24(1, 2, 3)
count0: [1, 2, 3, 4, 5] [6, 7, 8, 9, 10]
count3: [6, 7, 8, 4, 5] [1, 2, 3, 9, 10]
tiny: (9, 8) (1, 2)
one: 200 100
pad: (2.5, false) (1.5, true)
"#);
}

/// The handle-carrying swap surface -- the
/// measured remainder that keeps the pair
/// claimed: text, vectors, boxed contents and
/// handle elements exchange whole under the
/// models in both configurations.
#[test]
fn swap_handle_surface_modelled() {
    assert_both("swap_handle_surface_modelled", r##"fn main() {
    let mut s1 = String::from("aaa");
    let mut s2 = String::from("bbbbb");
    std::mem::swap(&mut s1, &mut s2);
    println!("str swap: {} {}", s1, s2);
    let mut v1 = vec![1u8, 2, 3];
    let mut v2 = vec![9u8, 8];
    std::mem::swap(&mut v1, &mut v2);
    println!("vec swap: {:?} {:?}", v1, v2);
    let mut b1 = Box::new(String::from("boxed1"));
    let mut b2 = Box::new(String::from("boxed2"));
    std::mem::swap(&mut b1, &mut b2);
    println!("box swap: {} {}", b1, b2);
    let mut a1 = [String::from("a"), String::from("bb")];
    let mut a2 = [String::from("ccc"), String::from("dddd")];
    unsafe {
        std::ptr::swap_nonoverlapping(a1.as_mut_ptr(), a2.as_mut_ptr(), 2);
    }
    println!("arr str: {:?} {:?}", a1, a2);
    let mut big1: Vec<i32> = (0..100).collect();
    let mut big2: Vec<i32> = (1000..1100).collect();
    unsafe {
        std::ptr::swap_nonoverlapping(big1.as_mut_ptr(), big2.as_mut_ptr(), 100);
    }
    println!("vec elems: {} {} {} {}", big1[0], big1[99], big2[0], big2[99]);
}
"##, r#"str swap: bbbbb aaa
vec swap: [9, 8] [1, 2, 3]
box swap: boxed2 boxed1
arr str: ["ccc", "dddd"] ["a", "bb"]
vec elems: 1000 1099 0 99
"#);
}
