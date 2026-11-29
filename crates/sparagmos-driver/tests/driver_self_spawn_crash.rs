//! Run-mode tests for self-spawned children that die on a
//! guest fault (Issue #513): a child run whose guest overflows
//! its stack or dereferences the null pointer ends the way
//! the native child does -- dead on a signal, with the
//! runtime's overflow report on its stderr for the overflow
//! -- so a parent run checking the child's `ExitStatus`
//! observes the signal death, not a driver failure.
//!
//! The guest programs mirror the two suite records of this
//! shape: `tests/ui/runtime/out-of-stack.rs` (a named thread
//! recursing until its stack overflows; the parent requires
//! SIGABRT and the "has overflowed its stack" report naming
//! the thread) and `tests/ui/abi/segfault-no-out-of-stack.rs`
//! (a write through a null pointer; the parent requires
//! SIGSEGV and no overflow report). On the base tree both
//! children end as unsupported driver runs (the recursion
//! exhausts the call-depth budget, the null dereference is a
//! type mismatch), so the parents fail at the spawn.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn fixture(dir: &Path, name: &str, src: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, src).unwrap();
    path
}


/// Fixture directories this test process created under the
/// system temp directory, removed when the process exits.
/// Tests spawn the driver per case and used to leave every
/// fixture directory behind (#537); the registry keeps the
/// per-test temp_dir shape and sweeps at exit instead.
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
        "sparagmos-driver-selfspawn-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

fn run_driver(src: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .output()
        .expect("failed to run sparagmos-driver")
}

fn run_driver_args(src: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .args(extra)
        .output()
        .expect("failed to run sparagmos-driver")
}

fn run_driver_with_process_host(src: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .arg("--guest-process-host")
        .output()
        .expect("failed to run sparagmos-driver")
}

const OVERFLOW_SRC: &str = r#"
#![allow(unused_must_use)]
#![allow(unconditional_recursion)]

use std::env;
use std::hint::black_box;
use std::os::unix::process::ExitStatusExt;
use std::process::Command;
use std::thread::Builder;

fn silent_recurse() {
    let buf = [0u8; 1000];
    black_box(buf);
    silent_recurse();
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() > 1 && args[1] == "silent-thread" {
        Builder::new()
            .name("ferris".to_string())
            .spawn(silent_recurse)
            .unwrap()
            .join();
    } else {
        let out = Command::new(&args[0])
            .arg("silent-thread")
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert_eq!(out.status.signal(), Some(6));
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(
            error.contains("has overflowed its stack"),
            "missing overflow message: {error}"
        );
        assert!(
            error.contains("ferris"),
            "missing thread name: {error}"
        );
        println!("overflow child ok");
    }
}
"#;

#[test]
fn run_mode_self_spawn_stack_overflow_child_dies_on_sigabrt() {
    let dir = temp_dir("overflow");
    let src = fixture(&dir, "overflow.rs", OVERFLOW_SRC);
    let out = run_driver(&src);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "parent guest must exit 0; stdout={stdout} stderr={stderr}"
    );
    assert_eq!(stdout, "overflow child ok\n");
}

const OVERFLOW_SPAWN_SRC: &str = r#"
#![allow(unused_must_use)]
#![allow(unconditional_recursion)]

use std::env;
use std::hint::black_box;
use std::os::unix::process::ExitStatusExt;
use std::process::Command;
use std::thread::Builder;

fn silent_recurse() {
    let buf = [0u8; 1000];
    black_box(buf);
    silent_recurse();
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() > 1 && args[1] == "silent-thread" {
        Builder::new()
            .name("ferris".to_string())
            .spawn(silent_recurse)
            .unwrap()
            .join();
    } else {
        // The same child observed through a spawned `Child`
        // handle (the process host's self-child path).
        let mut child = Command::new(&args[0])
            .arg("silent-thread")
            .spawn()
            .unwrap();
        let status = child.wait().unwrap();
        assert!(!status.success());
        assert_eq!(status.signal(), Some(6));
        println!("overflow spawn child ok");
    }
}
"#;

#[test]
fn run_mode_process_host_self_spawn_stack_overflow_child_dies_on_sigabrt() {
    let dir = temp_dir("overflow-spawn");
    let src = fixture(&dir, "overflow_spawn.rs", OVERFLOW_SPAWN_SRC);
    let out = run_driver_with_process_host(&src);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "parent guest must exit 0; stdout={stdout} stderr={stderr}"
    );
    assert_eq!(stdout, "overflow spawn child ok\n");
}

const SEGFAULT_SRC: &str = r#"
use std::env;
use std::os::unix::process::ExitStatusExt;
use std::process::Command;

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() > 1 && args[1] == "segfault" {
        unsafe {
            *std::ptr::null_mut::<u8>() = 1;
        }
    } else {
        let out = Command::new(&args[0]).arg("segfault").output().unwrap();
        assert!(!out.status.success());
        assert_eq!(out.status.signal(), Some(11));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !stderr.contains("has overflowed its stack"),
            "unexpected overflow message: {stderr}"
        );
        println!("segfault child ok");
    }
}
"#;

#[test]
fn run_mode_self_spawn_null_deref_child_dies_on_sigsegv() {
    let dir = temp_dir("segfault");
    let src = fixture(&dir, "segfault.rs", SEGFAULT_SRC);
    // The record's own compile flags: without them the
    // compiler's null check turns the write into a
    // (non-unwinding) panic before the dereference itself,
    // and the child dies on SIGABRT instead.
    let out = run_driver_args(
        &src,
        &[
            "--rustc-arg",
            "-Zub-checks=no",
            "--rustc-arg",
            "-Zmir-enable-passes=-CheckNull",
        ],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "parent guest must exit 0; stdout={stdout} stderr={stderr}"
    );
    assert_eq!(stdout, "segfault child ok\n");
}
