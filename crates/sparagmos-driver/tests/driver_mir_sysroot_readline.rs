//! `read_line` and the escape-formatting slice, end to
//! end under std's own MIR: with a MIR sysroot
//! configured (`--mir-sysroot`), a guest that reads a
//! line through the stdin lock, a `BufReader` or a
//! `Cursor` and prints it with `{:?}` runs to a clean
//! exit -- the runtime cleanup at the end of the exit
//! sequence included -- with the exact bytes on stdout.
//! The `{:?}` print is the load-bearing half of each
//! guest: formatting a string that contains an escapable
//! character makes std's escape machinery build its
//! two-byte escape sequences in a `#[repr(u8)]` enum
//! array behind a union and hand sinks a byte slice cast
//! from that enum slice, so the run exercises every
//! byte-denominated reading of enum storage (typed place
//! reads, bulk copies into the writer's buffer, and the
//! builtin byte/string sinks) as well as the read itself.
//!
//! The MIR sysroot is a host artifact, not a repo one:
//! the tests locate it through `SPARAGMOS_MIR_SYSROOT`,
//! falling back to `~/sysroot-mir-1.100.0-rel`, and skip
//! when it is absent (CI has none, and its behaviour
//! must stay the default one). The
//! default-configuration test at the end needs no
//! sysroot and always runs: the guests whose modelled
//! surface is complete produce the same streams and
//! exit codes with no MIR sysroot configured. (The
//! `BufReader` and `Cursor` read_line guests are not in
//! the default set: on the modelled surface their
//! `fill_buf` / `from_utf8` steps are not covered, a
//! gap that predates the MIR configuration.)

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// Fixture directories this test process created under
/// the system temp directory, removed when the process
/// exits.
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
        "sparagmos-driver-mir-sysroot-readline-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

/// The MIR sysroot to test against, when this host has
/// one.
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
    let mut child = Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .args(extra)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to run sparagmos-driver");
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

/// `read_line` through the stdin lock, the line printed
/// with `{:?}` so its newline goes through the escape
/// machinery before the runtime cleanup runs.
const LOCK_GUEST: &str = r#"use std::io::BufRead as _;
fn main() {
    let stdin = std::io::stdin();
    let mut lock = stdin.lock();
    let mut line = String::new();
    let n = lock.read_line(&mut line).unwrap();
    println!("lock n={} {:?}", n, line);
}
"#;

/// Two `read_line`s through a `BufReader` over the stdin
/// handle, both lines escape-printed.
const BUFREADER_GUEST: &str = r#"use std::io::BufRead as _;
fn main() {
    let mut reader = std::io::BufReader::new(std::io::stdin());
    let mut first = String::new();
    let n1 = reader.read_line(&mut first).unwrap();
    let mut second = String::new();
    let n2 = reader.read_line(&mut second).unwrap();
    println!("buf n1={} {:?} n2={} {:?}", n1, first, n2, second);
}
"#;

/// `read_line` over an in-memory `Cursor`, no descriptor
/// involved: the same buffered-read machinery and the
/// same escape print.
const CURSOR_GUEST: &str = r#"use std::io::BufRead as _;
fn main() {
    let mut cursor = std::io::Cursor::new(b"hello\nworld\n".to_vec());
    let mut line = String::new();
    let n = cursor.read_line(&mut line).unwrap();
    println!("cursor n={} {:?}", n, line);
}
"#;

/// The escape print alone, with no input read at all:
/// the minimal shape of the defect this file covers.
const PRINT_GUEST: &str = r#"fn main() {
    println!("print {:?}", String::from("hello\n"));
    println!("second plain");
}
"#;

/// The escape slice handed to a `Vec<u8>` sink, whose
/// `write_all` stays a builtin claim under the MIR
/// sysroot: the sink reads the slice's bytes at the
/// builtin boundary.
const VEC_SINK_GUEST: &str = r#"use std::io::Write as _;
fn main() {
    let mut v: Vec<u8> = Vec::new();
    write!(v, "{:?}", "hello\n").unwrap();
    println!("vec {}", String::from_utf8(v).unwrap());
}
"#;

/// The escape slice handed to a `String` through
/// `fmt::Write`: the string model resolves the slice's
/// bytes at the builtin boundary.
const STRING_SINK_GUEST: &str = r#"use std::fmt::Write as _;
fn main() {
    let mut s = String::new();
    write!(s, "{:?}", "hello\n").unwrap();
    println!("string {}", s);
}
"#;

#[test]
fn mir_read_line_stdin_lock_escape_print() {
    assert_mir_run(
        "lock",
        LOCK_GUEST,
        b"hello\n",
        0,
        "lock n=6 \"hello\\n\"\n",
        "",
    );
}

#[test]
fn mir_read_line_bufreader_escape_print() {
    assert_mir_run(
        "bufreader",
        BUFREADER_GUEST,
        b"hello\nworld\n",
        0,
        "buf n1=6 \"hello\\n\" n2=6 \"world\\n\"\n",
        "",
    );
}

#[test]
fn mir_read_line_cursor_escape_print() {
    assert_mir_run(
        "cursor",
        CURSOR_GUEST,
        b"",
        0,
        "cursor n=6 \"hello\\n\"\n",
        "",
    );
}

#[test]
fn mir_escape_debug_print_completes() {
    assert_mir_run(
        "print",
        PRINT_GUEST,
        b"",
        0,
        "print \"hello\\n\"\nsecond plain\n",
        "",
    );
}

#[test]
fn mir_escape_slice_vec_sink() {
    assert_mir_run("vecsink", VEC_SINK_GUEST, b"", 0, "vec \"hello\\n\"\n", "");
}

#[test]
fn mir_escape_slice_string_sink() {
    assert_mir_run(
        "stringsink",
        STRING_SINK_GUEST,
        b"",
        0,
        "string \"hello\\n\"\n",
        "",
    );
}

/// The same guests with no MIR sysroot configured: the
/// modelled surface answers with the same streams and
/// exit codes, so the retirement changes nothing for
/// the default configuration.
#[test]
fn default_config_same_readline_surface() {
    let dir = temp_dir("default");
    let cases: [(&str, &[u8], i32, &str, &str); 4] = [
        (LOCK_GUEST, b"hello\n", 0, "lock n=6 \"hello\\n\"\n", ""),
        (
            PRINT_GUEST,
            b"",
            0,
            "print \"hello\\n\"\nsecond plain\n",
            "",
        ),
        (VEC_SINK_GUEST, b"", 0, "vec \"hello\\n\"\n", ""),
        (STRING_SINK_GUEST, b"", 0, "string \"hello\\n\"\n", ""),
    ];
    for (i, (src, stdin_bytes, code, stdout, stderr)) in
        cases.iter().enumerate()
    {
        let guest = fixture(&dir, &format!("guest{i}.rs"), src);
        let out = run_driver(&guest, &[], stdin_bytes);
        assert_eq!(
            out.status.code(),
            Some(*code),
            "default guest {i} exited wrong: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            *stdout,
            "default guest {i} printed the wrong stdout"
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stderr),
            *stderr,
            "default guest {i} printed the wrong stderr"
        );
    }
}
