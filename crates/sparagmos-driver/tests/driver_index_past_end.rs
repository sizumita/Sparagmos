//! "Index past the end of the stored value" denomination
//! tests: build small fixture programs in a temp dir, execute
//! them with `sparagmos-driver run`, and check the exit-code
//! contract (0 = normal termination, 101 = guest panic,
//! 2 = could not convert/execute, with the reason on stderr).
//!
//! Three positions at or past a stored value's end are
//! covered, one per shape the census grouped under this
//! failure:
//!
//! * An empty slice formed over a dangling pointer: its
//!   element-0 position is the base pointer itself, so the
//!   data pointer extracted from the slice equals the
//!   dangling pointer it was formed from, in const, static
//!   and runtime forms alike. Before the fix the position
//!   priced as a synthetic slot of the fat value (a hash of
//!   it) and the equality assert fell into an index-0 /
//!   length-0 projection failure while formatting.
//! * The NUL byte one past a C string's last character,
//!   read through a raw-parts slice whose length covers
//!   the terminator (the `Location::file` shape: the
//!   filename allocation is NUL-terminated). Before the
//!   fix the read stopped with "index N past the end of
//!   the stored value" at exactly the string's length.
//! * A byte-denominated copy over a wider-element stored
//!   array (the `_mm_loadu_si128` shape: `copy_nonoverlapping`
//!   in bytes over an `[i32; 4]`): a byte position is not
//!   an element position, so the copy's reads denominate
//!   through the storage's byte view. Before the fix the
//!   byte index priced as an element index and the copy
//!   ran past the stored value at the array's length.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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

fn fixture(dir: &Path, name: &str, src: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, src).unwrap();
    path
}

fn run_driver(src: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .output()
        .expect("failed to run sparagmos-driver")
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-index-past-end-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

fn run_ok(tag: &str, name: &str, src: &str) -> String {
    let dir = temp_dir(tag);
    let path = fixture(&dir, name, src);
    let out = run_driver(&path);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "fixture must run to completion; stderr={stderr}"
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The issue-105536 shape: an empty slice over a dangling
/// pointer, in const, static and runtime forms; every data
/// pointer extracted from it is the dangling pointer.
#[test]
fn empty_slice_data_ptr_equals_dangling() {
    run_ok(
        "empty-slice-ptr-eq",
        "empty_slice_ptr_eq.rs",
        r#"use std::ptr::NonNull;
use std::slice::from_raw_parts;

const PTR_U8: *const u8 = NonNull::dangling().as_ptr();
const CONST_U8_REF: &[u8] = unsafe { from_raw_parts(PTR_U8, 0) };
const CONST_U8_PTR: *const u8 = unsafe { from_raw_parts(PTR_U8, 0).as_ptr() };
static STATIC_U8_REF: &[u8] = unsafe { from_raw_parts(PTR_U8, 0) };

const PTR_U16: *const u16 = NonNull::dangling().as_ptr();
const CONST_U16_REF: &[u16] = unsafe { from_raw_parts(PTR_U16, 0) };

const fn const_u8_fn() -> &'static [u8] {
    unsafe { from_raw_parts(PTR_U8, 0) }
}

fn main() {
    let ptr_u8 = unsafe { from_raw_parts(PTR_U8, 0) }.as_ptr();
    let ptr_u16 = unsafe { from_raw_parts(PTR_U16, 0) }.as_ptr();

    assert_eq!(ptr_u8, PTR_U8);
    assert_eq!(ptr_u8, CONST_U8_PTR);
    assert_eq!(ptr_u8, const_u8_fn().as_ptr());
    assert_eq!(ptr_u8, STATIC_U8_REF.as_ptr());
    assert_eq!(ptr_u16, CONST_U16_REF.as_ptr());
    assert_eq!(ptr_u8, CONST_U8_REF.as_ptr());
}
"#,
    );
}

/// The byte at a C string's length, over a raw-parts slice
/// whose length covers the terminator, is the NUL the
/// allocation ends with.
#[test]
fn cstr_terminator_byte_at_length() {
    run_ok(
        "cstr-terminator",
        "cstr_terminator.rs",
        r#"use std::ffi::CStr;

fn main() {
    let cs = unsafe { CStr::from_bytes_with_nul_unchecked(b"hello\0") };
    // Directly through the CStr's own pointer at its length.
    let direct = unsafe { *cs.as_ptr().add(5) };
    assert_eq!(direct, 0);
    // Through a raw-parts slice one longer than the string:
    // the byte at the string's length is the terminator.
    let bytes = unsafe { std::slice::from_raw_parts(cs.as_ptr() as *const u8, 6) };
    assert_eq!(bytes[4], b'o');
    assert_eq!(bytes[5], 0);
}
"#,
    );
}

/// The `_mm_loadu_si128` shape: a byte-denominated
/// `copy_nonoverlapping` over a stored `[i32; 4]`, round
/// tripped through a store and an equality mask.
#[test]
fn simd_load_byte_copy_over_wider_elements() {
    run_ok(
        "simd-load-copy",
        "simd_load_copy.rs",
        r#"use std::arch::x86_64::*;

fn main() {
    let x = [0i32, 1, 2, 3];
    let v = unsafe { _mm_loadu_si128(&x as *const _ as *const _) };
    let mut out = [0i32; 4];
    unsafe { _mm_storeu_si128(out.as_mut_ptr() as *mut _, v) };
    assert_eq!(out, [0, 1, 2, 3]);
    let w = unsafe { _mm_cmpeq_epi32(v, v) };
    let m = unsafe { _mm_movemask_ps(std::mem::transmute(w)) };
    assert_eq!(m, 0b1111);
}
"#,
    );
}
