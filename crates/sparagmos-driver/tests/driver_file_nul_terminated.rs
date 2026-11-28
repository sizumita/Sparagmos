//! The `Location` file-name chain's terminator byte
//! denomination tests: build small fixture programs in a
//! temp dir, execute them with `sparagmos-driver run`, and
//! check the exit-code contract (0 = normal termination,
//! 101 = guest panic, 2 = could not convert/execute, with
//! the reason on stderr).
//!
//! `Location::file_as_c_str` forms a byte slice one element
//! past the file name's own length (the name's allocation
//! carries the trailing NUL the `str` value does not hold)
//! and reads the byte at the name's length as the
//! terminator. Two denomination paths reach that byte:
//!
//! * The shaped load over the C string's bytes (an index
//!   step over the string value the fat pointer's base
//!   target denotes, addressed by an absolute byte index
//!   formed before the load): the base target is a scalar
//!   first-element form, and a transparent-wrapper field
//!   step in the chain (the `NonNull` around the name's
//!   data pointer) must not collapse the string to its
//!   first byte before the index step ranges over it.
//! * A raw pointer displaced to the name's length read
//!   directly: an index step at exactly a byte string's
//!   length denotes its terminator byte.
//!
//! A position one past the terminator keeps the ordinary
//! out-of-bounds verdict.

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
        "sparagmos-driver-file-nul-terminated-{}-{tag}",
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

fn run_unsupported(tag: &str, name: &str, src: &str) {
    let dir = temp_dir(tag);
    let path = fixture(&dir, name, src);
    let out = run_driver(&path);
    assert_eq!(
        out.status.code(),
        Some(2),
        "fixture must stay an explicit unsupported verdict; \
         stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
}

const LOCATION_FN: &str = r#"use std::panic::Location;
#[track_caller]
fn get() -> &'static Location<'static> {
    Location::caller()
}
"#;

/// The `file-is-nul-terminated` shape: the C string form
/// of the caller location's file name, read through the
/// shaped load over its bytes — the last byte of
/// `to_bytes_with_nul` is the terminator NUL, and
/// `to_bytes` is the file name itself.
#[test]
fn location_file_as_c_str_terminator_byte() {
    run_ok(
        "location-cstr",
        "location_cstr.rs",
        &format!(
            r#"{LOCATION_FN}
fn main() {{
    let loc = get();
    let cs = loc.file_as_c_str();
    assert_eq!(cs.to_bytes_with_nul().last(), Some(&0));
    assert_eq!(cs.to_bytes(), loc.file().as_bytes());
    assert_eq!(cs.to_bytes_with_nul()[loc.file().len()], 0);
}}
"#
        ),
    );
}

/// A raw pointer displaced to exactly the file name's
/// length reads the terminator byte of its allocation.
#[test]
fn location_file_raw_pointer_at_length() {
    run_ok(
        "location-raw-at-len",
        "location_raw_at_len.rs",
        &format!(
            r#"{LOCATION_FN}
fn main() {{
    let loc = get();
    let f = loc.file();
    let b = unsafe {{ *f.as_ptr().add(f.len()) }};
    assert_eq!(b, 0);
}}
"#
        ),
    );
}

/// A raw-parts slice over a byte string whose length
/// covers the terminator reads the byte at the string's
/// length as the NUL.
#[test]
fn byte_string_slice_terminator_at_length() {
    run_ok(
        "bytes-slice-terminator",
        "bytes_slice_terminator.rs",
        r#"fn main() {
    let s: &[u8] = b"abc";
    let with_nul = unsafe { std::slice::from_raw_parts(s.as_ptr(), s.len() + 1) };
    assert_eq!(with_nul[s.len()], 0);
    assert_eq!(with_nul.len(), s.len() + 1);
}
"#,
    );
}

/// One position past the terminator is not storage: the
/// read keeps the explicit out-of-bounds verdict.
#[test]
fn location_file_raw_pointer_past_terminator() {
    run_unsupported(
        "location-raw-past",
        "location_raw_past.rs",
        &format!(
            r#"{LOCATION_FN}
fn main() {{
    let loc = get();
    let f = loc.file();
    let b = unsafe {{ *f.as_ptr().add(f.len() + 1) }};
    assert_eq!(b, 0);
}}
"#
        ),
    );
}
