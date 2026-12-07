//! The io `BufGuard` leaf under the MIR sysroot
//! (phase 2, Issue #1163): the one claim the
//! remaining-claims census counted as family (b)-14,
//! retired where std's own body serves it exactly.
//!
//! Retired by this family, pinned below:
//!
//! - `BufGuardRemaining`: `BufWriter::flush_buf`'s
//!   guard method (`&buffer[written..]`, the unwritten
//!   tail of the buffer the in-progress flush is
//!   draining). With the sysroot built by
//!   `-Zalways-encode-mir` the method's body is
//!   collected from std's own MIR -- a slice index over
//!   the buffer the guard borrows, bottoming out in the
//!   index family's retired bodies -- and the guard's
//!   own drop glue is collected with it, so the tail
//!   the guard restores into the writer's buffer on
//!   the error and unwind exits is restored by std's
//!   code as well. The battery measures the body
//!   against the native run over the flush shapes that
//!   reach the method: a short-writing inner writer
//!   (the remaining slice re-read after every partial
//!   write), an inner error mid-flush (the unwritten
//!   tail survives in `buffer()` and a second flush
//!   drains it), a zero-writing inner writer
//!   (`WriteZero`, the whole buffer kept), repeated
//!   flushes at a small capacity, a full default
//!   capacity drained through the guard, a panic in
//!   the inner writer mid-flush (the guard restores
//!   the tail while the unwind passes through it),
//!   and the `LineWriter` route into the same
//!   `flush_buf`.
//!
//! In the default configuration the model keeps
//! serving the method, and the `BufWriter` shapes
//! below stop where they stopped on the base
//! commit: the flush loop itself is served (the
//! chunks written before the stop are the guard's
//! remaining slices, in order), but the run ends at
//! the guard's `Drop` terminator, for which the
//! conversion drop-glue planner has no plan for the
//! function-local `BufGuard` type in that
//! configuration -- a pre-existing planner gap
//! outside this family (the `driver_run` write
//! battery pins the same stop), not a defect of the
//! method's model or of its body. The `LineWriter`
//! shape stops even earlier in that configuration,
//! on the shim's unconverted `memrchr_aligned` call
//! (the same helper the `char` searcher's backward
//! step stops on, recorded by the str pattern
//! search family), before any flush is reached;
//! under the sysroot its body is collected and the
//! route runs through the guard exactly. The
//! battery therefore pins the two configurations
//! separately: the default stop (exit 2, the stdout
//! prefix the loop produced, the stop named on
//! stderr) and the MIR sysroot's full native run.
//!
//! Every expectation below is the native output of
//! the same guest (rustc 1.100.0, `-O`). The MIR
//! sysroot is a host fixture, not a repository
//! input: the tests resolve it from
//! `SPARAGMOS_MIR_SYSROOT` or the standard build
//! location `~/sysroot-mir-1.100.0-rel`, and skip
//! the MIR half when it is absent (the default
//! halves need no sysroot and always run).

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
        "sparagmos-driver-bufguard-{}-{tag}",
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
    drop(child.stdin.take());
    child.wait_with_output().expect("failed to run sparagmos-driver")
}

fn assert_run(tag: &str, out: &Output, code: i32, stdout: &str, stderr: &str) {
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

/// One configuration's expected outcome for a guest
/// whose behaviour splits by configuration.
enum Expect {
    /// Exit code, exact stdout, exact stderr.
    Exact(i32, &'static str, &'static str),
    /// Exit code, exact stdout, and a stderr naming
    /// `needle` (the panic report of a guest whose
    /// writer panics: the report's thread-id word is
    /// the runtime's own, so only the message is
    /// pinned).
    ExactStdout(i32, &'static str, &'static str),
    /// The default configuration's stop at the
    /// guard's `Drop` terminator: exit code 2, the
    /// exact stdout the flush loop produced before
    /// the stop, and a stderr naming the terminator.
    DropStop(&'static str),
    /// A stop before the flush machinery is reached:
    /// exit code 2, the exact stdout produced before
    /// the stop, and a stderr naming `needle`.
    Stop(&'static str, &'static str),
}

fn assert_expect(tag: &str, out: &Output, expect: &Expect) {
    match expect {
        Expect::Exact(code, stdout, stderr) => {
            assert_run(tag, out, *code, stdout, stderr)
        }
        Expect::ExactStdout(code, stdout, needle) => {
            assert_eq!(
                out.status.code(),
                Some(*code),
                "guest {tag} exited wrong: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                *stdout,
                "guest {tag} printed the wrong stdout"
            );
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains(needle),
                "guest {tag} stderr lacks {needle:?}: {stderr}"
            );
        }
        Expect::DropStop(stdout) => {
            assert_eq!(
                out.status.code(),
                Some(2),
                "guest {tag} exited wrong: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                *stdout,
                "guest {tag} printed the wrong stdout"
            );
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains("unsupported terminator: Drop"),
                "guest {tag} stderr lacks the drop stop: {stderr}"
            );
        }
        Expect::Stop(stdout, needle) => {
            assert_eq!(
                out.status.code(),
                Some(2),
                "guest {tag} exited wrong: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                *stdout,
                "guest {tag} printed the wrong stdout"
            );
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains(needle),
                "guest {tag} stderr lacks {needle:?}: {stderr}"
            );
        }
    }
}

/// Run `src` in both configurations and require a
/// per-configuration outcome.
fn assert_split(
    tag: &str,
    src: &str,
    default: &Expect,
    mir: &Expect,
) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_expect(&format!("{tag}/default"), &out, default);
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
        &[],
    );
    assert_expect(&format!("{tag}/mir"), &out, mir);
}

const SHORT_WRITE_SRC: &str = r#"
use std::io::{BufWriter, Write};
struct ShortPrint;
impl Write for ShortPrint {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = buf.len().min(3);
        print!("[{}]", String::from_utf8_lossy(&buf[..n]));
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}
fn main() {
    let mut w = BufWriter::new(ShortPrint);
    w.write_all(b"hello world").unwrap();
    w.flush().unwrap();
    println!("flushed");
}
"#;

#[test]
fn short_write_flush_loop() {
    assert_split(
        "short-write",
        SHORT_WRITE_SRC,
        &Expect::DropStop("[hel][lo ][wor][ld]"),
        &Expect::Exact(0, "[hel][lo ][wor][ld]flushed\n", ""),
    );
}

const ERROR_RESTORE_SRC: &str = r#"
use std::io::{BufWriter, Error, ErrorKind, Write};
struct Flaky { failed: bool }
impl Write for Flaky {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = buf.len().min(3);
        if n == 3 && !self.failed && buf[0] == b'l' {
            self.failed = true;
            return Err(Error::new(ErrorKind::Other, "boom"));
        }
        print!("[{}]", String::from_utf8_lossy(&buf[..n]));
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}
fn main() {
    let mut w = BufWriter::new(Flaky { failed: false });
    w.write_all(b"hello world").unwrap();
    match w.flush() {
        Ok(()) => println!("first flush ok"),
        Err(e) => println!("first flush err: {}", e.kind() == ErrorKind::Other),
    }
    println!("buffered now: {}", String::from_utf8_lossy(w.buffer()));
    w.flush().unwrap();
    println!("second flush ok, buffered: {:?}", w.buffer());
}
"#;

#[test]
fn error_mid_flush_restores_tail() {
    assert_split(
        "error-restore",
        ERROR_RESTORE_SRC,
        &Expect::DropStop("[hel]"),
        &Expect::Exact(
            0,
            "[hel]first flush err: true\nbuffered now: lo world\n\
             [lo ][wor][ld]second flush ok, buffered: []\n",
            "",
        ),
    );
}

const ZERO_WRITE_SRC: &str = r#"
use std::io::{BufWriter, ErrorKind, Write};
struct Zero;
impl Write for Zero {
    fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> { Ok(0) }
    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}
fn main() {
    let mut w = BufWriter::new(Zero);
    w.write_all(b"abc").unwrap();
    match w.flush() {
        Ok(()) => println!("flush ok"),
        Err(e) => println!("flush err writezero: {}", e.kind() == ErrorKind::WriteZero),
    }
    println!("buffered: {}", String::from_utf8_lossy(w.buffer()));
}
"#;

#[test]
fn zero_write_keeps_buffer() {
    assert_split(
        "zero-write",
        ZERO_WRITE_SRC,
        &Expect::DropStop(""),
        &Expect::Exact(
            0,
            "flush err writezero: true\nbuffered: abc\n",
            "",
        ),
    );
}

const SMALL_CAPACITY_SRC: &str = r#"
use std::io::{BufWriter, Write};
struct Short { max: usize }
impl Write for Short {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = buf.len().min(self.max);
        print!("<{}>", String::from_utf8_lossy(&buf[..n]));
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}
fn main() {
    let mut w = BufWriter::with_capacity(4, Short { max: 2 });
    w.write_all(b"ab").unwrap();
    w.write_all(b"cdef").unwrap();
    w.flush().unwrap();
    w.write_all(b"ghij").unwrap();
    w.flush().unwrap();
    println!("done {:?}", w.buffer());
}
"#;

#[test]
fn small_capacity_repeated_flushes() {
    assert_split(
        "small-capacity",
        SMALL_CAPACITY_SRC,
        &Expect::DropStop("<ab>"),
        &Expect::Exact(0, "<ab><cd><ef><gh><ij>done []\n", ""),
    );
}

const FULL_CAPACITY_SRC: &str = r#"
use std::io::{BufWriter, Write};
struct Count;
impl Write for Count {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = buf.len().min(1000);
        print!("({})", n);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}
fn main() {
    let mut w = BufWriter::new(Count);
    let chunk = vec![b'x'; 1024];
    for _ in 0..8 {
        w.write_all(&chunk).unwrap();
    }
    w.write_all(b"y").unwrap();
    w.flush().unwrap();
    println!("done");
}
"#;

#[test]
fn full_capacity_drain() {
    assert_split(
        "full-capacity",
        FULL_CAPACITY_SRC,
        &Expect::DropStop(
            "(1000)(1000)(1000)(1000)(1000)(1000)(1000)(1000)(192)",
        ),
        &Expect::Exact(
            0,
            "(1000)(1000)(1000)(1000)(1000)(1000)(1000)(1000)(192)(1)done\n",
            "",
        ),
    );
}

const PANIC_RESTORE_SRC: &str = r#"
use std::io::{BufWriter, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
struct Panicky { armed: bool }
impl Write for Panicky {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = buf.len().min(4);
        print!("[{}]", String::from_utf8_lossy(&buf[..n]));
        if self.armed && buf[0] == b'o' {
            self.armed = false;
            panic!("writer blew up");
        }
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}
fn main() {
    let mut w = BufWriter::new(Panicky { armed: true });
    w.write_all(b"hello world").unwrap();
    let r = catch_unwind(AssertUnwindSafe(|| {
        let _ = w.flush();
    }));
    println!("caught: {}", r.is_err());
    println!("buffered: {}", String::from_utf8_lossy(w.buffer()));
    w.flush().unwrap();
    println!("recovered");
}
"#;

#[test]
fn panic_mid_flush_unwind_restores() {
    assert_split(
        "panic-restore",
        PANIC_RESTORE_SRC,
        &Expect::DropStop("[hell][o wo]"),
        &Expect::ExactStdout(
            0,
            "[hell][o wo]caught: true\nbuffered: o world\n\
             [o wo][rld]recovered\n",
            "writer blew up",
        ),
    );
}

const LINE_WRITER_SRC: &str = r#"
use std::io::{LineWriter, Write};
struct Short;
impl Write for Short {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = buf.len().min(3);
        print!("[{}]", String::from_utf8_lossy(&buf[..n]));
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}
fn main() {
    let mut w = LineWriter::new(Short);
    w.write_all(b"hello\nworld\n").unwrap();
    println!("lined");
}
"#;

#[test]
fn line_writer_route() {
    assert_split(
        "line-writer",
        LINE_WRITER_SRC,
        &Expect::Stop("", "memrchr_aligned"),
        &Expect::Exact(0, "[hel][lo\n][wor][ld\n]lined\n", ""),
    );
}
