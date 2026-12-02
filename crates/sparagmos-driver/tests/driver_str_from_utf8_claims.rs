//! The `str::from_utf8` claim under its two spellings, and
//! the buffered `read_line` tail that names the second one.
//!
//! The library defines the UTF-8 conversion twice over: as
//! the module item `core::str::from_utf8` and, since Rust
//! 1.87, as the inherent method `core::str::<impl
//! str>::from_utf8`, which delegates to the module item.
//! The builtin registry claimed only the module spelling,
//! so a caller inside the library that names the method --
//! the tail every buffered reader's `read_line` shares,
//! reached through `BufReader` over stdin, a file, or a
//! cursor alike -- found no claim and no collectable body
//! (the method is neither generic nor `#[inline]`, so the
//! stock metadata ships no body for it) and the run stopped
//! at the conversion. The qualified lookup now retries an
//! inherent-method spelling with its impl segment removed,
//! so the one claim serves both spellings; under a MIR
//! sysroot the claim retires for both spellings and std's
//! own bodies execute.
//!
//! These tests pin the native outcomes in the default
//! configuration (which always runs) and, where a MIR
//! sysroot is present, in that configuration too: the
//! sysroot tests locate it through `SPARAGMOS_MIR_SYSROOT`,
//! falling back to `~/sysroot-mir-1.100.0-rel`, and skip
//! when it is absent.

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
        "sparagmos-driver-str-from-utf8-claims-{}-{tag}",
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

/// Run `src` in the default configuration and require the
/// exact exit code and stream contents.
fn assert_default_run(
    tag: &str,
    src: &str,
    stdin_bytes: &[u8],
    code: i32,
    stdout: &str,
    stderr: &str,
) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver_in(None, &guest, &[], stdin_bytes);
    check(tag, &out, code, stdout, stderr);
}

/// Run `src` under the MIR sysroot and require the exact
/// exit code and stream contents. Skips (returns) when
/// the host has no MIR sysroot.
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
    let out = run_driver_in(
        None,
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
        stdin_bytes,
    );
    check(tag, &out, code, stdout, stderr);
}

/// Two `read_line`s through a `BufReader` over an
/// in-memory cursor.
const CURSOR_READ_LINE_GUEST: &str = r#"use std::io::BufRead as _;
fn main() {
    let mut reader =
        std::io::BufReader::new(std::io::Cursor::new(b"hello\nworld\n".to_vec()));
    let mut line = String::new();
    let n = reader.read_line(&mut line).unwrap();
    println!("cursor n={} {:?}", n, line);
    let mut line2 = String::new();
    let n2 = reader.read_line(&mut line2).unwrap();
    println!("cursor n2={} {:?}", n2, line2);
}
"#;

/// A `read_line` through a `BufReader` over stdin.
const STDIN_READ_LINE_GUEST: &str = r#"use std::io::BufRead as _;
fn main() {
    let mut reader = std::io::BufReader::new(std::io::stdin());
    let mut line = String::new();
    let n = reader.read_line(&mut line).unwrap();
    println!("stdin n={} {:?}", n, line);
}
"#;

/// Two `read_line`s through a `BufReader` over a file.
const FILE_READ_LINE_GUEST: &str = r#"use std::io::BufRead as _;
fn main() {
    let f = std::fs::File::open("data.txt").unwrap();
    let mut reader = std::io::BufReader::new(f);
    let mut line = String::new();
    let n = reader.read_line(&mut line).unwrap();
    println!("file n={} {:?}", n, line);
    let mut rest = String::new();
    let n2 = reader.read_line(&mut rest).unwrap();
    println!("file n2={} {:?}", n2, rest);
}
"#;

/// A `read_line` over bytes that are not valid UTF-8:
/// the conversion's error reaches the caller as an
/// `InvalidData` I/O error.
const INVALID_READ_LINE_GUEST: &str = r#"use std::io::BufRead as _;
fn main() {
    let mut reader =
        std::io::BufReader::new(std::io::Cursor::new(vec![0xff, 0xfe, b'\n']));
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(n) => println!("ok n={} {:?}", n, line),
        Err(e) => println!("err kind={:?}", e.kind()),
    }
}
"#;

/// The conversion under every spelling a caller can name:
/// the module item, `String::from_utf8` (which validates
/// through it), and the inherent method, each on a valid
/// and an invalid input.
const SPELLINGS_GUEST: &str = r#"fn main() {
    let ok = std::str::from_utf8(&[0x68, 0x69]);
    println!("free ok={:?}", ok);
    let bad = std::str::from_utf8(&[0xff]);
    println!(
        "free bad is_err={} valid_up_to={}",
        bad.is_err(),
        bad.unwrap_err().valid_up_to()
    );
    let s = String::from_utf8(vec![0x68, 0x69]).unwrap();
    println!("string ok={:?}", s);
    let e = String::from_utf8(vec![0xff]).unwrap_err();
    println!("string err into_bytes={:?}", e.into_bytes());
    let ok = str::from_utf8(b"hi");
    println!("method ok={:?}", ok);
    let bad = str::from_utf8(&[0xc3, 0x28]);
    println!("method bad is_err={}", bad.is_err());
}
"#;

const SPELLINGS_STDOUT: &str = "free ok=Ok(\"hi\")\nfree bad is_err=true valid_up_to=0\nstring ok=\"hi\"\nstring err into_bytes=[255]\nmethod ok=Ok(\"hi\")\nmethod bad is_err=true\n";

#[test]
fn default_bufreader_read_line_over_cursor() {
    assert_default_run(
        "cursor",
        CURSOR_READ_LINE_GUEST,
        b"",
        0,
        "cursor n=6 \"hello\\n\"\ncursor n2=6 \"world\\n\"\n",
        "",
    );
}

#[test]
fn default_bufreader_read_line_over_stdin() {
    assert_default_run(
        "stdin",
        STDIN_READ_LINE_GUEST,
        b"hello\n",
        0,
        "stdin n=6 \"hello\\n\"\n",
        "",
    );
}

#[test]
fn default_bufreader_read_line_over_file() {
    let dir = temp_dir("file");
    fixture(&dir, "data.txt", "first line\nsecond\n");
    let guest = fixture(&dir, "guest.rs", FILE_READ_LINE_GUEST);
    let out = run_driver_in(Some(&dir), &guest, &[], b"");
    check(
        "file",
        &out,
        0,
        "file n=11 \"first line\\n\"\nfile n2=7 \"second\\n\"\n",
        "",
    );
}

#[test]
fn default_bufreader_read_line_rejects_invalid_utf8() {
    assert_default_run(
        "invalid",
        INVALID_READ_LINE_GUEST,
        b"",
        0,
        "err kind=InvalidData\n",
        "",
    );
}

#[test]
fn default_from_utf8_spellings_agree() {
    assert_default_run("spellings", SPELLINGS_GUEST, b"", 0, SPELLINGS_STDOUT, "");
}

#[test]
fn mir_from_utf8_spellings_agree() {
    assert_mir_run("mir-spellings", SPELLINGS_GUEST, b"", 0, SPELLINGS_STDOUT, "");
}

#[test]
fn mir_bufreader_read_line_over_cursor() {
    assert_mir_run(
        "mir-cursor",
        CURSOR_READ_LINE_GUEST,
        b"",
        0,
        "cursor n=6 \"hello\\n\"\ncursor n2=6 \"world\\n\"\n",
        "",
    );
}
