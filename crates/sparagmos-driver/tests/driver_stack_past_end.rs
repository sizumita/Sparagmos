//! Run-mode tests for raw-pointer writes past the end of a
//! stack local's storage (Issue #513): native stack storage
//! continues past any single local, so a write through a
//! pointer displaced past the local's end denotes the
//! frame's stack there, not a position the local's value
//! must absorb. The frame keeps those bytes apart from the
//! local's own value; a later read through the same pointer
//! answers from them, and the local itself is undisturbed
//! past its own slot. On the base tree every program here
//! stops with "unsupported projection: write through a byte
//! pointer at position N, outside the value's storage" --
//! the failure of tests/ui/abi/stack-protector.rs, whose
//! `fill` writes twenty `usize` values through a `*mut usize`
//! aimed at one `usize` local.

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
        .output()
        .expect("failed to run sparagmos-driver")
}

/// Fixture directories this test process created under the
/// system temp directory, removed when the process exits.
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
        "sparagmos-driver-spe-{}-{tag}",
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

// The stack-protector shape: a separate function's fill
// writes twenty `usize` values through a `*mut usize` aimed
// at a single `usize` local of its caller. The writes past
// the local's end land in the caller's frame, read back
// through the same pointer, and the local's own slot holds
// the first value written.
#[test]
fn run_mode_fill_past_end_of_scalar_local_reads_back() {
    run_ok(
        "fill",
        r#"
#[inline(never)]
unsafe fn fill(addr: *mut usize, val: usize, count: usize) {
    let mut addr = addr;
    for _ in 0..count {
        *addr = val;
        addr = addr.add(1);
    }
}

fn main() {
    let mut x = 5usize;
    let stackaddr = &mut x as *mut usize;
    unsafe {
        fill(stackaddr, 0x2a, 20);
        println!("{}", *stackaddr);
        println!("{}", *stackaddr.add(1));
        println!("{}", *stackaddr.add(19));
    }
    println!("{}", x);
}
"#,
        "42\n42\n42\n42\n",
    );
}

// Byte writes past the end of a narrow local, read back
// through the same byte pointer: the local's own bytes are
// its value's, the past-end bytes are the written ones.
#[test]
fn run_mode_byte_write_past_end_of_narrow_local() {
    run_ok(
        "bytes",
        r#"
fn main() {
    let mut x: u32 = 0x11223344;
    let p = &mut x as *mut u32 as *mut u8;
    unsafe {
        for i in 0..4 {
            *p.add(4 + i) = 0xa0 + i as u8;
        }
        println!("{:x}", x);
        for i in 0..4 {
            println!("{:x}", *p.add(4 + i));
        }
    }
}
"#,
        "11223344\na0\na1\na2\na3\n",
    );
}

// A past-end write leaves the local's own value untouched
// when it starts past the local's slot, and a wide read
// spanning the boundary composes the local's tail bytes
// with the past-end bytes.
#[test]
fn run_mode_past_end_write_leaves_local_undisturbed() {
    run_ok(
        "undisturbed",
        r#"
fn main() {
    let mut x: u64 = 7;
    let p = &mut x as *mut u64;
    unsafe {
        *p.add(1) = 99;
        println!("{}", x);
        println!("{}", *p.add(1));
    }
}
"#,
        "7\n99\n",
    );
}
