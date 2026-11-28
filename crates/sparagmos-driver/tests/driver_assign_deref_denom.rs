//! Run-mode tests for assignment / dereference consumers
//! whose value arrives denominated as a reference-shaped
//! source in another form (Issue #513, census B-2 remainder):
//!
//! - A pointer-typed place receiving a bare integer: an
//!   extern function declared with two signatures whose
//!   returns share one symbol (the modelled FFI helper
//!   returns the integer its C definition returns, whichever
//!   signature the call site declared -- `*const u8` in one
//!   declaration, `isize` in the other), and the same shape
//!   with an unsigned return stored into a `*mut c_void`
//!   place. On the base tree both stop with `type mismatch
//!   in assignment: expected Ref(..), found signed/unsigned
//!   integer`.
//! - A `CoerceUnsized` wrapper aggregate whose `dyn` field
//!   changes bounds or is erased: the unsizing coercion used
//!   to wrap the whole aggregate as a trait object's base,
//!   so a field projection on the coerced wrapper stopped
//!   with `type mismatch in dereference: expected reference,
//!   found ADT value`, and the generic form stopped at the
//!   store of the field into its trait-object place. The
//!   coercion now rebuilds the aggregate with the one `dyn`
//!   field unsized, as the slice unsizing already did.
//!
//! Every program here runs end to end through
//! `sparagmos-driver run` and pins its exact stdout.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn fixture(dir: &Path, name: &str, src: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, src).unwrap();
    path
}

fn run_driver(src: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .env("RUSTC_BOOTSTRAP", "1")
        .output()
        .expect("failed to run sparagmos-driver")
}

/// Fixture directories this test process created under the
/// system temp directory, removed when the process exits.
/// Tests spawn the driver per case and used to leave every
/// fixture directory behind (#537); the registry keeps the
/// per-test `temp_dir` shape and sweeps at exit instead.
static SCRATCH_DIRS: std::sync::Mutex<Vec<std::path::PathBuf>> =
    std::sync::Mutex::new(Vec::new());

fn register_scratch_dir(dir: &std::path::Path) {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| unsafe {
        let _ = libc::atexit(remove_scratch_dirs);
    });
    if let Ok(mut dirs) = SCRATCH_DIRS.lock() {
        if !dirs.iter().any(|d| d == dir) {
            dirs.push(dir.to_path_buf());
        }
    }
}

extern "C" fn remove_scratch_dirs() {
    if let Ok(dirs) = SCRATCH_DIRS.try_lock() {
        for dir in dirs.iter() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-add-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

fn run_ok(tag: &str, src: &str, expected_stdout: &str) {
    let dir = temp_dir(tag);
    let src_path = fixture(&dir, "case.rs", src);
    let out = run_driver(&src_path);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "case {tag} must run to completion; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected_stdout,
        "case {tag} stdout mismatch; stderr={stderr}"
    );
}

/// The `foreign-dupe` shape: one extern symbol declared as
/// returning `isize` in one module and `*const u8` in
/// another; the modelled helper returns the integer, and
/// the pointer-declared call site stores it into a
/// `*const u8` place.
#[test]
fn extern_dupe_signed_return_into_pointer_place() {
    run_ok(
        "dupe-signed",
        r#"
mod rustrt {
    extern "C" {
        pub fn rust_get_test_int() -> isize;
    }
}
mod rustrt3 {
    extern "C" {
        pub fn rust_get_test_int() -> *const u8;
    }
}
pub fn main() {
    unsafe {
        let x = rustrt::rust_get_test_int();
        assert_eq!(x as *const u8, rustrt3::rust_get_test_int());
        println!("ok {}", x);
    }
}
"#,
        "ok 1\n",
    );
}

/// The `win-proc-thread-attributes` signature: an unsigned
/// integer value stored into a `*mut c_void` place (one
/// extern symbol declared with both return types).
#[test]
fn extern_dupe_unsigned_return_into_c_void_place() {
    run_ok(
        "dupe-void",
        r#"
mod a {
    extern "C" {
        pub fn rust_dbg_extern_identity_u64(x: u64) -> u64;
    }
}
mod b {
    use std::ffi::c_void;
    extern "C" {
        pub fn rust_dbg_extern_identity_u64(x: u64) -> *mut c_void;
    }
}
pub fn main() {
    unsafe {
        let p = b::rust_dbg_extern_identity_u64(0);
        assert!(p.is_null());
        let _q = a::rust_dbg_extern_identity_u64(7);
        println!("void ok");
    }
}
"#,
        "void ok\n",
    );
}

const WRAPPER_HELPERS: &str = r#"
#![feature(coerce_unsized, unsize)]
use std::marker::Unsize;
use std::ops::CoerceUnsized;

fn square(a: u32) -> u32 {
    a * a
}

struct PtrWrapper<'a, T: 'a + ?Sized>(u32, u32, (), &'a T);
impl<'a, T: ?Sized + Unsize<U>, U: ?Sized> CoerceUnsized<PtrWrapper<'a, U>>
    for PtrWrapper<'a, T>
{
}

struct TrivPtrWrapper<'a, T: 'a + ?Sized>(&'a T);
impl<'a, T: ?Sized + Unsize<U>, U: ?Sized> CoerceUnsized<TrivPtrWrapper<'a, U>>
    for TrivPtrWrapper<'a, T>
{
}

fn coerce_fat_ptr_wrapper(
    p: PtrWrapper<dyn Fn(u32) -> u32 + Send>,
) -> PtrWrapper<dyn Fn(u32) -> u32> {
    p
}

fn coerce_ptr_wrapper_poly<'a, T, Trait: ?Sized>(
    p: PtrWrapper<'a, T>,
) -> PtrWrapper<'a, Trait>
where
    PtrWrapper<'a, T>: CoerceUnsized<PtrWrapper<'a, Trait>>,
{
    p
}

fn coerce_sized(
    p: PtrWrapper<fn(u32) -> u32>,
) -> PtrWrapper<dyn Fn(u32) -> u32> {
    p
}

fn coerce_triv(
    p: TrivPtrWrapper<fn(u32) -> u32>,
) -> TrivPtrWrapper<dyn Fn(u32) -> u32> {
    p
}
"#;

/// The `mir_coercions` fat-wrapper case: the field already
/// holds a trait object and only its bounds change
/// (`dyn Fn + Send` to `dyn Fn`); projecting and calling
/// the field of the coerced wrapper must work.
#[test]
fn wrapper_dyn_field_rebounds_and_calls() {
    run_ok(
        "wrapper-rebounds",
        &format!(
            r#"{WRAPPER_HELPERS}
fn main() {{
    let square_local: fn(u32) -> u32 = square;
    let z = coerce_fat_ptr_wrapper(PtrWrapper(2, 3, (), &square_local));
    assert_eq!(z.0, 2);
    assert_eq!((z.3)(6), 36);
    println!("fat ok");
}}
"#
        ),
        "fat ok\n",
    );
}

/// The generic form of the same wrapper coercion: the
/// coercion is decided inside a generic function over the
/// source pointee type.
#[test]
fn wrapper_dyn_field_generic_coercion_calls() {
    run_ok(
        "wrapper-poly",
        &format!(
            r#"{WRAPPER_HELPERS}
fn main() {{
    let square_local: fn(u32) -> u32 = square;
    let z: PtrWrapper<dyn Fn(u32) -> u32> =
        coerce_ptr_wrapper_poly(PtrWrapper(2, 3, (), &square_local));
    assert_eq!((z.3)(6), 36);
    println!("poly ok");
}}
"#
        ),
        "poly ok\n",
    );
}

/// A sized field erased to a trait object through the
/// wrapper, in both the multi-field and the one-field
/// wrapper shapes.
#[test]
fn wrapper_dyn_field_fresh_erasure_calls() {
    run_ok(
        "wrapper-sized",
        &format!(
            r#"{WRAPPER_HELPERS}
fn main() {{
    let square_local: fn(u32) -> u32 = square;
    let z = coerce_sized(PtrWrapper(2, 3, (), &square_local));
    assert_eq!((z.3)(6), 36);
    let w = coerce_triv(TrivPtrWrapper(&square_local));
    assert_eq!((w.0)(7), 49);
    println!("sized ok");
}}
"#
        ),
        "sized ok\n",
    );
}
