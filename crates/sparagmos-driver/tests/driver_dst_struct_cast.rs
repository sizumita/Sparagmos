//! Regression battery for the #1283 follow-up
//! regression (Issue #1284): a pointer-to-pointer
//! cast between sibling DST wrappers over one
//! slice (`*const FooS<[u32]>` to
//! `*const BarS<[u32]>`) was lowered to the
//! data-pointer extraction the thin-target cast
//! uses, because the conversion judged the target
//! by its pointee kind alone and a DST struct
//! pointee is neither a slice, `str` nor a trait
//! object. The extraction dropped the metadata
//! word and stepped the base to the tail field's
//! position, where metadata recovery answers the
//! tail's own sized metadata (the unit value)
//! instead of the sequence length: reads through
//! the cast pointer stopped with a type mismatch
//! (expected `Uint(Usize)`, found unit), and the
//! rustc record
//! `tests/ui/cast/cast-rfc0401-vtable-kinds.rs`
//! failed in the official measurement. A cast
//! whose target is a fat pointer -- any unsized
//! pointee, DST structs included -- now keeps the
//! fat value whole, completing the judgement the
//! byte-string DST exclusion already stated.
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
        "sparagmos-driver-dstcast-{}-{tag}",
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

/// The cast between the sibling wrappers keeps
/// the tail's metadata: the length and the
/// elements read through the cast pointer are
/// the source slice's. On the regressed head the
/// length read stopped (the metadata recovered
/// at the stepped base was the unit value).
#[test]
fn sibling_wrapper_cast_keeps_tail_metadata() {
    assert_both(
        "sibling_wrapper_cast_keeps_tail_metadata",
        r##"#[repr(C)]
struct FooS<T: ?Sized>(T);
#[repr(C)]
struct BarS<T: ?Sized>(T);

fn foo_to_bar<T: ?Sized>(u: *const FooS<T>) -> *const BarS<T> {
    u as *const BarS<T>
}

fn main() {
    let s = FooS([0, 1, 2]);
    let u: &FooS<[u32]> = &s;
    let u: *const FooS<[u32]> = u;
    let bar_ref: *const BarS<[u32]> = foo_to_bar(u);
    let z: &BarS<[u32]> = unsafe { &*bar_ref };
    println!("len {}", z.0.len());
    println!("elems {} {} {}", z.0[0], z.0[1], z.0[2]);
}
"##,
        "len 3\nelems 0 1 2\n",
    );
}

/// The regressed rustc record's own shape: the
/// slice behind the cast pointer compares equal
/// to the array literal. On the regressed head
/// the equality stopped in value equality
/// (unsigned integer against tuple) and the run
/// reached the unconverted `assert_failed` call.
#[test]
fn sibling_wrapper_cast_slice_equality() {
    assert_both(
        "sibling_wrapper_cast_slice_equality",
        r##"#[repr(C)]
struct FooS<T: ?Sized>(T);
#[repr(C)]
struct BarS<T: ?Sized>(T);

fn foo_to_bar<T: ?Sized>(u: *const FooS<T>) -> *const BarS<T> {
    u as *const BarS<T>
}

fn main() {
    let s = FooS([0, 1, 2]);
    let u: &FooS<[u32]> = &s;
    let u: *const FooS<[u32]> = u;
    let bar_ref: *const BarS<[u32]> = foo_to_bar(u);
    let z: &BarS<[u32]> = unsafe { &*bar_ref };
    assert_eq!(&z.0, &[0, 1, 2]);
    println!("equal");
}
"##,
        "equal\n",
    );
}

/// The same judgement over a wrapper with a
/// sized prefix field before the slice tail: the
/// prefix field, the tail length and the tail
/// contents all read through the cast pointer.
#[test]
fn prefixed_dst_wrapper_cast() {
    assert_both(
        "prefixed_dst_wrapper_cast",
        r##"#[repr(C)]
struct PFoo<T: ?Sized>(u8, T);
#[repr(C)]
struct PBar<T: ?Sized>(u8, T);

fn cast<T: ?Sized>(u: *const PFoo<T>) -> *const PBar<T> {
    u as *const PBar<T>
}

fn main() {
    let s = PFoo(7, [10, 20, 30, 40]);
    let u: &PFoo<[u32]> = &s;
    let p: *const PBar<[u32]> = cast(u);
    let z: &PBar<[u32]> = unsafe { &*p };
    println!("head {}", z.0);
    println!("len {}", z.1.len());
    assert_eq!(&z.1, &[10, 20, 30, 40]);
    println!("tail equal");
}
"##,
        "head 7\nlen 4\ntail equal\n",
    );
}
