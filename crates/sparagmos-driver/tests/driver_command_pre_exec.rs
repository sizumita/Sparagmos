//! Run-mode tests for `CommandExt::pre_exec` (Refs #513):
//! the `tests/ui/command/command-pre-exec.rs` and
//! `tests/ui/process/nofile-limit.rs` records, whose
//! guest calls failed with "Call to
//! `std::sys::process::unix::common::Command::pre_exec`
//! (no converted body)".
//!
//! The closures register on the command and run at spawn
//! time in the child between the fork and the exec: their
//! stdout bytes precede the child's own, a working
//! directory they settle on is the child's, an `Err`
//! return is the spawn's own failure, their writes to the
//! guest's memory stay in the fork copy (the parent's
//! shared state is unchanged), and a resource limit they
//! set is recorded for the child. Each case below is a
//! small fixture mirroring one of those behaviours at
//! reduced scale.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Fixture directories this test process created under the
/// system temp directory, removed when the process exits
/// (the registry shape of the driver_stdout_memory tests).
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

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-pre-exec-{}-{tag}",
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
        .arg("--edition")
        .arg("2021")
        .arg("--guest-process-host")
        .env("RUSTC_BOOTSTRAP", "1")
        .output()
        .expect("failed to run sparagmos-driver")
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

/// The closure's own print precedes the child's output in
/// the collected `Output`, as the record's first case
/// asserts (`hello\nhello2\n`).
const OUTPUT_GUEST: &str = r#"
use std::env;
use std::os::unix::process::CommandExt;
use std::process::Command;

fn main() {
    if let Some(arg) = env::args().nth(1) {
        assert_eq!(arg, "test1");
        println!("hello2");
        return;
    }
    let me = env::current_exe().unwrap();
    let output = unsafe {
        Command::new(&me)
            .arg("test1")
            .pre_exec(|| {
                println!("hello");
                Ok(())
            })
            .output()
            .unwrap()
    };
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    assert_eq!(output.stdout, b"hello\nhello2\n");
    println!("pre-exec-output-ok");
}
"#;

/// A closure that returns an error fails the spawn with
/// that error, and the child never runs.
const ERR_GUEST: &str = r#"
use std::env;
use std::io::Error;
use std::os::unix::process::CommandExt;
use std::process::Command;

fn main() {
    if env::args().nth(1).is_some() {
        println!("child-ran");
        return;
    }
    let me = env::current_exe().unwrap();
    let output = unsafe {
        Command::new(&me)
            .arg("bad")
            .pre_exec(|| Err(Error::from_raw_os_error(102)))
            .output()
            .unwrap_err()
    };
    assert_eq!(output.raw_os_error(), Some(102));
    println!("pre-exec-err-ok");
}
"#;

/// The closure's working directory is the child's, its
/// `getpid` differs from the parent's, and its write to a
/// shared atomic stays in the fork copy: the parent still
/// observes zero after the spawn.
const CHILD_STATE_GUEST: &str = r#"
#![feature(rustc_private)]

extern crate libc;

use std::env;
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

fn main() {
    if let Some(arg) = env::args().nth(1) {
        assert_eq!(arg, "test3");
        assert_eq!(env::current_dir().unwrap().to_str().unwrap(), "/");
        return;
    }
    let me = env::current_exe().unwrap();
    let pid = unsafe { libc::getpid() };
    assert!(pid >= 0);
    let mem = Arc::new(AtomicUsize::new(0));
    let mem2 = mem.clone();
    let output = unsafe {
        Command::new(&me)
            .arg("test3")
            .pre_exec(move || {
                let child = libc::getpid();
                assert!(child >= 0);
                assert!(pid != child);
                assert_eq!(mem2.fetch_add(1, Ordering::SeqCst), 0);
                env::set_current_dir("/").unwrap();
                Ok(())
            })
            .output()
            .unwrap()
    };
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    assert!(output.stdout.is_empty());
    assert_eq!(mem.load(Ordering::SeqCst), 0);
    println!("pre-exec-child-state-ok");
}
"#;

/// The nofile-limit shape: the closure lowers
/// `RLIMIT_NOFILE` to zero for the child through
/// `setrlimit`, and the child still runs and prints.
const RLIMIT_GUEST: &str = r#"
#![feature(rustc_private)]

extern crate libc;

use std::os::unix::process::CommandExt;
use std::process::Command;

fn main() {
    let mut args = std::env::args();
    let this = args.next().unwrap();
    match args.next().as_deref() {
        None => {
            let mut cmd = Command::new(this);
            cmd.arg("Ok!");
            unsafe {
                cmd.pre_exec(|| {
                    let rlim = libc::rlimit {
                        rlim_cur: 0,
                        rlim_max: 0,
                    };
                    if libc::setrlimit(libc::RLIMIT_NOFILE, &rlim) == -1 {
                        Err(std::io::Error::last_os_error())
                    } else {
                        Ok(())
                    }
                })
            };
            let output = cmd.output().unwrap();
            assert!(output.status.success());
            assert!(output.stdout.starts_with(b"Ok!"));
            println!("pre-exec-rlimit-ok");
        }
        Some(word) => {
            println!("{}", word);
        }
    }
}
"#;

#[test]
fn pre_exec_output_precedes_child_output() {
    let stdout = run_ok("output", "pre_exec_output.rs", OUTPUT_GUEST);
    assert_eq!(stdout, "pre-exec-output-ok\n");
}

#[test]
fn pre_exec_error_fails_the_spawn() {
    let stdout = run_ok("err", "pre_exec_err.rs", ERR_GUEST);
    assert_eq!(stdout, "pre-exec-err-ok\n");
}

#[test]
fn pre_exec_child_state_is_the_fork_copy() {
    let stdout = run_ok("state", "pre_exec_state.rs", CHILD_STATE_GUEST);
    assert_eq!(stdout, "pre-exec-child-state-ok\n");
}

#[test]
fn pre_exec_setrlimit_child_still_runs() {
    let stdout = run_ok("rlimit", "pre_exec_rlimit.rs", RLIMIT_GUEST);
    assert_eq!(stdout, "pre-exec-rlimit-ok\n");
}

/// A `pre_exec` closure that panics aborts its child
/// before the program starts (the
/// `process-panic-after-fork` shape): the spawn does
/// not fail, and `status` reports the child's SIGABRT
/// death.
#[test]
fn pre_exec_panic_child_dies_by_signal() {
    let src = r#"
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::Command;

fn main() {
    let mut command = Command::new("echo");
    unsafe {
        command.pre_exec(|| panic!("crash now!"));
    }
    let status = command.status().expect("failed to get command status");
    assert_eq!(status.signal(), Some(6));
    println!("pre-exec panic status ok");
}
"#;
    let stdout = run_ok("pre-exec-panic", "pre_exec_panic.rs", src);
    assert_eq!(stdout, "pre-exec panic status ok\n");
}

/// The same death through `spawn` + `wait`: the handle
/// answers with the settled end.
#[test]
fn pre_exec_panic_spawned_child_wait() {
    let src = r#"
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::Command;

fn main() {
    let mut command = Command::new("echo");
    unsafe {
        command.pre_exec(|| panic!("crash now!"));
    }
    let mut child = command.spawn().expect("failed to spawn");
    let status = child.wait().expect("failed to wait");
    assert_eq!(status.signal(), Some(6));
    println!("pre-exec panic wait ok");
}
"#;
    let stdout = run_ok("pre-exec-panic-wait", "pre_exec_panic_wait.rs", src);
    assert_eq!(stdout, "pre-exec panic wait ok\n");
}
