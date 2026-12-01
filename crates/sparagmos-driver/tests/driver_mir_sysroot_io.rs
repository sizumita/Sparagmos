//! The stdio and process-lifecycle surface produced by
//! std's own MIR, end to end: with a MIR sysroot
//! configured (`--mir-sysroot`), the io/process family's
//! builtin claims are retired, so `std::io::stdio`'s
//! handle construction, the `io::Write` / `io::Read`
//! impls for the stdio handles, the buffered writer
//! machinery behind them, `std::process::exit` /
//! `process::abort` and std's runtime cleanup are
//! converted from the sysroot's MIR and executed by the
//! interpreter, over the libc descriptor shim at the
//! bottom. These tests assert the exact bytes on each
//! stream, the driver's exit code, the bytes read from
//! stdin, and the `io::Error` a failing read produces.
//!
//! The MIR sysroot is a host artifact, not a repo one:
//! the tests locate it through `SPARAGMOS_MIR_SYSROOT`,
//! falling back to `~/sysroot-mir-1.100.0-rel`, and skip
//! when it is absent (CI has none, and its behaviour
//! must stay the default one). The
//! default-configuration test at the end needs no
//! sysroot and always runs: the same guests produce the
//! same streams and exit codes with no MIR sysroot
//! configured.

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
        "sparagmos-driver-mir-sysroot-io-{}-{tag}",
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

/// The stdio write surface: direct `write_all` calls on
/// the stdout/stderr handles, a locked stdout write, a
/// heap buffer, and an explicit flush of an unterminated
/// tail, all through std's real buffered-writer bodies.
const WRITE_GUEST: &str = r#"use std::io::Write as _;
fn main() {
    let mut out = std::io::stdout();
    out.write_all(b"hello stdout\n").unwrap();
    let mut err = std::io::stderr();
    err.write_all(b"hello stderr\n").unwrap();
    {
        let mut lock = std::io::stdout().lock();
        lock.write_all(b"locked\n").unwrap();
    }
    let heap: Vec<u8> = b"heap bytes\n".to_vec();
    out.write_all(&heap).unwrap();
    out.write_all(b"tail-no-newline").unwrap();
    out.flush().unwrap();
    let mut err2 = std::io::stderr();
    err2.write_all(b"err-tail").unwrap();
    err2.flush().unwrap();
}
"#;

/// A guest that leaves output buffered and terminates
/// through `process::exit` with a runtime exit code:
/// std's own exit body runs the runtime cleanup that
/// flushes the line writer before the descriptor exit.
const EXIT_GUEST: &str = r#"use std::io::Write as _;
fn main() {
    std::io::stdout().write_all(b"before exit\n").unwrap();
    print!("no newline");
    std::process::exit(std::hint::black_box(3));
}
"#;

/// A stdin guest: `read_exact` over the real `Stdin`
/// body, then a one-byte `read`.
const READ_GUEST: &str = r#"use std::io::Read as _;
use std::io::Write as _;
fn main() {
    let mut buf = [0u8; 5];
    std::io::stdin().read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"hello");
    let mut one = [0u8; 1];
    let n = std::io::stdin().read(&mut one).unwrap();
    assert_eq!(n, 1);
    assert_eq!(one[0], b'R');
    std::io::stdout().write_all(b"read-ok\n").unwrap();
}
"#;

/// A failing read: `read_exact` past the end of stdin
/// produces std's own `io::Error` with kind
/// `UnexpectedEof`, built by the real read machinery.
const EOF_GUEST: &str = r#"use std::io::Read as _;
use std::io::Write as _;
fn main() {
    let mut buf = [0u8; 4];
    let r = std::io::stdin().read_exact(&mut buf);
    let kind = r.unwrap_err().kind();
    assert_eq!(kind, std::io::ErrorKind::UnexpectedEof);
    std::io::stdout().write_all(b"eof-kind-ok\n").unwrap();
}
"#;

#[test]
fn mir_stdio_write_streams_exact_bytes() {
    assert_mir_run(
        "write",
        WRITE_GUEST,
        b"",
        0,
        "hello stdout\nlocked\nheap bytes\ntail-no-newline",
        "hello stderr\nerr-tail",
    );
}

#[test]
fn mir_process_exit_code_and_cleanup_flush() {
    assert_mir_run("exit", EXIT_GUEST, b"", 3, "before exit\nno newline", "");
}

#[test]
fn mir_stdin_read_and_read_exact() {
    assert_mir_run("read", READ_GUEST, b"helloREST", 0, "read-ok\n", "");
}

#[test]
fn mir_io_error_unexpected_eof_from_real_read() {
    assert_mir_run("eof", EOF_GUEST, b"ab", 0, "eof-kind-ok\n", "");
}

#[test]
fn mir_buffered_tail_flushes_at_normal_exit() {
    // No explicit flush and no trailing newline: the
    // buffered tail reaches stdout because the
    // interpreter's exit sequence runs std's runtime
    // cleanup, as `lang_start` does natively.
    assert_mir_run(
        "tail",
        r#"use std::io::Write as _;
fn main() {
    let mut out = std::io::stdout();
    out.write_all(b"buffered tail").unwrap();
}
"#,
        b"",
        0,
        "buffered tail",
        "",
    );
}

/// The same guests with no MIR sysroot configured: the
/// modelled surface answers with the same streams and
/// exit codes, so the retirement changes nothing for
/// the default configuration.
#[test]
fn default_config_same_io_surface() {
    let dir = temp_dir("default");
    let cases: [(&str, &[u8], i32, &str, &str); 4] = [
        (
            WRITE_GUEST,
            b"",
            0,
            "hello stdout\nlocked\nheap bytes\ntail-no-newline",
            "hello stderr\nerr-tail",
        ),
        (EXIT_GUEST, b"", 3, "before exit\nno newline", ""),
        (READ_GUEST, b"helloREST", 0, "read-ok\n", ""),
        (EOF_GUEST, b"ab", 0, "eof-kind-ok\n", ""),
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
