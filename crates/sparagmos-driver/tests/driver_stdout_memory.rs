//! Run-mode tests for the collected child output of a
//! self-spawned guest (Issue #513): the
//! `tests/ui/io-checks/io-stdout-blocking-writes.rs` record,
//! whose child writes 20 x 100 x 32 KiB = 62.5 MiB of stdout
//! that the parent collects with `Command::output`.
//!
//! The collected streams used to be handed to the guest as
//! an element-list `Vec<u8>` value -- one interpreter
//! `Value` per byte -- so every clone of the `Output` value
//! copied the whole per-byte sequence again. At the
//! record's scale that never finished inside the runner's
//! limits (a pristine driver does not finish even a 1 MiB
//! collection in fifteen minutes of CPU time). Collected
//! streams past a small threshold now take the vector's
//! real aggregate form over a byte block, whose clones are
//! O(1): the same 1 MiB collection completes with a flat
//! ~178 MB peak RSS, unchanged at 8 MiB. The first case
//! mirrors the record at a reduced scale (4 x 4 x 32 KiB =
//! 512 KiB, still far past the threshold) and consumes the
//! output the way the record does, plus direct indexing, a
//! range window, and a `String::from_utf8` conversion; the
//! second pins the small-stream path (contents, stderr,
//! and a from_utf8 conversion) unchanged. The converted
//! string is checked through its byte slice: `str::bytes`
//! iteration over a large string is slow in the
//! interpreter for reasons unrelated to this change (it is
//! equally slow over an ordinary large `String`).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Fixture directories this test process created under the
/// system temp directory, removed when the process exits
/// (the registry shape of the driver_signals tests, #537).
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
        "sparagmos-driver-som-{}-{tag}",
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

fn assert_run_ok(out: &Output, tag: &str, expected_stdout: &str) {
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

/// The record's shape at a reduced scale: the child writes
/// its stdout from several threads through descriptor 1 in
/// 32 KiB blocks; the parent collects the whole stream with
/// `Command::output` and walks it byte by byte, then hands
/// the vector to `String::from_utf8`.
const BLOCKING_WRITES_GUEST: &str = r#"
use std::io::prelude::*;
use std::process::Command;
use std::{env, thread};

const THREADS: usize = 4;
const WRITES: usize = 4;
const WRITE_SIZE: usize = 1024 * 32;

fn main() {
    let args = env::args().collect::<Vec<_>>();
    if args.len() == 1 {
        parent();
    } else {
        child();
    }
}

fn parent() {
    let me = env::current_exe().unwrap();
    let output = Command::new(me).arg("run-the-test").output().unwrap();
    assert!(output.status.success());
    assert_eq!(output.stderr.len(), 0);
    assert_eq!(output.stdout.len(), WRITES * THREADS * WRITE_SIZE);
    for byte in output.stdout.iter() {
        assert_eq!(*byte, b'a');
    }
    assert_eq!(output.stdout[500_000], b'a');
    let window: &[u8] = &output.stdout[100..200];
    assert_eq!(window.len(), 100);
    assert!(window.iter().all(|&b| b == b'a'));
    assert_eq!(output.stdout.as_slice()[12345], b'a');
    let text = String::from_utf8(output.stdout).unwrap();
    assert_eq!(text.len(), WRITES * THREADS * WRITE_SIZE);
    let bytes = text.as_bytes();
    for i in 0..bytes.len() {
        assert_eq!(bytes[i], b'a');
    }
    println!("blocking-writes-ok");
}

fn child() {
    let threads = (0..THREADS)
        .map(|_| {
            thread::spawn(|| {
                let buf = [b'a'; WRITE_SIZE];
                for _ in 0..WRITES {
                    write_all(&buf);
                }
            })
        })
        .collect::<Vec<_>>();
    for thread in threads {
        thread.join().unwrap();
    }
}

#[cfg(unix)]
fn write_all(buf: &[u8]) {
    use std::fs::File;
    use std::mem;
    use std::os::unix::prelude::*;

    let mut file = unsafe { File::from_raw_fd(1) };
    let res = file.write_all(buf);
    mem::forget(file);
    res.unwrap();
}
"#;

/// A small collected output: the element-list path, with
/// the stderr stream and a `String::from_utf8` conversion
/// of the collected stdout.
const SMALL_OUTPUT_GUEST: &str = r#"
use std::process::Command;
use std::env;

fn main() {
    let args = env::args().collect::<Vec<_>>();
    if args.len() == 1 {
        let me = env::current_exe().unwrap();
        let output = Command::new(me).arg("child").output().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stderr, b"oops\n".to_vec());
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(text, "hello\n");
        println!("small-output-ok");
    } else {
        print!("hello\n");
        eprint!("oops\n");
    }
}
"#;

#[test]
fn collected_large_child_stdout_stays_bounded() {
    let dir = temp_dir("blocking");
    let src = fixture(&dir, "blocking_writes.rs", BLOCKING_WRITES_GUEST);
    let out = run_driver(&src);
    assert_run_ok(&out, "blocking-writes", "blocking-writes-ok\n");
}

#[test]
fn collected_small_child_output_keeps_its_shape() {
    let dir = temp_dir("small");
    let src = fixture(&dir, "small_output.rs", SMALL_OUTPUT_GUEST);
    let out = run_driver(&src);
    assert_run_ok(&out, "small-output", "small-output-ok\n");
}

/// A collected output past the aggregate threshold consumed
/// through the byte-slice argument readers: the shape of
/// `tests/ui/process/process-spawn-failure.rs` and
/// `tests/ui/process/process-remove-from-env.rs`, which hand
/// the collected `stdout` vector to
/// `String::from_utf8_lossy` (and read it back through
/// `str::from_utf8`). The element reading behind those
/// builtins resolved the vector value itself and handed its
/// bookkeeping fields out as elements (the buffer aggregate
/// first), so the conversion stopped with a type mismatch
/// over an ADT element; the reading now continues into the
/// buffer the vector's pointer denotes.
const BYTE_SLICE_CONSUMERS_GUEST: &str = r#"
use std::process::Command;
use std::env;

fn main() {
    let args = env::args().collect::<Vec<_>>();
    if args.len() == 1 {
        let me = env::current_exe().unwrap();
        let output = Command::new(me).arg("child").output().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout.len(), 6008);
        let text = String::from_utf8_lossy(&output.stdout);
        assert_eq!(text.len(), 6008);
        assert!(text.contains("ENDMARK\n"));
        assert_eq!(text.lines().count(), 61);
        let s = std::str::from_utf8(&output.stdout).unwrap();
        assert_eq!(s.len(), 6008);
        assert!(s.starts_with("xxxx"));
        println!("byte-slice-consumers-ok");
    } else {
        let line = "x".repeat(99);
        for _ in 0..60 {
            println!("{line}");
        }
        println!("ENDMARK");
    }
}
"#;

#[test]
fn collected_output_reads_through_byte_slice_consumers() {
    let dir = temp_dir("byteslice");
    let src = fixture(&dir, "byte_slice_consumers.rs", BYTE_SLICE_CONSUMERS_GUEST);
    let out = run_driver(&src);
    assert_run_ok(&out, "byte-slice-consumers", "byte-slice-consumers-ok\n");
}
