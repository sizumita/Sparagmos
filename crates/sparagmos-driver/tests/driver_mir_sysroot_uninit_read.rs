//! The buffered-read surface at end-of-file and over
//! never-written buffers, in both configurations.
//!
//! A buffered reader's storage is legitimately
//! uninitialised in two places: the bytes past what a
//! read has filled (at end-of-file, all of them), and a
//! fresh reader's buffer before its first fill. Three
//! defects made the interpreter read that storage as if
//! it had been written:
//!
//! - asking for the elements of a zero-length slice
//!   resolved the slice's base value first, so a
//!   `memchr` over the empty window a reader hands back
//!   at end-of-file read the buffer's first (never
//!   written) element -- the MIR configuration's
//!   `read_line` at end-of-file died inside
//!   `default_read_until`;
//! - the file-io model's `read_buf` leaf decoded the
//!   borrowed cursor through a stale layout, taking the
//!   cursor's data pointer for the pointer to the
//!   `BorrowedBuf` bookkeeping and reading the buffer's
//!   own first element where the bookkeeping was
//!   expected -- the default configuration's
//!   `BufReader::fill_buf` died on any fresh buffer;
//! - the byte store a `read` performs rebuilt the
//!   destination's whole element sequence from its
//!   current content, reading back the very bytes it
//!   was about to overwrite.
//!
//! These tests pin the native outcomes: `read_line` at
//! end-of-file returns `Ok(0)` with the line empty,
//! `fill_buf` reports the bytes actually read (none at
//! end-of-file), and file reads land in fresh buffers.
//! The MIR-configuration tests locate the sysroot
//! through `SPARAGMOS_MIR_SYSROOT`, falling back to
//! `~/sysroot-mir-1.100.0-rel`, and skip when it is
//! absent; the default-configuration tests always run.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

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
        "sparagmos-driver-mir-sysroot-uninit-read-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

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

fn run_driver(src: &Path, extra: &[&str], stdin_bytes: &[u8]) -> Output {
    run_driver_in(None, src, extra, stdin_bytes)
}

fn run_driver_in(
    cwd: Option<&Path>,
    src: &Path,
    extra: &[&str],
    stdin_bytes: &[u8],
) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"));
    command
        .arg("run")
        .arg(src)
        .args(extra)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    let mut child = command.spawn().expect("failed to run sparagmos-driver");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(stdin_bytes)
        .unwrap();
    // Close stdin so a guest reading to end-of-file sees
    // it, then collect the output.
    drop(child.stdin.take());
    child.wait_with_output().expect("failed to run sparagmos-driver")
}

fn check(
    tag: &str,
    out: &Output,
    code: i32,
    stdout: &str,
    stderr: &str,
) {
    assert_eq!(
        out.status.code(),
        Some(code),
        "guest {tag} exited wrong: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        stdout,
        "guest {tag} printed the wrong stdout"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        stderr,
        "guest {tag} printed the wrong stderr"
    );
}

/// Run `src` under the MIR sysroot with `stdin_bytes` on
/// its stdin and require the exact exit code and stream
/// contents. Skips (returns) when the host has no MIR
/// sysroot.
fn assert_mir_run(
    tag: &str,
    src: &str,
    stdin_bytes: &[u8],
    code: i32,
    stdout: &str,
    stderr: &str,
) {
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
        stdin_bytes,
    );
    check(tag, &out, code, stdout, stderr);
}

/// A `read_line` through the stdin lock, reporting the
/// byte count and the line.
const LOCK_READ_LINE_GUEST: &str = r#"use std::io::BufRead as _;
fn main() {
    let mut line = String::new();
    let n = std::io::stdin().lock().read_line(&mut line).unwrap();
    println!("eof n={} {:?}", n, line);
}
"#;

/// A `BufReader` over stdin: `read_line`, then a
/// `fill_buf` length probe.
const BUFREADER_GUEST: &str = r#"use std::io::BufRead as _;
fn main() {
    let mut reader = std::io::BufReader::new(std::io::stdin());
    let mut line = String::new();
    let n = reader.read_line(&mut line).unwrap();
    println!("br n={} {:?}", n, line);
    let m = { let b = reader.fill_buf().unwrap(); b.len() };
    println!("br fill={}", m);
}
"#;

/// Two `fill_buf` calls over a `BufReader` on stdin.
const FILL_BUF_GUEST: &str = r#"use std::io::BufRead as _;
fn main() {
    let mut reader = std::io::BufReader::new(std::io::stdin());
    let a = { let b = reader.fill_buf().unwrap(); b.len() };
    println!("fill len={}", a);
    let c = { let b = reader.fill_buf().unwrap(); b.len() };
    println!("fill2 len={}", c);
}
"#;

/// File reads into fresh buffers: `read_exact` over a
/// stack array, then `read_to_end` growing a vector
/// through its uninitialised spare capacity.
const FILE_READ_GUEST: &str = r#"use std::io::Read as _;
fn main() {
    let mut f = std::fs::File::open("data.txt").unwrap();
    let mut buf = [0u8; 4];
    f.read_exact(&mut buf).unwrap();
    println!("exact {:?}", std::str::from_utf8(&buf).unwrap());
    let mut rest = Vec::new();
    let n = f.read_to_end(&mut rest).unwrap();
    println!("rest n={} {:?}", n, String::from_utf8(rest).unwrap());
}
"#;

#[test]
fn mir_read_line_at_eof_through_stdin_lock() {
    // At end-of-file the buffered machinery hands the
    // line reader an empty window over never-written
    // storage; the read must come back `Ok(0)`.
    assert_mir_run("lock-eof", LOCK_READ_LINE_GUEST, b"", 0, "eof n=0 \"\"\n", "");
    assert_mir_run(
        "lock-data",
        LOCK_READ_LINE_GUEST,
        b"hello\n",
        0,
        "eof n=6 \"hello\\n\"\n",
        "",
    );
}

#[test]
fn mir_bufreader_at_eof() {
    assert_mir_run(
        "br-eof",
        BUFREADER_GUEST,
        b"",
        0,
        "br n=0 \"\"\nbr fill=0\n",
        "",
    );
    assert_mir_run(
        "br-data",
        BUFREADER_GUEST,
        b"hello\nworld\n",
        0,
        "br n=6 \"hello\\n\"\nbr fill=6\n",
        "",
    );
}

#[test]
fn mir_fill_buf_over_fresh_buffer() {
    assert_mir_run(
        "fill-data",
        FILL_BUF_GUEST,
        b"abc",
        0,
        "fill len=3\nfill2 len=3\n",
        "",
    );
    assert_mir_run(
        "fill-eof",
        FILL_BUF_GUEST,
        b"",
        0,
        "fill len=0\nfill2 len=0\n",
        "",
    );
}

#[test]
fn default_fill_buf_over_fresh_buffer() {
    let dir = temp_dir("default-fill");
    let guest = fixture(&dir, "guest.rs", FILL_BUF_GUEST);
    let out = run_driver(&guest, &[], b"abc");
    check("default-fill-data", &out, 0, "fill len=3\nfill2 len=3\n", "");
    let out = run_driver(&guest, &[], b"");
    check("default-fill-eof", &out, 0, "fill len=0\nfill2 len=0\n", "");
}

#[test]
fn file_reads_into_fresh_buffers_both_configurations() {
    let dir = temp_dir("file");
    std::fs::write(dir.join("data.txt"), b"hello\nworld\n").unwrap();
    let guest = fixture(&dir, "guest.rs", FILE_READ_GUEST);
    let expected = "exact \"hell\"\nrest n=8 \"o\\nworld\\n\"\n";
    let out = run_driver_in(Some(&dir), &guest, &[], b"");
    check("file-default", &out, 0, expected, "");
    if let Some(sysroot) = mir_sysroot() {
        let out = run_driver_in(
            Some(&dir),
            &guest,
            &["--mir-sysroot", sysroot.to_str().unwrap()],
            b"",
        );
        check("file-mir", &out, 0, expected, "");
    }
}
