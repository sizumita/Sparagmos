//! Byte copies at a windowed element position: build small
//! fixture programs in a temp dir, execute them with
//! `sparagmos-driver run`, and check the exit-code contract
//! (0 = normal termination, 101 = guest panic, 2 = could not
//! convert/execute, with the reason on stderr).
//!
//! A bulk byte copy whose source pointer denotes an element
//! reached through a window into wider storage -- the
//! `array::map` shape, where each element moves through the
//! map machinery's storage into the closure that forms the
//! copy (a vector load at a mask builder's start in teddy's
//! `SlimMaskBuilder::build` is the census shape) -- spells
//! the source as an element of the window, so the sequence
//! paths denominate the copy's byte units in the window's
//! elements and stop at the window's length although the
//! storage the pointer denotes holds the whole copy. The
//! copy now falls back to the source root's own byte image
//! (the root value's byte leaves in storage order, at the
//! target's value-determined offset within it) and moves
//! the bytes as the destination's byte units.
//!
//! The controls pin the fallback's edges: a copy ranging
//! past the stored value the pointer denotes still stops
//! at that value's end, and a copy out of uninitialised
//! storage still stops as an uninitialised read -- the
//! image is composed only from initialised byte leaves
//! the values themselves determine.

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
        "sparagmos-driver-window-byte-copy-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

fn run_ok(tag: &str, name: &str, src: &str) {
    let dir = temp_dir(tag);
    let path = fixture(&dir, name, src);
    let out = run_driver(&path);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "fixture must run to completion; stderr={stderr}"
    );
}

fn run_stops(tag: &str, name: &str, src: &str, reason: &str) {
    let dir = temp_dir(tag);
    let path = fixture(&dir, name, src);
    let out = run_driver(&path);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(2),
        "fixture must stop as unexecutable; stderr={stderr}"
    );
    assert!(
        stderr.contains(reason),
        "stop reason must name {reason:?}; stderr={stderr}"
    );
}

/// The windowed-element byte copy: a sixteen-byte
/// `copy_nonoverlapping` formed at the start of an element
/// that reaches the closure through `array::map`'s storage.
/// Before the fix the copy's second byte unit priced as the
/// storage's second element and the run stopped with
/// "index 1 past the end of the stored value (length 1)".
#[test]
fn byte_copy_at_windowed_element() {
    run_ok(
        "windowed-element-copy",
        "windowed_element_copy.rs",
        r#"struct Blk {
    lo: [u8; 32],
    hi: [u8; 32],
}

fn blk(base: u8) -> Blk {
    let mut lo = [0u8; 32];
    let mut hi = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        lo[i] = base + i as u8;
        hi[i] = base + 64 + i as u8;
        i += 1;
    }
    Blk { lo, hi }
}

fn main() {
    let arr = [blk(7)];
    // The array::map shape: the element moves through the
    // map machinery's storage into the closure, which forms
    // a byte-width copy at the element's start.
    let masks: [[u8; 16]; 1] = arr.map(|b| {
        let mut out = [0u8; 16];
        unsafe {
            std::ptr::copy_nonoverlapping(b.lo.as_ptr(), out.as_mut_ptr(), 16);
        }
        out
    });
    assert_eq!(&masks[0][..], &blk(7).lo[..16]);
}
"#,
    );
}

/// Control: sixteen bytes out of a four-byte stored array
/// leave the value the pointer denotes, so the copy still
/// stops at the stored value's end.
#[test]
fn byte_copy_past_stored_value_stops() {
    run_stops(
        "copy-past-value",
        "copy_past_value.rs",
        r#"struct Small {
    bytes: [u8; 4],
    tail: u32,
}

fn main() {
    let s = Small {
        bytes: [1, 2, 3, 4],
        tail: 7,
    };
    let mut out = [0u8; 16];
    // Sixteen bytes out of a four-byte stored array: the
    // range leaves the value the pointer denotes, so the
    // copy must stop rather than read on into the storage
    // that follows it.
    unsafe {
        std::ptr::copy_nonoverlapping(s.bytes.as_ptr(), out.as_mut_ptr(), 16);
    }
    assert_eq!(out[0], 1);
}
"#,
        "past the end of the stored value",
    );
}

/// Control: a copy out of storage nothing wrote still
/// stops as an uninitialised read, never as zero bytes.
#[test]
fn byte_copy_from_uninitialised_stops() {
    run_stops(
        "copy-from-uninit",
        "copy_from_uninit.rs",
        r#"use std::mem::MaybeUninit;

fn main() {
    let buf: MaybeUninit<[u8; 16]> = MaybeUninit::uninit();
    let mut out = [0u8; 16];
    // A copy out of storage nothing wrote: the bytes are
    // uninitialised, and the copy must stop as an
    // uninitialised read, never as sixteen zero bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(
            buf.as_ptr() as *const u8,
            out.as_mut_ptr(),
            16,
        );
    }
    assert_eq!(out[0], 0);
}
"#,
        "read of uninitialized place",
    );
}
