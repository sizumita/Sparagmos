use super::{Command, Output, Path, fixture, run_driver, run_driver_extra, temp_dir};


/// Run the driver with real child processes enabled
/// (`--guest-process-host`): the guest's `std::process`
/// children start on the host.
fn run_driver_with_process_host(src: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .arg("--guest-process-host")
        .output()
        .expect("failed to run sparagmos-driver")
}

/// Run the driver with the process host, killing it once
/// `timeout` elapses: the guard for the read-before-wait
/// stdio tests below, whose guest reads a child's wired
/// stream to its end before waiting on the child. A wiring
/// regression makes that read block forever (the bytes sit
/// undelivered, or a duplicated writer end never closes),
/// and the test must fail with the captured output, not
/// hang the suite.
fn run_driver_with_process_host_timeout(
    src: &Path,
    extra: &[&str],
    dir: &Path,
    timeout: std::time::Duration,
) -> Output {
    let stdout_path = dir.join("driver-stdout.txt");
    let stderr_path = dir.join("driver-stderr.txt");
    let stdout_file = std::fs::File::create(&stdout_path).unwrap();
    let stderr_file = std::fs::File::create(&stderr_path).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .arg("--guest-process-host")
        .args(extra)
        .stdout(std::process::Stdio::from(stdout_file))
        .stderr(std::process::Stdio::from(stderr_file))
        .spawn()
        .expect("failed to run sparagmos-driver");
    let start = std::time::Instant::now();
    let status = loop {
        match child.try_wait().unwrap() {
            Some(status) => break status,
            None => {
                if start.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!(
                        "driver did not finish within {timeout:?}: \
                         the guest blocked (stdout: {:?}, stderr: {:?})",
                        std::fs::read_to_string(&stdout_path)
                            .unwrap_or_default(),
                        std::fs::read_to_string(&stderr_path)
                            .unwrap_or_default(),
                    );
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    };
    Output {
        status,
        stdout: std::fs::read(&stdout_path).unwrap(),
        stderr: std::fs::read(&stderr_path).unwrap(),
    }
}

const PROCESS_EXIT_SRC: &str = r#"
fn main() {
    println!("before");
    std::process::exit(7);
}
"#;

const EXIT_CODE_SRC: &str = r#"
fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(3)
}
"#;

#[test]
fn run_mode_process_exit_and_exit_code() {
    let dir = temp_dir("exit-codes");
    let src = fixture(&dir, "exit.rs", PROCESS_EXIT_SRC);
    let out = run_driver(&src);
    assert_eq!(out.status.code(), Some(7), "process::exit(7)");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "before\n");
    let src = fixture(&dir, "exitcode.rs", EXIT_CODE_SRC);
    let out = run_driver(&src);
    assert_eq!(out.status.code(), Some(3), "ExitCode::from(3)");
}

const RESULT_OK_SRC: &str = r#"
fn main() -> Result<(), String> {
    println!("hello");
    Ok(())
}
"#;

const RESULT_ERR_SRC: &str = r#"
fn main() -> Result<(), String> {
    Err("boom".to_string())
}
"#;

const RESULT_ERR_IO_SRC: &str = r#"
fn main() -> Result<(), std::io::Error> {
    Err(std::io::Error::from_raw_os_error(2))
}
"#;

const RESULT_OK_TAIL_U8_SRC: &str = r#"
fn main() -> Result<(), u8> {
    Ok(())
}
"#;

const RESULT_OK_TAIL_IO_SRC: &str = r#"
fn main() -> Result<(), std::io::Error> {
    Ok(())
}
"#;

const RESULT_OK_TAIL_NESTED_SRC: &str = r#"
fn main() -> Result<Result<(), String>, String> {
    Ok(Ok(()))
}
"#;

#[test]
fn run_mode_termination_result_ok_tail_only() {
    // A tail-only `fn main() -> Result<(), E>` (the shape of
    // the rfc-1937 termination-trait tests): the returned
    // value reaches the driver through the interpreter's
    // byte-model read of the return place, where the `Ok`
    // payload `()` -- a zero-sized generic field of `Result`
    // -- carries the codec's empty-aggregate spelling of the
    // unique zero-sized value instead of the unit value the
    // aggregate builders mint. The `Termination` walk reads
    // the payload under its declared type and must accept
    // that spelling, exactly as the interpreter's own
    // equality machinery equates the two spellings;
    // classifying it as a malformed Result misreports a
    // successful program with exit code 2.
    let dir = temp_dir("termination-result-tail");
    let src = fixture(&dir, "ok_u8.rs", RESULT_OK_TAIL_U8_SRC);
    let out = run_driver(&src);
    assert_eq!(out.status.code(), Some(0), "Result::Ok (u8 tail)");
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
    let src = fixture(&dir, "ok_io.rs", RESULT_OK_TAIL_IO_SRC);
    let out = run_driver(&src);
    assert_eq!(out.status.code(), Some(0), "Result::Ok (io tail)");
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
    let src = fixture(&dir, "ok_nested.rs", RESULT_OK_TAIL_NESTED_SRC);
    let out = run_driver(&src);
    assert_eq!(out.status.code(), Some(0), "Result::Ok (nested tail)");
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
}

#[test]
fn run_mode_termination_result_report() {
    // A `fn main() -> Result<_, _>` entry reports through
    // `Termination`: `Ok` exits 0, `Err` writes `Error: {err:?}`
    // to stderr and exits with `ExitCode::FAILURE` (1).
    let dir = temp_dir("termination-result");
    let src = fixture(&dir, "ok.rs", RESULT_OK_SRC);
    let out = run_driver(&src);
    assert_eq!(out.status.code(), Some(0), "Result::Ok");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hello\n");
    let src = fixture(&dir, "err.rs", RESULT_ERR_SRC);
    let out = run_driver(&src);
    assert_eq!(out.status.code(), Some(1), "Result::Err(String)");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "Error: \"boom\"\n"
    );
    let src = fixture(&dir, "err_io.rs", RESULT_ERR_IO_SRC);
    let out = run_driver(&src);
    assert_eq!(out.status.code(), Some(1), "Result::Err(io::Error)");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "Error: Os { code: 2, kind: NotFound, \
         message: \"No such file or directory\" }\n"
    );
}

const RESULT_ERR_REVERSE_I32_SRC: &str = r#"
use std::cmp::Reverse;

fn main() -> Result<(), Reverse<i32>> {
    Err(Reverse(42))
}
"#;

const RESULT_ERR_REVERSE_PATHBUF_SRC: &str = r#"
use std::cmp::Reverse;
use std::path::PathBuf;

fn main() -> Result<(), Reverse<PathBuf>> {
    Err(Reverse(PathBuf::from("hello")))
}
"#;

const RESULT_ERR_WRAPPING_STRING_SRC: &str = r#"
use std::num::Wrapping;

fn main() -> Result<(), Wrapping<String>> {
    Err(Wrapping(String::from("hello")))
}
"#;

const RESULT_ERR_WRAPPING_I32_SRC: &str = r#"
use std::num::Wrapping;

fn main() -> Result<(), Wrapping<i32>> {
    Err(Wrapping(7))
}
"#;

#[test]
fn run_mode_termination_reverse_wrapping_report() {
    // The one-field transparent wrappers `Reverse` / `Wrapping`
    // as a report payload: the rendering matches native, and
    // the payload's drop glue is accounted for by the held
    // value's glue (the wrappers have no `Drop` impl of their
    // own), so the run exits 1 like native instead of failing
    // the drop accounting after rendering. Paired with
    // `run_mode_termination_range_from_pathbuf_report`.
    let dir = temp_dir("termination-reverse-wrapping");
    let src = fixture(&dir, "err_reverse_i32.rs", RESULT_ERR_REVERSE_I32_SRC);
    let out = run_driver(&src);
    assert_eq!(out.status.code(), Some(1), "Result::Err(Reverse<i32>)");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "Error: Reverse(42)\n"
    );
    let src = fixture(
        &dir,
        "err_reverse_pathbuf.rs",
        RESULT_ERR_REVERSE_PATHBUF_SRC,
    );
    let out = run_driver(&src);
    assert_eq!(
        out.status.code(),
        Some(1),
        "Result::Err(Reverse<PathBuf>)"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "Error: Reverse(\"hello\")\n"
    );
    let src = fixture(
        &dir,
        "err_wrapping_string.rs",
        RESULT_ERR_WRAPPING_STRING_SRC,
    );
    let out = run_driver(&src);
    assert_eq!(
        out.status.code(),
        Some(1),
        "Result::Err(Wrapping<String>)"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "Error: \"hello\"\n"
    );
    let src = fixture(&dir, "err_wrapping_i32.rs", RESULT_ERR_WRAPPING_I32_SRC);
    let out = run_driver(&src);
    assert_eq!(out.status.code(), Some(1), "Result::Err(Wrapping<i32>)");
    assert_eq!(String::from_utf8_lossy(&out.stderr), "Error: 7\n");
    assert!(
        out.stdout.is_empty(),
        "the report writes nothing to stdout: {:?}",
        String::from_utf8_lossy(&out.stdout)
    );
}

const RESULT_OK_EXIT_CODE_SRC: &str = r#"
fn main() -> Result<std::process::ExitCode, String> {
    Ok(std::process::ExitCode::from(3))
}
"#;

const RESULT_NESTED_ERR_SRC: &str = r#"
fn main() -> Result<Result<(), String>, String> {
    Ok(Err("inner".to_string()))
}
"#;

const RESULT_NESTED_OK_SRC: &str = r#"
fn main() -> Result<Result<(), String>, String> {
    println!("deep");
    Ok(Ok(()))
}
"#;

const RESULT_NESTED_EXIT_CODE_SRC: &str = r#"
fn main() -> Result<Result<std::process::ExitCode, String>, String> {
    Ok(Ok(std::process::ExitCode::from(5)))
}
"#;

const RESULT_ERR_RC_SRC: &str = r#"
fn main() -> Result<(), std::rc::Rc<String>> {
    Err(std::rc::Rc::new(String::from("boom")))
}
"#;

#[test]
fn run_mode_termination_result_delegates_and_renders_live() {
    // `Result<T, E>::report` delegates `Ok` to `T::report`: an
    // `ExitCode` payload yields its code (not an unconditional
    // 0), and a nested `Result` recurses -- its own `Err`
    // prints and fails, its own `Ok(ExitCode)` yields the code.
    // An `Err` payload that points into the run's allocations
    // (an `Rc`) renders its actual Debug text, not the value's
    // structural form: the report is rendered by the interpreter
    // that executed the entry, before its state is discarded.
    let dir = temp_dir("termination-delegate");
    let src = fixture(&dir, "ok_exit_code.rs", RESULT_OK_EXIT_CODE_SRC);
    let out = run_driver(&src);
    assert_eq!(out.status.code(), Some(3), "Ok(ExitCode::from(3))");
    let src = fixture(&dir, "nested_err.rs", RESULT_NESTED_ERR_SRC);
    let out = run_driver(&src);
    assert_eq!(out.status.code(), Some(1), "Ok(Err(..))");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "Error: \"inner\"\n"
    );
    let src = fixture(&dir, "nested_ok.rs", RESULT_NESTED_OK_SRC);
    let out = run_driver(&src);
    assert_eq!(out.status.code(), Some(0), "Ok(Ok(()))");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "deep\n");
    let src = fixture(&dir, "nested_exit_code.rs", RESULT_NESTED_EXIT_CODE_SRC);
    let out = run_driver(&src);
    assert_eq!(out.status.code(), Some(5), "Ok(Ok(ExitCode::from(5)))");
    let src = fixture(&dir, "err_rc.rs", RESULT_ERR_RC_SRC);
    let out = run_driver(&src);
    assert_eq!(out.status.code(), Some(1), "Err(Rc<String>)");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "Error: \"boom\"\n"
    );
}

const RESULT_ERR_PANICKING_DEBUG_SRC: &str = r#"
use std::fmt;
struct Boom;
impl fmt::Debug for Boom {
    fn fmt(&self, _f: &mut fmt::Formatter<'_>) -> fmt::Result {
        panic!("fmt exploded");
    }
}
fn main() -> Result<(), Boom> {
    Err(Boom)
}
"#;

const RESULT_ERR_EXITING_DEBUG_SRC: &str = r#"
use std::fmt;
struct Exiter;
impl fmt::Debug for Exiter {
    fn fmt(&self, _f: &mut fmt::Formatter<'_>) -> fmt::Result {
        std::process::exit(7);
    }
}
fn main() -> Result<(), Exiter> {
    Err(Exiter)
}
"#;

const RESULT_ERR_TLS_DTOR_ORDER_SRC: &str = r#"
use std::cell::RefCell;
struct Guard;
impl Drop for Guard {
    fn drop(&mut self) {
        eprintln!("tls dtor ran");
    }
}
thread_local! {
    static GUARD: RefCell<Option<Guard>> = RefCell::new(None);
}
fn main() -> Result<(), String> {
    GUARD.with(|g| *g.borrow_mut() = Some(Guard));
    Err("boom".to_string())
}
"#;

const RESULT_ERR_TLS_READING_DEBUG_SRC: &str = r#"
use std::cell::RefCell;
use std::fmt;
thread_local! {
    static VAL: RefCell<Option<String>> = RefCell::new(None);
}
struct E;
impl fmt::Debug for E {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = VAL.with(|v| v.borrow().clone());
        write!(f, "val={s:?}")
    }
}
fn main() -> Result<(), E> {
    VAL.with(|v| *v.borrow_mut() = Some("alive".to_string()));
    Err(E)
}
"#;

#[test]
fn run_mode_termination_report_guest_outcomes_and_tls_order() {
    // The report's rendering is guest execution: a panic inside
    // the `Err` payload's `Debug` body is the run's outcome (the
    // guest-panic exit, reported like any guest panic), and a
    // `process::exit` there passes its code through -- neither
    // collapses into the report's own failure exit with a
    // structural stand-in for the payload. The report also
    // applies before the entry thread's TLS destructors run, so
    // its line precedes destructor output in stderr, and a
    // `Debug` body that reads TLS still sees it alive.
    let dir = temp_dir("termination-report-outcomes");
    let src = fixture(&dir, "err_panicking_debug.rs", RESULT_ERR_PANICKING_DEBUG_SRC);
    let out = run_driver(&src);
    assert_eq!(out.status.code(), Some(101), "panic in Debug::fmt");
    // The report's `Error: ` prefix is written before the
    // formatting starts (the native order), so it stands even
    // though the formatting panicked: it precedes the panic's
    // own report (std's default hook output, printed when the
    // panic is raised).
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        format!(
            "Error: \nthread 'main' (1) panicked at {}:6:9:\nfmt exploded\nnote: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n",
            src.display()
        )
        .as_str()
    );
    let src = fixture(&dir, "err_exiting_debug.rs", RESULT_ERR_EXITING_DEBUG_SRC);
    let out = run_driver(&src);
    assert_eq!(out.status.code(), Some(7), "process::exit in Debug::fmt");
    // Likewise the already-written prefix is the whole stderr
    // when the formatting exits the process.
    assert_eq!(String::from_utf8_lossy(&out.stderr), "Error: ");
    let src = fixture(&dir, "err_tls_dtor_order.rs", RESULT_ERR_TLS_DTOR_ORDER_SRC);
    let out = run_driver(&src);
    assert_eq!(out.status.code(), Some(1), "Err with TLS destructor");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "Error: \"boom\"\ntls dtor ran\n"
    );
    let src = fixture(&dir, "err_tls_reading_debug.rs", RESULT_ERR_TLS_READING_DEBUG_SRC);
    let out = run_driver(&src);
    assert_eq!(out.status.code(), Some(1), "Debug::fmt reads TLS");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "Error: val=Some(\"alive\")\n"
    );
}


const RESULT_ERR_DROPPING_SRC: &str = r#"
use std::fmt;
struct E;
impl fmt::Debug for E {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "E") }
}
impl Drop for E {
    fn drop(&mut self) { eprintln!("error dropped"); }
}
fn main() -> Result<(), E> { Err(E) }
"#;

const RESULT_ERR_DROP_EXITS_SRC: &str = r#"
use std::fmt;
struct E;
impl fmt::Debug for E {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "E") }
}
impl Drop for E {
    fn drop(&mut self) {
        eprintln!("error dropped");
        std::process::exit(7);
    }
}
fn main() -> Result<(), E> { Err(E) }
"#;

const RESULT_ERR_DROP_PANICS_SRC: &str = r#"
use std::fmt;
struct E;
impl fmt::Debug for E {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "E") }
}
impl Drop for E {
    fn drop(&mut self) { panic!("drop panicked"); }
}
fn main() -> Result<(), E> { Err(E) }
"#;

const RESULT_ERR_DROP_TLS_ORDER_SRC: &str = r#"
use std::cell::RefCell;
use std::fmt;
struct Guard;
impl Drop for Guard {
    fn drop(&mut self) { eprintln!("tls dtor ran"); }
}
thread_local! {
    static GUARD: RefCell<Option<Guard>> = RefCell::new(None);
}
struct E;
impl fmt::Debug for E {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "E") }
}
impl Drop for E {
    fn drop(&mut self) { eprintln!("error dropped"); }
}
fn main() -> Result<(), E> {
    GUARD.with(|g| *g.borrow_mut() = Some(Guard));
    Err(E)
}
"#;

const RESULT_ERR_SIDE_EFFECT_DEBUG_SRC: &str = r#"
use std::fmt;
struct E;
impl fmt::Debug for E {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        eprintln!("side effect");
        write!(f, "E")
    }
}
fn main() -> Result<(), E> { Err(E) }
"#;

const RESULT_ERR_SIDE_EFFECT_EXIT_DEBUG_SRC: &str = r#"
use std::fmt;
struct E;
impl fmt::Debug for E {
    fn fmt(&self, _f: &mut fmt::Formatter<'_>) -> fmt::Result {
        eprintln!("side effect");
        std::process::exit(5);
    }
}
fn main() -> Result<(), E> { Err(E) }
"#;

const RESULT_ERR_SIDE_EFFECT_PANIC_DEBUG_SRC: &str = r#"
use std::fmt;
struct E;
impl fmt::Debug for E {
    fn fmt(&self, _f: &mut fmt::Formatter<'_>) -> fmt::Result {
        eprintln!("side effect");
        panic!("fmt panicked");
    }
}
fn main() -> Result<(), E> { Err(E) }
"#;

#[test]
fn run_mode_termination_report_drops_payload_and_prefix_order() {
    // The native `Result::report` writes the `Error: ` prefix
    // before it formats the payload, prints the formatted
    // payload, and then consumes and drops the error -- all
    // before the thread's TLS destructors run. So: stderr the
    // payload's `Debug` body writes follows the prefix (and
    // the prefix stands when the formatting exits or panics);
    // the payload's destructor runs after the whole
    // `Error: ...` line, its own guest outcome (an exit, a
    // panic) replaces the report's failure exit, and it still
    // precedes TLS destructor output.
    let dir = temp_dir("termination-report-drop");
    let src = fixture(&dir, "err_dropping.rs", RESULT_ERR_DROPPING_SRC);
    let out = run_driver(&src);
    assert_eq!(out.status.code(), Some(1), "dropping Err payload");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "Error: E\nerror dropped\n"
    );
    let src = fixture(&dir, "err_drop_exits.rs", RESULT_ERR_DROP_EXITS_SRC);
    let out = run_driver(&src);
    assert_eq!(out.status.code(), Some(7), "process::exit in payload Drop");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "Error: E\nerror dropped\n"
    );
    let src = fixture(&dir, "err_drop_panics.rs", RESULT_ERR_DROP_PANICS_SRC);
    let out = run_driver(&src);
    assert_eq!(out.status.code(), Some(101), "panic in payload Drop");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        format!(
            "Error: E\n\nthread 'main' (1) panicked at {}:8:26:\ndrop panicked\nnote: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n",
            src.display()
        )
        .as_str()
    );
    let src = fixture(&dir, "err_drop_tls_order.rs", RESULT_ERR_DROP_TLS_ORDER_SRC);
    let out = run_driver(&src);
    assert_eq!(out.status.code(), Some(1), "payload Drop before TLS dtors");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "Error: E\nerror dropped\ntls dtor ran\n"
    );
    let src = fixture(&dir, "err_side_effect_debug.rs", RESULT_ERR_SIDE_EFFECT_DEBUG_SRC);
    let out = run_driver(&src);
    assert_eq!(out.status.code(), Some(1), "Debug::fmt writes to stderr");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "Error: side effect\nE\n"
    );
    let src = fixture(&dir, "err_side_effect_exit_debug.rs", RESULT_ERR_SIDE_EFFECT_EXIT_DEBUG_SRC);
    let out = run_driver(&src);
    assert_eq!(out.status.code(), Some(5), "process::exit in Debug::fmt keeps prefix");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "Error: side effect\n"
    );
    let src = fixture(&dir, "err_side_effect_panic_debug.rs", RESULT_ERR_SIDE_EFFECT_PANIC_DEBUG_SRC);
    let out = run_driver(&src);
    assert_eq!(out.status.code(), Some(101), "panic in Debug::fmt keeps prefix");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        format!(
            "Error: side effect\n\nthread 'main' (1) panicked at {}:7:9:\nfmt panicked\nnote: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n",
            src.display()
        )
        .as_str()
    );
}

// ---- Lane II: process model (issue #144) ----
// The process model never starts a child process. Spawning a
// program that cannot be resolved answers the io::Error the OS
// would produce (shape and kind included, through the guest
// bitpacked representation and the modelled OS error table); a
// program that does resolve is a named unsupported error, never
// a silent success.

const SPAWN_NONEXISTENT_SRC: &str = r#"
use std::io::ErrorKind;
use std::process::Command;
fn main() {
    let e = Command::new("definitely-not-a-real-program-xyz").spawn().unwrap_err();
    println!("kind={:?}", e.kind());
    println!("raw={:?}", e.raw_os_error());
    assert_eq!(e.kind(), ErrorKind::NotFound);
    println!("spawn-nonexistent-ok");
}
"#;

#[test]
fn run_mode_process_spawn_nonexistent_error_kind() {
    let dir = temp_dir("proc-spawn-nonexistent");
    let src = fixture(&dir, "spawn_nonexistent.rs", SPAWN_NONEXISTENT_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "kind=NotFound\nraw=Some(2)\nspawn-nonexistent-ok\n"
    );
}

const SPAWN_ERROR_SHAPES_SRC: &str = r#"
use std::io::ErrorKind;
use std::process::Command;
fn main() {
    let dir = Command::new("/tmp").spawn().unwrap_err().kind();
    assert_eq!(dir, ErrorKind::PermissionDenied);
    let nul = Command::new("whatever").arg("a\0b").spawn().unwrap_err().kind();
    assert_eq!(nul, ErrorKind::InvalidInput);
    let cwd = Command::new("whatever")
        .current_dir("/no/such/dir-xyz")
        .spawn()
        .unwrap_err()
        .kind();
    assert_eq!(cwd, ErrorKind::NotFound);
    println!("error-shapes-ok");
}
"#;

#[test]
fn run_mode_process_spawn_error_shapes() {
    let dir = temp_dir("proc-spawn-shapes");
    let src = fixture(&dir, "spawn_shapes.rs", SPAWN_ERROR_SHAPES_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "error-shapes-ok\n");
}

const CURRENT_EXE_SRC: &str = r#"
fn main() {
    let p = std::env::current_exe().unwrap();
    let q = std::env::current_exe().unwrap();
    assert!(p == q);
    assert!(std::process::id() > 0);
    println!("current-exe-ok");
}
"#;

#[test]
fn run_mode_process_current_exe_and_id() {
    let dir = temp_dir("proc-current-exe");
    let src = fixture(&dir, "current_exe.rs", CURRENT_EXE_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "current-exe-ok\n");
}

const SPAWN_RESOLVABLE_SRC: &str = r#"
fn main() {
    let _ = std::process::Command::new("ls").spawn();
    println!("must not reach here");
}
"#;

#[test]
fn run_mode_process_spawn_resolvable_is_named_error() {
    let dir = temp_dir("proc-spawn-resolvable");
    let src = fixture(&dir, "spawn_resolvable.rs", SPAWN_RESOLVABLE_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr={stderr}");
    assert!(
        stderr.contains("does not start child processes"),
        "stderr={stderr}"
    );
}


const PROCESS_HOST_NON_UTF8_ARG_SRC: &str = r#"
// The `process/issue-20091` shape: the guest re-executes
// itself with an argument that is not valid UTF-8; the
// child run observes two arguments and exits successfully.
#[cfg(unix)]
fn main() {
    use std::env;
    use std::ffi::OsStr;
    use std::os::unix::prelude::*;
    use std::process::Command;
    if env::args().len() == 1 {
        assert!(Command::new(&env::current_exe().unwrap())
            .arg(<OsStr as OsStrExt>::from_bytes(b"\xff"))
            .status()
            .unwrap()
            .success());
        println!("non-utf8-arg-ok");
    }
}
#[cfg(not(unix))]
fn main() {}
"#;

#[test]
fn run_mode_process_host_non_utf8_self_arg() {
    let dir = temp_dir("proc-host-non-utf8-arg");
    let src = fixture(&dir, "non_utf8_arg.rs", PROCESS_HOST_NON_UTF8_ARG_SRC);
    let out = run_driver_with_process_host(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "non-utf8-arg-ok\n"
    );
}

// ---- Process host (issue #515) ----
// With `--guest-process-host`, a run's children really start
// on the host: `output` / `status` report the child's real
// exit status and captured streams, `spawn` hands the guest
// a live `Child`, and a child naming the guest's own
// executable re-runs the guest program under the driver.

const PROCESS_HOST_OUTPUT_SRC: &str = r#"
use std::process::Command;
fn main() {
    let out = Command::new("echo").arg("hello-child").output().unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "hello-child\n");
    let out = Command::new("sh")
        .arg("-c")
        .arg("echo oops >&2; exit 3")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(String::from_utf8(out.stderr).unwrap(), "oops\n");
    let status = Command::new("false").status().unwrap();
    assert!(!status.success());
    assert_eq!(status.code(), Some(1));
    println!("process-host-output-ok");
}
"#;

#[test]
fn run_mode_process_host_output_and_status() {
    let dir = temp_dir("proc-host-output");
    let src = fixture(&dir, "process_host_output.rs", PROCESS_HOST_OUTPUT_SRC);
    let out = run_driver_with_process_host(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "process-host-output-ok\n"
    );
}

const PROCESS_HOST_ENV_CWD_SRC: &str = r#"
use std::process::Command;
fn main() {
    let out = Command::new("sh")
        .arg("-c")
        .arg("echo $MARKER; pwd")
        .env("MARKER", "zap")
        .current_dir("/tmp")
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("zap\n"), "env missing: {text}");
    assert!(text.contains("/tmp\n"), "cwd missing: {text}");
    println!("process-host-env-cwd-ok");
}
"#;

#[test]
fn run_mode_process_host_env_and_cwd() {
    let dir = temp_dir("proc-host-env-cwd");
    let src = fixture(&dir, "process_host_env_cwd.rs", PROCESS_HOST_ENV_CWD_SRC);
    let out = run_driver_with_process_host(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "process-host-env-cwd-ok\n"
    );
}

const PROCESS_HOST_ENVS_SRC: &str = r#"
use std::collections::{BTreeMap, HashMap};
use std::process::Command;
fn main() {
    // `Command::envs` is served by its converted std body,
    // which reaches `CommandEnv::set` through the inlined
    // `env_mut()` -- a `&mut command.env` place read. Both map
    // flavours must land in the child's environment.
    let mut hash: HashMap<String, String> = HashMap::new();
    hash.insert("ENVS_MARKER".to_string(), "from-hash".to_string());
    let out = Command::new("sh")
        .arg("-c")
        .arg("echo $ENVS_MARKER")
        .env_clear()
        .envs(&hash)
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("from-hash\n"), "hash envs missing: {text}");
    let mut btree: BTreeMap<String, String> = BTreeMap::new();
    btree.insert("ENVS_MARKER".to_string(), "from-btree".to_string());
    let out = Command::new("sh")
        .arg("-c")
        .arg("echo $ENVS_MARKER")
        .env_clear()
        .envs(&btree)
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("from-btree\n"), "btree envs missing: {text}");
    println!("process-host-envs-ok");
}
"#;

#[test]
fn run_mode_process_host_envs_from_map() {
    let dir = temp_dir("proc-host-envs");
    let src = fixture(&dir, "process_host_envs.rs", PROCESS_HOST_ENVS_SRC);
    let out = run_driver_with_process_host(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "process-host-envs-ok\n"
    );
}

const PROCESS_HOST_SPAWN_SRC: &str = r#"
use std::process::{Command, Stdio};
fn main() {
    // spawn + wait_with_output over a piped stream.
    let child = Command::new("echo")
        .arg("piped-bytes")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    assert!(child.id() > 0);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "piped-bytes\n");
    // try_wait observes a running child, then wait reaps it.
    let mut child = Command::new("sleep").arg("0.3").spawn().unwrap();
    assert!(child.try_wait().unwrap().is_none());
    let status = child.wait().unwrap();
    assert!(status.success());
    let again = child.try_wait().unwrap().unwrap();
    assert!(again.success());
    // kill ends a child; its status reports no exit code.
    let mut victim = Command::new("sleep").arg("100").spawn().unwrap();
    victim.kill().unwrap();
    let status = victim.wait().unwrap();
    assert!(!status.success());
    assert_eq!(status.code(), None);
    println!("process-host-spawn-ok");
}
"#;

#[test]
fn run_mode_process_host_spawn_wait_kill() {
    let dir = temp_dir("proc-host-spawn");
    let src = fixture(&dir, "process_host_spawn.rs", PROCESS_HOST_SPAWN_SRC);
    let out = run_driver_with_process_host(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "process-host-spawn-ok\n"
    );
}

const PROCESS_HOST_SELF_SRC: &str = r#"
use std::env;
use std::process::Command;
fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() > 1 {
        match args[1].as_str() {
            "greet" => {
                println!("child-stdout {}", env::var("WHO").unwrap_or_default());
            }
            "fail" => {
                eprintln!("child-stderr");
                std::process::exit(7);
            }
            _ => {}
        }
        return;
    }
    let me = env::current_exe().unwrap();
    let out = Command::new(&me)
        .arg("greet")
        .env("WHO", "world")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "child-stdout world\n"
    );
    let status = Command::new(&me).arg("fail").status().unwrap();
    assert_eq!(status.code(), Some(7));
    println!("process-host-self-ok");
}
"#;

#[test]
fn run_mode_process_host_self_reexec() {
    let dir = temp_dir("proc-host-self");
    let src = fixture(&dir, "process_host_self.rs", PROCESS_HOST_SELF_SRC);
    let out = run_driver_with_process_host(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "process-host-self-ok\n"
    );
    // The self-child's own stderr joins the guest's through
    // the `status` relay.
    assert!(stderr.contains("child-stderr"), "stderr={stderr}");
}

const PROCESS_HOST_SELF_SPAWN_SRC: &str = r#"
use std::env;
use std::io::Read;
use std::process::{Command, Stdio};
fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() > 1 && args[1] == "child" {
        eprintln!("spawned-child-stderr");
        println!("spawned-child-stdout");
        std::process::exit(3);
    }
    // spawn + wait_with_output: the child's stderr reaches
    // the guest as a stream, as it does for a host child.
    let out = Command::new(&args[0])
        .arg("child")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
        .wait_with_output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "spawned-child-stdout\n"
    );
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        "spawned-child-stderr\n"
    );
    // Reading the stderr handle before wait observes the
    // same stream.
    let mut child = Command::new(&args[0])
        .arg("child")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut text = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text, "spawned-child-stderr\n");
    assert_eq!(child.wait().unwrap().code(), Some(3));
    // The same through the guest's own executable path.
    let me = env::current_exe().unwrap();
    let out = Command::new(&me)
        .arg("child")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
        .wait_with_output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        "spawned-child-stderr\n"
    );
    println!("process-host-self-spawn-ok");
}
"#;

#[test]
fn run_mode_process_host_self_spawn_stderr() {
    let dir = temp_dir("proc-host-self-spawn");
    let src = fixture(
        &dir,
        "process_host_self_spawn.rs",
        PROCESS_HOST_SELF_SPAWN_SRC,
    );
    let out = run_driver_with_process_host(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "process-host-self-spawn-ok\n"
    );
}

const PROCESS_HOST_BROKEN_PIPE_SRC: &str = r#"
use std::env;
use std::io::Read;
use std::process::{Command, Stdio};
fn main() {
    let mut args = env::args();
    let _me = args.next().unwrap();
    if let Some(arg) = args.next() {
        if arg == "consume" {
            // Read exactly one line from stdin, print it, exit:
            // the producer's pipe then has no reader left.
            let mut line = Vec::new();
            let mut byte = [0u8; 1];
            loop {
                let n = std::io::stdin().read(&mut byte).unwrap();
                if n == 0 || byte[0] == b'\n' {
                    break;
                }
                line.push(byte[0]);
            }
            println!("{}", String::from_utf8(line).unwrap());
            return;
        }
        // Producer: print the line until the pipe breaks.
        for _ in 0..100_000 {
            println!("{arg}");
        }
        unreachable!("the broken pipe must panic first");
    }
    let me = env::current_exe().unwrap();
    let mut producer = Command::new(&me)
        .arg("this line shall appear exactly once on stdout")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    // The producer's stdout handle becomes the consumer's
    // stdin through `Stdio::from(ChildStdout)`.
    let mut consumer = Command::new(&me)
        .arg("consume")
        .stdin(producer.stdout.take().unwrap())
        .spawn()
        .unwrap();
    let consumer_status = consumer.wait().unwrap();
    assert!(consumer_status.success());
    let producer_status = producer.wait().unwrap();
    // The producer's `println!` panics on the broken pipe.
    assert_eq!(producer_status.code(), Some(101));
    println!("broken-pipe-stdio-ok");
}
"#;

#[test]
fn run_mode_process_host_stdio_from_child_stdout_broken_pipe() {
    let dir = temp_dir("proc-host-broken-pipe");
    let src = fixture(
        &dir,
        "process_host_broken_pipe.rs",
        PROCESS_HOST_BROKEN_PIPE_SRC,
    );
    let out = run_driver_with_process_host(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "this line shall appear exactly once on stdout\nbroken-pipe-stdio-ok\n"
    );
    // The producer's broken-pipe panic report joins the
    // guest's stderr through the wait relay, located inside
    // std's `print_to` as a native run reports it.
    assert!(
        stderr.contains("failed printing to stdout: Broken pipe (os error 32)"),
        "stderr={stderr}"
    );
    assert!(
        stderr.contains("library/std/src/io/stdio.rs:1209:9"),
        "stderr={stderr}"
    );
}

const PROCESS_HOST_STDIO_FROM_SRC: &str = r#"
use std::fs::File;
use std::io::{Read, Write};
use std::process::{Command, Stdio};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 && args[1] == "emit-out" {
        println!("hello-from-child");
        return;
    }
    if args.len() > 1 && args[1] == "cat" {
        let mut buf = String::new();
        std::io::stdin().read_to_string(&mut buf).unwrap();
        print!("{buf}");
        return;
    }
    if args.len() > 1 && args[1] == "emit-err" {
        eprintln!("guest-err-line");
        std::process::exit(3);
    }
    let dir = &args[1];
    let me = std::env::current_exe().unwrap();

    // A child's stdout is a guest `File`, through the
    // explicit `Stdio::from(File)` conversion.
    let out_path = format!("{dir}/out.txt");
    let file = File::create(&out_path).unwrap();
    let status = Command::new(&me)
        .arg("emit-out")
        .stdout(Stdio::from(file))
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(
        std::fs::read_to_string(&out_path).unwrap(),
        "hello-from-child\n"
    );

    // A child's stdin is a guest `File`, likewise.
    let in_path = format!("{dir}/in.txt");
    let mut f = File::create(&in_path).unwrap();
    f.write_all(b"line-from-file\n").unwrap();
    drop(f);
    let infile = File::open(&in_path).unwrap();
    let out = Command::new(&me)
        .arg("cat")
        .stdin(Stdio::from(infile))
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "line-from-file\n");

    // A child's stderr is a guest `File`, through `Into`.
    let err_path = format!("{dir}/err.txt");
    let errfile = File::create(&err_path).unwrap();
    let err_stdio: Stdio = errfile.into();
    let status = Command::new(&me)
        .arg("emit-err")
        .stderr(err_stdio)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(3));
    assert_eq!(
        std::fs::read_to_string(&err_path).unwrap(),
        "guest-err-line\n"
    );

    // A taken child pipe handle converts explicitly too.
    let mut producer = Command::new(&me)
        .arg("emit-out")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let taken = producer.stdout.take().unwrap();
    let out = Command::new(&me)
        .arg("cat")
        .stdin(Stdio::from(taken))
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "hello-from-child\n");
    assert!(producer.wait().unwrap().success());
    println!("stdio-from-ok");
}
"#;

const PROCESS_HOST_STDIO_CHAIN_SRC: &str = r#"
use std::fs::File;
use std::io::{Read, Write};
use std::process::{Command, Stdio};

// The `tests/ui/std/stdio-from.rs` chain, in miniature:
//     $ me <file | me | me >file
// Each child doubles what it reads, so one input line
// reaches the output file eight times. The middle child's
// stdin is the first child's taken `ChildStdout`, and its
// stdout is the last child's taken `ChildStdin`: the last
// child observes end-of-file on its stdin only once every
// writer end of that pipe is closed -- including the
// parent-side copy the builder's `Stdio` held, whose drop
// the model must settle at spawn or the chain deadlocks
// (the parent waits on the last child, which reads its
// stdin forever).
fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 && matches!(args[1].as_str(), "first" | "second" | "third") {
        // Child: double everything on stdin onto stdout.
        let mut input = vec![];
        std::io::stdin().read_to_end(&mut input).unwrap();
        std::io::stdout().write_all(&input).unwrap();
        std::io::stdout().write_all(&input).unwrap();
        return;
    }
    let dir = &args[1];
    let me = std::env::current_exe().unwrap();
    let input_path = format!("{dir}/chain-input");
    let output_path = format!("{dir}/chain-output");
    File::create(&input_path)
        .unwrap()
        .write_all(b"foo\n")
        .unwrap();

    let mut child1 = Command::new(&me)
        .arg("first")
        .stdin(File::open(&input_path).unwrap())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut child3 = Command::new(&me)
        .arg("third")
        .stdin(Stdio::piped())
        .stdout(File::create(&output_path).unwrap())
        .spawn()
        .unwrap();
    let mut child2 = Command::new(&me)
        .arg("second")
        .stdin(child1.stdout.take().unwrap())
        .stdout(child3.stdin.take().unwrap())
        .spawn()
        .unwrap();

    assert!(child1.wait().unwrap().success());
    assert!(child2.wait().unwrap().success());
    assert!(child3.wait().unwrap().success());

    let mut data = String::new();
    File::open(&output_path)
        .unwrap()
        .read_to_string(&mut data)
        .unwrap();
    assert_eq!(data.lines().count(), 8);
    for line in data.lines() {
        assert_eq!(line, "foo");
    }
    println!("stdio-chain-ok");
}
"#;

#[test]
fn run_mode_process_host_stdio_chain_child_stdin_as_stdout() {
    let dir = temp_dir("proc-host-stdio-chain");
    let src = fixture(
        &dir,
        "process_host_stdio_chain.rs",
        PROCESS_HOST_STDIO_CHAIN_SRC,
    );
    let dir_arg = dir.to_string_lossy().into_owned();
    let out = run_driver_with_process_host_timeout(
        &src,
        &["--guest-arg", &dir_arg],
        &dir,
        std::time::Duration::from_secs(120),
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "stdio-chain-ok\n");
}

#[test]
fn run_mode_process_host_stdio_from_file_and_child_handles() {
    let dir = temp_dir("proc-host-stdio-from");
    let src = fixture(
        &dir,
        "process_host_stdio_from.rs",
        PROCESS_HOST_STDIO_FROM_SRC,
    );
    let dir_arg = dir.to_string_lossy().into_owned();
    let out = Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(&src)
        .arg("--guest-process-host")
        .arg("--guest-arg")
        .arg(&dir_arg)
        .output()
        .expect("failed to run sparagmos-driver");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "stdio-from-ok\n");
}

// ---------------------------------------------------------------------------
// Spawn-time stdio wiring (issue #511, the rustc record
// `tests/ui/process/issue-30490.rs`): a stream the guest
// wires to a file -- here, the other end of a pipe the
// guest itself holds -- is wired through the host at
// spawn, so a guest reading the pipe before waiting on
// the child observes the child's bytes while it runs and
// end-of-file when it ends. The earlier shape collected
// the stream and relayed it when the child's end was
// observed, so the read below saw an empty, unfinished
// stream (and a relay that keeps a duplicated writer end
// open past the child's end makes it block forever: the
// timeout-guarded runner above is the deadlock guard).
// The libc descriptor calls live in an auxiliary crate,
// as in the `libc::read` test above.
// ---------------------------------------------------------------------------

const STDIO_SWAP_AUX_SRC: &str = r#"
#![feature(rustc_private)]
extern crate libc;

pub const STDOUT: i32 = libc::STDOUT_FILENO;
pub const STDERR: i32 = libc::STDERR_FILENO;

/// `libc::pipe`: the (reader, writer) descriptor pair.
pub fn pipe() -> (i32, i32) {
    let mut fds = [0; 2];
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    (fds[0], fds[1])
}

pub fn dup(fd: i32) -> i32 {
    unsafe { libc::dup(fd) }
}

pub fn dup2(old: i32, new: i32) -> i32 {
    unsafe { libc::dup2(old, new) }
}

pub fn close(fd: i32) -> i32 {
    unsafe { libc::close(fd) }
}
"#;

const STDIO_SWAP_SRC: &str = r#"
extern crate stdio_swap_probe as probe;

use std::fs::File;
use std::io::{Read, Write};
use std::process::{Command, Stdio};

#[cfg(unix)]
use std::os::unix::io::FromRawFd;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 && args[1] == "--child" {
        std::io::stdout().write_all(b"child stdout\n").unwrap();
        std::io::stderr().write_all(b"child stderr\n").unwrap();
        return;
    }
    let me = std::env::current_exe().unwrap();

    let stdout_backup = probe::dup(probe::STDOUT);
    let stderr_backup = probe::dup(probe::STDERR);
    assert!(stdout_backup > -1 && stderr_backup > -1);

    let (out_reader, out_writer) = probe::pipe();
    let (err_reader, err_writer) = probe::pipe();
    assert!(probe::dup2(out_writer, probe::STDOUT) > -1);
    assert!(probe::dup2(err_writer, probe::STDERR) > -1);
    // Close any duplicates of the writer ends, or the
    // reads below never see end-of-file.
    assert_eq!(probe::close(out_writer), 0);
    assert_eq!(probe::close(err_writer), 0);

    std::io::stdout().write_all(b"parent stdout\n").unwrap();
    std::io::stderr().write_all(b"parent stderr\n").unwrap();

    // The child's stdio is this process's own (swapped)
    // descriptors, crossed: its stdout is the stderr pipe,
    // its stderr the stdout pipe.
    let mut child = Command::new(&me)
        .arg("--child")
        .stdin(Stdio::inherit())
        .stdout(unsafe { Stdio::from_raw_fd(probe::STDERR) })
        .stderr(unsafe { Stdio::from_raw_fd(probe::STDOUT) })
        .spawn()
        .unwrap();

    // The `Stdio`s took over (and closed) descriptors 1
    // and 2, so restore them from the backups.
    assert!(probe::dup2(stdout_backup, probe::STDOUT) > -1);
    assert!(probe::dup2(stderr_backup, probe::STDERR) > -1);

    // Both pipes are read to their end BEFORE the child is
    // waited on: its bytes must arrive while it runs, and
    // end-of-file must follow its exit.
    let mut read = String::new();
    let mut f: File = unsafe { FromRawFd::from_raw_fd(out_reader) };
    f.read_to_string(&mut read).unwrap();
    assert_eq!(read, "parent stdout\nchild stderr\n");

    read.clear();
    let mut f: File = unsafe { FromRawFd::from_raw_fd(err_reader) };
    f.read_to_string(&mut read).unwrap();
    assert_eq!(read, "parent stderr\nchild stdout\n");

    assert!(child.wait().unwrap().success());
    println!("stdio-swap-ok");
}
"#;

#[test]
fn run_mode_process_host_spawn_stdio_swap_read_before_wait() {
    let dir = temp_dir("proc-host-stdio-swap");
    let aux = fixture(&dir, "stdio_swap_probe.rs", STDIO_SWAP_AUX_SRC);
    let src = fixture(&dir, "stdio_swap.rs", STDIO_SWAP_SRC);
    let spec = format!("stdio_swap_probe={}", aux.display());
    let out = run_driver_with_process_host_timeout(
        &src,
        &["--aux", &spec],
        &dir,
        std::time::Duration::from_secs(120),
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "stdio-swap-ok\n");
}

const STDIO_PIPE_READ_SRC: &str = r#"
extern crate stdio_swap_probe as probe;

use std::fs::File;
use std::io::Read;
use std::process::{Command, Stdio};

#[cfg(unix)]
use std::os::unix::io::FromRawFd;

fn main() {
    let dir = std::env::args().nth(1).unwrap();
    let in_path = format!("{dir}/pipe-in.txt");
    std::fs::write(&in_path, b"through-the-pipe\n").unwrap();

    let (reader, writer) = probe::pipe();
    let infile = File::open(&in_path).unwrap();
    let mut child = Command::new("/bin/cat")
        .stdin(Stdio::from(infile))
        .stdout(unsafe { Stdio::from_raw_fd(writer) })
        .spawn()
        .unwrap();
    // The `Stdio` took over the writer descriptor (the
    // model does not observe its drop), so close this
    // process's copy, or the read below never sees
    // end-of-file.
    assert_eq!(probe::close(writer), 0);

    // Read the pipe to its end BEFORE waiting on the
    // child: the bytes arrive while it runs, and
    // end-of-file follows its exit.
    let mut read = String::new();
    let mut f: File = unsafe { FromRawFd::from_raw_fd(reader) };
    f.read_to_string(&mut read).unwrap();
    assert_eq!(read, "through-the-pipe\n");
    assert!(child.wait().unwrap().success());
    println!("stdio-pipe-read-ok");
}
"#;

#[test]
fn run_mode_process_host_spawn_pipe_read_before_wait() {
    let dir = temp_dir("proc-host-stdio-pipe-read");
    let aux = fixture(&dir, "stdio_swap_probe.rs", STDIO_SWAP_AUX_SRC);
    let src = fixture(&dir, "stdio_pipe_read.rs", STDIO_PIPE_READ_SRC);
    let spec = format!("stdio_swap_probe={}", aux.display());
    let dir_arg = dir.to_string_lossy().into_owned();
    let out = run_driver_with_process_host_timeout(
        &src,
        &["--aux", &spec, "--guest-arg", &dir_arg],
        &dir,
        std::time::Duration::from_secs(120),
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "stdio-pipe-read-ok\n"
    );
}

const PROCESS_HOST_FAILURE_SRC: &str = r#"
use std::io::ErrorKind;
use std::process::Command;
fn main() {
    let e = Command::new("definitely-not-a-real-program-xyz")
        .spawn()
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::NotFound);
    let e = Command::new("definitely-not-a-real-program-xyz")
        .output()
        .unwrap_err();
    assert_eq!(e.kind(), ErrorKind::NotFound);
    println!("process-host-failure-ok");
}
"#;

#[test]
fn run_mode_process_host_spawn_failure() {
    let dir = temp_dir("proc-host-failure");
    let src = fixture(&dir, "process_host_failure.rs", PROCESS_HOST_FAILURE_SRC);
    let out = run_driver_with_process_host(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "process-host-failure-ok\n"
    );
}

const C_MAIN_SRC: &str = r#"
#![no_std]
#![no_main]

extern crate std as other;

#[no_mangle]
extern "C" fn main(argc: core::ffi::c_int, argv: *const *const u8) -> core::ffi::c_int {
    // The modelled entry arguments: the program path alone,
    // NUL-terminated, followed by a null terminator slot.
    if argc != 1 || argv.is_null() {
        return 3;
    }
    unsafe {
        let path = *argv;
        if path.is_null() || *path == 0 || !(*argv.add(1)).is_null() {
            return 4;
        }
    }
    0
}
"#;

#[test]
fn run_mode_c_convention_main_gets_argc_argv() {
    let dir = temp_dir("c-main");
    let src = fixture(&dir, "c_main.rs", C_MAIN_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
}

// ---- Lane IW: thread spawn under optimization (issue #158) ----
// With `-O`, `mem::zeroed` inside the spawned closure is
// inlined into a `write_bytes` plus a `MaybeUninit` ->
// array `Transmute` cast in the closure body itself; the
// spawn / join path must carry it.

const SPAWN_ZEROED_OPT_SRC: &str = r#"
use std::thread;
fn main() {
    let h = thread::spawn(|| {
        let a: [u8; 65536] = unsafe { std::mem::zeroed() };
        a[0] as i32 + a[65535] as i32
    });
    std::process::exit(h.join().unwrap());
}
"#;

#[test]
fn run_mode_thread_spawn_zeroed_array_under_optimization() {
    // The joined sum of two zeroed bytes is the exit code:
    // reaching it at all proves the closure's `write_bytes`
    // plus `Transmute` executed and the handle joined.
    let dir = temp_dir("spawn-zeroed-opt");
    let src = fixture(&dir, "spawn_zeroed.rs", SPAWN_ZEROED_OPT_SRC);
    let out = run_driver_extra(&src, &["--rustc-arg", "-O"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "");
}

const SPAWN_GATE_SRC: &str = r#"
use std::process::Command;
fn main() {
    let target = std::env::args().nth(1).unwrap();
    let err = Command::new(&target).status().unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    println!("gate ok");
}
"#;

#[test]
fn run_mode_spawn_of_non_executable_is_an_io_error() {
    // The spawn gate still applies to programs the run has
    // not claimed: a data file is not executable, and the
    // guest observes the permission error as a value.
    let dir = temp_dir("spawn-gate");
    let data = fixture(&dir, "data.txt", "not a program\n");
    let src = fixture(&dir, "gate.rs", SPAWN_GATE_SRC);
    let data_arg = data.to_string_lossy().into_owned();
    let out = run_driver_extra(&src, &["--guest-arg", &data_arg]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "gate guest must exit 0; stdout={stdout} stderr={stderr}"
    );
    assert_eq!(stdout, "gate ok\n");
}
const CHILD_STDIO_SRC: &str = r#"
use std::env;
use std::io::{BufRead, Write};
use std::process::{Command, Stdio};
fn main() {
    let me = env::args_os().next().unwrap();
    if env::args().nth(1).as_deref() == Some("child") {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            println!("{}", line.unwrap());
        }
        return;
    }
    let mut child = Command::new(&me)
        .arg("child")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"test1\ntest2\ntest3")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, b"test1\ntest2\ntest3\n");
    println!("handles ok");
}
"#;

#[test]
fn run_mode_child_stdio_handles_round_trip() {
    // The `Child` value's stdio slots carry the child's pipe
    // ends as file handles: the parent writes the child's
    // stdin through the handle, `wait_with_output` closes the
    // end it still holds (so the child's line iteration sees
    // EOF) and collects the child's stdout, and the child's
    // own `std::io::stdin` reads the pipe the parent wired.
    let dir = temp_dir("child-stdio");
    let src = fixture(&dir, "childstdio.rs", CHILD_STDIO_SRC);
    let out = run_driver_with_process_host(&src);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "child-stdio guest must exit 0; stdout={stdout} stderr={stderr}"
    );
    assert_eq!(stdout, "handles ok\n");
}

const CHILD_WAIT_STDIN_SRC: &str = r#"
use std::env;
use std::io::{BufRead, Write};
use std::process::{Command, Stdio};
fn main() {
    let me = env::args_os().next().unwrap();
    if env::args().nth(1).as_deref() == Some("child") {
        println!("foo");
        std::io::stdout().flush().unwrap();
        let mut line = String::new();
        let n = std::io::stdin().lock().read_line(&mut line).unwrap();
        assert_eq!(n, 0);
        return;
    }
    let mut child = Command::new(&me)
        .arg("child")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let status = child.wait().unwrap();
    assert!(status.success());
    println!("wait ok");
}
"#;

#[test]
fn run_mode_child_wait_closes_held_stdin() {
    // `Child::wait` drops the stdin handle the `Child` still
    // holds before waiting, so a child reading its stdin to
    // the end observes EOF instead of blocking on a parent
    // that never writes.
    let dir = temp_dir("child-wait-stdin");
    let src = fixture(&dir, "childwaitstdin.rs", CHILD_WAIT_STDIN_SRC);
    let out = run_driver_with_process_host(&src);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "child-wait guest must exit 0; stdout={stdout} stderr={stderr}"
    );
    assert_eq!(stdout, "wait ok\n");
}

const CHILD_TAKEN_STDOUT_SRC: &str = r#"
use std::env;
use std::io::Read;
use std::process::{Command, Stdio};
fn main() {
    let me = env::args_os().next().unwrap();
    if env::args().nth(1).as_deref() == Some("child") {
        println!("child text");
        return;
    }
    let mut child = Command::new(&me)
        .arg("child")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut taken = child.stdout.take().unwrap();
    let status = child.wait().unwrap();
    assert!(status.success());
    let mut text = String::new();
    taken.read_to_string(&mut text).unwrap();
    assert_eq!(text, "child text\n");
    println!("taken ok");
}
"#;

#[test]
fn run_mode_child_taken_stdout_belongs_to_the_guest() {
    // A stdio handle the guest takes out of the `Child` is
    // the guest's to read: `wait` neither collects nor
    // closes it, and reading it after the child ends yields
    // the child's bytes.
    let dir = temp_dir("child-taken-stdout");
    let src = fixture(&dir, "childtaken.rs", CHILD_TAKEN_STDOUT_SRC);
    let out = run_driver_with_process_host(&src);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "taken-stdout guest must exit 0; stdout={stdout} stderr={stderr}"
    );
    assert_eq!(stdout, "taken ok\n");
}

const CHILD_BROKEN_PIPE_SRC: &str = r#"
use std::env;
use std::io::prelude::*;
use std::io;
use std::process::{Command, Stdio};
fn test() {
    let _ = io::stdin().read_line(&mut String::new());
    io::stdout().write(&[1]).unwrap();
    assert!(io::stdout().flush().is_err());
}
fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() > 1 && args[1] == "test" {
        return test();
    }
    let mut p = Command::new(&args[0])
        .stdout(Stdio::piped())
        .stdin(Stdio::piped())
        .arg("test")
        .spawn()
        .unwrap();
    drop(p.stdout.take());
    assert!(p.wait().unwrap().success());
    println!("pipe ok");
}
"#;

#[test]
fn run_mode_child_observes_the_broken_pipe_at_flush() {
    // A re-run child's stdout is the pipe the parent wired:
    // when the parent drops the read end, the child's writes
    // are buffered by its line writer (the small write
    // succeeds) and the flush observes the broken pipe, as
    // natively — the write-through sink carries the stream's
    // errors into the guest.
    let dir = temp_dir("child-broken-pipe");
    let src = fixture(&dir, "childpipe.rs", CHILD_BROKEN_PIPE_SRC);
    let out = run_driver_with_process_host(&src);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "broken-pipe guest must exit 0; stdout={stdout} stderr={stderr}"
    );
    assert_eq!(stdout, "pipe ok\n");
}

const SPAWN_RESULT_DEBUG_SRC: &str = r#"
use std::env;
use std::process::Command;
fn main() {
    let me = env::args_os().next().unwrap();
    if env::args().nth(1).as_deref() == Some("child") {
        return;
    }
    let st = Command::new(&me).arg("child").status();
    println!("{:?}", st);
}
"#;

#[test]
fn run_mode_exit_status_debug_names_the_wait_status() {
    // std's `Debug` for `ExitStatus` is a manual impl naming
    // the raw wait status, and a guest printing a spawn
    // result observes exactly that text.
    let dir = temp_dir("exit-status-debug");
    let src = fixture(&dir, "exitstatus.rs", SPAWN_RESULT_DEBUG_SRC);
    let out = run_driver_with_process_host(&src);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "exit-status guest must exit 0; stdout={stdout} stderr={stderr}"
    );
    assert_eq!(stdout, "Ok(ExitStatus(unix_wait_status(0)))\n");
}

// ---------------------------------------------------------------------------
// `libc::read` and the errno cell (issue #513): a guest
// descriptor read runs on the host object behind the
// descriptor's table entry, a descriptor naming no entry
// fails with `EBADF` in the errno cell -- the shape the
// rustc record `tests/ui/process/fds-are-cloexec.rs`
// asserts in a re-executed child, whose descriptor tables
// start empty -- and `io::Error::last_os_error` reads the
// recorded errno back through the errno location. The
// libc calls live in an auxiliary crate (the driver's own
// sysroot pin serves its `extern crate libc;`, as in the
// ffi aux test); the main fixtures use only std.
// ---------------------------------------------------------------------------

const LIBC_READ_AUX_SRC: &str = r#"
#![feature(rustc_private)]
extern crate libc;

pub const EBADF: i32 = libc::EBADF;
pub const ENOTCONN: i32 = libc::ENOTCONN;

/// `libc::read(fd, buf, buf.len())` and the errno the
/// call leaves behind, as `(return, raw_os_error)`.
pub fn read_into(fd: i32, buf: &mut [u8]) -> (i64, Option<i32>) {
    let n = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut _, buf.len()) };
    (n as i64, std::io::Error::last_os_error().raw_os_error())
}
"#;

const LIBC_READ_SRC: &str = r#"
extern crate libc_read_probe;

use std::io::Write as _;
use std::os::unix::io::AsRawFd as _;

fn main() {
    // A descriptor naming no entry, and a negative one:
    // -1 with EBADF recorded.
    let mut b = [0u8; 2];
    let (n, e) = libc_read_probe::read_into(9999, &mut b);
    assert_eq!(n, -1);
    assert_eq!(e, Some(libc_read_probe::EBADF));
    let (n, e) = libc_read_probe::read_into(-3, &mut b);
    assert_eq!(n, -1);
    assert_eq!(e, Some(libc_read_probe::EBADF));

    // A real file: the bytes land in the buffer, and the
    // next read is at end of file.
    let dir = std::env::args().nth(1).unwrap();
    let path = format!("{dir}/data.bin");
    std::fs::write(&path, b"hello").unwrap();
    let f = std::fs::File::open(&path).unwrap();
    let mut buf = [0u8; 8];
    let (n, _) = libc_read_probe::read_into(f.as_raw_fd(), &mut buf);
    assert_eq!(n, 5);
    assert_eq!(&buf[..5], b"hello");
    let (n, _) = libc_read_probe::read_into(f.as_raw_fd(), &mut buf);
    assert_eq!(n, 0);

    // A connected stream carries the bytes; the listening
    // descriptor itself answers with the kernel's error.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let mut sender = std::net::TcpStream::connect(addr).unwrap();
    let (receiver, _) = listener.accept().unwrap();
    sender.write_all(b"abc").unwrap();
    let mut b2 = [0u8; 4];
    let (n, _) = libc_read_probe::read_into(receiver.as_raw_fd(), &mut b2);
    assert_eq!(n, 3);
    assert_eq!(&b2[..3], b"abc");
    let (n, e) = libc_read_probe::read_into(listener.as_raw_fd(), &mut b2);
    assert_eq!(n, -1);
    assert_eq!(e, Some(libc_read_probe::ENOTCONN));
    println!("libc-read-ok");
}
"#;

#[test]
fn run_mode_libc_read_descriptors_and_errno() {
    let dir = temp_dir("libc-read");
    let aux = fixture(&dir, "libc_read_probe.rs", LIBC_READ_AUX_SRC);
    let src = fixture(&dir, "libc_read.rs", LIBC_READ_SRC);
    let spec = format!("libc_read_probe={}", aux.display());
    let dir_arg = dir.to_string_lossy().into_owned();
    let out = run_driver_extra(
        &src,
        &["--aux", &spec, "--guest-arg", &dir_arg],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr} stdout={stdout}");
    assert_eq!(stdout, "libc-read-ok\n", "stderr={stderr}");
}


// ---------------------------------------------------------------------------
// `libc::write` (issue #513), the twin of the read
// above: the write runs on the host object behind the
// descriptor's table entry, descriptors 1 and 2 write
// the guest's captured stdout and stderr, and a
// descriptor naming no entry fails with `EBADF` in the
// errno cell. A descriptor probe matches a native
// 1.100.0 run byte for byte (the listening descriptor's
// write answers `EPIPE`, the kernel's own answer through
// a duplicate of the host descriptor).
// ---------------------------------------------------------------------------

const LIBC_WRITE_AUX_SRC: &str = r#"
#![feature(rustc_private)]
extern crate libc;

pub const EBADF: i32 = libc::EBADF;
pub const EPIPE: i32 = libc::EPIPE;

/// `libc::write(fd, buf, buf.len())` and the errno the
/// call leaves behind, as `(return, raw_os_error)`.
pub fn write_from(fd: i32, buf: &[u8]) -> (i64, Option<i32>) {
    let n = unsafe { libc::write(fd, buf.as_ptr() as *const _, buf.len()) };
    (n as i64, std::io::Error::last_os_error().raw_os_error())
}
"#;

const LIBC_WRITE_SRC: &str = r#"
extern crate libc_write_probe;

use std::io::Read as _;
use std::os::unix::io::AsRawFd as _;

fn main() {
    // A descriptor naming no entry, and a negative one:
    // -1 with EBADF recorded.
    let (n, e) = libc_write_probe::write_from(9999, b"xy");
    assert_eq!(n, -1);
    assert_eq!(e, Some(libc_write_probe::EBADF));
    let (n, e) = libc_write_probe::write_from(-3, b"xy");
    assert_eq!(n, -1);
    assert_eq!(e, Some(libc_write_probe::EBADF));

    // A real file: the bytes land in the file.
    let dir = std::env::args().nth(1).unwrap();
    let path = format!("{dir}/out.bin");
    let f = std::fs::File::create(&path).unwrap();
    let (n, _) = libc_write_probe::write_from(f.as_raw_fd(), b"hello");
    assert_eq!(n, 5);
    drop(f);
    assert_eq!(std::fs::read(&path).unwrap(), b"hello");

    // Descriptor 1 is the guest's stdout, descriptor 2
    // its stderr.
    let (n, _) = libc_write_probe::write_from(1, b"via-libc-write\n");
    assert_eq!(n, 15);
    let (n, _) = libc_write_probe::write_from(2, b"err-via-libc\n");
    assert_eq!(n, 13);

    // A connected stream carries the bytes to the peer.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let sender = std::net::TcpStream::connect(addr).unwrap();
    let (mut receiver, _) = listener.accept().unwrap();
    let (n, _) = libc_write_probe::write_from(sender.as_raw_fd(), b"abc");
    assert_eq!(n, 3);
    let mut rb = [0u8; 3];
    receiver.read_exact(&mut rb).unwrap();
    assert_eq!(&rb, b"abc");

    // The listening descriptor itself answers with the
    // kernel's error.
    let (n, e) = libc_write_probe::write_from(listener.as_raw_fd(), b"z");
    assert_eq!(n, -1);
    assert_eq!(e, Some(libc_write_probe::EPIPE));
    println!("libc-write-ok");
}
"#;

#[test]
fn run_mode_libc_write_descriptors_and_errno() {
    let dir = temp_dir("libc-write");
    let aux = fixture(&dir, "libc_write_probe.rs", LIBC_WRITE_AUX_SRC);
    let src = fixture(&dir, "libc_write.rs", LIBC_WRITE_SRC);
    let spec = format!("libc_write_probe={}", aux.display());
    let dir_arg = dir.to_string_lossy().into_owned();
    let out = run_driver_extra(
        &src,
        &["--aux", &spec, "--guest-arg", &dir_arg],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr} stdout={stdout}");
    assert_eq!(stdout, "via-libc-write\nlibc-write-ok\n", "stderr={stderr}");
    assert!(
        stderr.contains("err-via-libc\n"),
        "guest stderr must carry the descriptor-2 write; stderr={stderr}"
    );
}

const FDS_CLOEXEC_SRC: &str = r#"
extern crate libc_read_probe;

use std::os::unix::io::AsRawFd as _;
use std::process::{Command, Stdio};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 {
        // The child: every descriptor number the parent
        // passed names nothing here (each was cloexec in
        // the parent, and this process's tables start
        // empty), so every read fails with EBADF.
        let mut b = [0u8; 2];
        for a in &args[1..] {
            let fd: i32 = a.parse().unwrap();
            let (n, e) = libc_read_probe::read_into(fd, &mut b);
            assert_eq!(n, -1, "fd {fd}");
            assert_eq!(e, Some(libc_read_probe::EBADF), "fd {fd}");
        }
        return;
    }
    let file = std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut piped = Command::new(std::env::args().next().unwrap())
        .arg("100")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pipe1 = piped.stdin.take().unwrap();
    let pipe2 = piped.stdout.take().unwrap();
    let pipe3 = piped.stderr.take().unwrap();
    let status = Command::new(std::env::args().next().unwrap())
        .arg(file.as_raw_fd().to_string())
        .arg(listener.as_raw_fd().to_string())
        .arg(udp.as_raw_fd().to_string())
        .arg(pipe1.as_raw_fd().to_string())
        .arg(pipe2.as_raw_fd().to_string())
        .arg(pipe3.as_raw_fd().to_string())
        .status()
        .unwrap();
    assert!(status.success());
    assert!(piped.wait().unwrap().success());
    println!("cloexec-ok");
}
"#;

#[test]
fn run_mode_process_host_fds_are_cloexec() {
    let dir = temp_dir("fds-cloexec");
    let aux = fixture(&dir, "libc_read_probe.rs", LIBC_READ_AUX_SRC);
    let src = fixture(&dir, "fds_cloexec.rs", FDS_CLOEXEC_SRC);
    let spec = format!("libc_read_probe={}", aux.display());
    let out = run_driver_extra(
        &src,
        &["--aux", &spec, "--guest-process-host"],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr} stdout={stdout}");
    assert_eq!(stdout, "cloexec-ok\n", "stderr={stderr}");
}

const ENV_VARS_SRC: &str = r#"
use std::env;
fn main() {
    env::set_var("SPARAGMOS_ENV_VARS_MARKER", "marked-42");
    let all: Vec<(String, String)> = env::vars().collect();
    assert!(
        all.iter().any(|(k, v)| k == "SPARAGMOS_ENV_VARS_MARKER" && v == "marked-42"),
        "vars() missed the set_var entry"
    );
    // The enumeration agrees with single-key lookups, and the
    // two iterators agree on the count.
    for (k, v) in env::vars_os() {
        assert_eq!(env::var_os(&k).as_deref(), Some(v.as_os_str()));
    }
    assert_eq!(env::vars_os().count(), all.len());
    assert_eq!(env::vars().size_hint(), (all.len(), Some(all.len())));
    env::remove_var("SPARAGMOS_ENV_VARS_MARKER");
    assert!(env::vars().all(|(k, _)| k != "SPARAGMOS_ENV_VARS_MARKER"));
    println!("env-vars-ok");
}
"#;

#[test]
fn run_mode_env_vars_enumeration() {
    let dir = temp_dir("env-vars");
    let src = fixture(&dir, "env_vars.rs", ENV_VARS_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "env-vars-ok\n");
}

const STATUS_DISPLAY_SRC: &str = r#"
use std::process::Command;
fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 {
        std::process::exit(5);
    }
    let me = std::env::current_exe().unwrap();
    let out = Command::new(&me).arg("child").output().unwrap();
    println!("status: {}", out.status);
    println!("code: {:?}", out.status.code());
}
"#;

#[test]
fn run_mode_exit_status_display() {
    let dir = temp_dir("status-display");
    let src = fixture(&dir, "status_display.rs", STATUS_DISPLAY_SRC);
    let out = run_driver_with_process_host(&src);
    assert_eq!(
        out.status.code(),
        Some(0),
        "the parent run completes; stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "status: exit code: 5\ncode: Some(5)\n"
    );
}

const COMMAND_DEBUG_SRC: &str = r#"
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};

fn main() {
    let c = Command::new("foo");
    println!("{:?}", c);
    let mut c2 = Command::new("/path/to/rustc");
    c2.arg("foo.rs")
        .arg("--emit")
        .arg("metadata")
        .env("RUSTC_BOOTSTRAP", "1")
        .env_remove("HOME")
        .current_dir("/tmp/some dir");
    println!("{:?}", c2);
    println!("{:#?}", c2);
    let mut c3 = Command::new("prog");
    c3.env_clear().env("A", "1").env("B", "x y");
    println!("{:?}", c3);
    let mut c4 = Command::new("srv");
    c4.uid(1000).gid(100).stdin(Stdio::null()).stdout(Stdio::piped());
    println!("{:#?}", c4);
    let mut c5 = Command::new("e");
    c5.env("K", "v").env("K", "v2").env_remove("K").env("A", "1");
    println!("{:?}", c5);
}
"#;

#[test]
fn run_mode_process_command_debug_format() {
    // `Debug` for `std::process::Command` is handwritten in
    // std -- a shell-like rendering in the plain form, a
    // field struct under `{:#?}` -- while the value model
    // holds a command as a handle into the command table, so
    // the formatting engine composes std's text from the
    // recorded state (environment changes folded into key
    // order, as std's map storage iterates them). The
    // expectation is the pinned toolchain's own output for
    // the same commands.
    let dir = temp_dir("command-debug");
    let src = fixture(&dir, "cmd_debug.rs", COMMAND_DEBUG_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    let expected = concat!(
        "\"foo\"\n",
        "cd \"/tmp/some dir\" && env -u HOME RUSTC_BOOTSTRAP=\"1\" \"/path/to/rustc\" \"foo.rs\" \"--emit\" \"metadata\"\n",
        "Command {\n",
        "    program: \"/path/to/rustc\",\n",
        "    args: [\n",
        "        \"/path/to/rustc\",\n",
        "        \"foo.rs\",\n",
        "        \"--emit\",\n",
        "        \"metadata\",\n",
        "    ],\n",
        "    env: CommandEnv {\n",
        "        clear: false,\n",
        "        vars: {\n",
        "            \"HOME\": None,\n",
        "            \"RUSTC_BOOTSTRAP\": Some(\n",
        "                \"1\",\n",
        "            ),\n",
        "        },\n",
        "    },\n",
        "    cwd: Some(\n",
        "        \"/tmp/some dir\",\n",
        "    ),\n",
        "    create_pidfd: false,\n",
        "}\n",
        "env -i A=\"1\" B=\"x y\" \"prog\"\n",
        "Command {\n",
        "    program: \"srv\",\n",
        "    args: [\n",
        "        \"srv\",\n",
        "    ],\n",
        "    uid: Some(\n",
        "        1000,\n",
        "    ),\n",
        "    gid: Some(\n",
        "        100,\n",
        "    ),\n",
        "    stdin: Some(\n",
        "        Null,\n",
        "    ),\n",
        "    stdout: Some(\n",
        "        MakePipe,\n",
        "    ),\n",
        "    create_pidfd: false,\n",
        "}\n",
        "env -u K A=\"1\" \"e\"\n",
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "stderr={stderr}"
    );
}

const PROCESS_HOST_SIGNAL_SRC: &str = r#"
use std::os::unix::process::ExitStatusExt;
use std::process::Command;
fn main() {
    // A child ended by a signal reports no exit code, and
    // the signal number survives the round trip through the
    // host wait status, for both `output` and `spawn`+`wait`.
    let out = Command::new("sh")
        .arg("-c")
        .arg("kill -TERM $$")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), None);
    assert_eq!(out.status.signal(), Some(15));
    let mut child = Command::new("sh")
        .arg("-c")
        .arg("kill -KILL $$")
        .spawn()
        .unwrap();
    let status = child.wait().unwrap();
    assert_eq!(status.code(), None);
    assert_eq!(status.signal(), Some(9));
    println!("process-host-signal-ok");
}
"#;

#[cfg(unix)]
#[test]
fn run_mode_process_host_signal_status() {
    let dir = temp_dir("proc-host-signal");
    let src = fixture(&dir, "process_host_signal.rs", PROCESS_HOST_SIGNAL_SRC);
    let out = run_driver_with_process_host(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "process-host-signal-ok\n"
    );
}

const PROCESS_HOST_ENV_REMOVE_SRC: &str = r#"
use std::process::Command;
fn main() {
    // The driver run itself carries the variable, so the
    // guest and (by inheritance) its children see it; a
    // command that removes it must not pass it on, while a
    // command that leaves the environment alone inherits it
    // unchanged (the `inherit-env` / `process-remove-from-env`
    // shapes).
    assert_eq!(
        std::env::var("SPARAGMOS_PROBE_INHERITED").unwrap(),
        "present"
    );
    let out = Command::new("env").output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("SPARAGMOS_PROBE_INHERITED=present\n"), "{text}");
    let out = Command::new("env")
        .env_remove("SPARAGMOS_PROBE_INHERITED")
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(!text.contains("SPARAGMOS_PROBE_INHERITED"), "{text}");
    println!("process-host-env-remove-ok");
}
"#;

#[test]
fn run_mode_process_host_env_remove_inherited() {
    let dir = temp_dir("proc-host-env-remove");
    let src = fixture(
        &dir,
        "process_host_env_remove.rs",
        PROCESS_HOST_ENV_REMOVE_SRC,
    );
    let out = Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(&src)
        .arg("--guest-process-host")
        .env("SPARAGMOS_PROBE_INHERITED", "present")
        .output()
        .expect("failed to run sparagmos-driver");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "process-host-env-remove-ok\n"
    );
}

const PROCESS_HOST_GRANDCHILD_SRC: &str = r#"
use std::env;
use std::process::Command;
fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() > 1 {
        // Child mode: this run is itself a spawned child of
        // the guest; a real program it spawns is served by
        // its own process host, as the parent run serves it.
        let out = Command::new("echo")
            .arg("grandchild-bytes")
            .output()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            "grandchild-bytes\n"
        );
        println!("child-served-grandchild");
        return;
    }
    let me = env::current_exe().unwrap();
    let out = Command::new(&me).arg("child").output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "child-served-grandchild\n"
    );
    println!("process-host-grandchild-ok");
}
"#;

#[test]
fn run_mode_process_host_grandchild() {
    let dir = temp_dir("proc-host-grandchild");
    let src = fixture(
        &dir,
        "process_host_grandchild.rs",
        PROCESS_HOST_GRANDCHILD_SRC,
    );
    let out = run_driver_with_process_host(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "process-host-grandchild-ok\n"
    );
}

const PROCESS_HOST_STATUS_DRAIN_SRC: &str = r#"
use std::process::{Command, Stdio};
fn main() {
    // `status` collects no output, but a child whose piped
    // stdout nobody collects must still run to its end: the
    // host drains the pipe while the child writes far more
    // than a pipe buffer holds.
    let status = Command::new("sh")
        .arg("-c")
        .arg("head -c 1000000 /dev/zero")
        .stdout(Stdio::piped())
        .status()
        .unwrap();
    assert!(status.success());
    println!("process-host-status-drain-ok");
}
"#;

#[test]
fn run_mode_process_host_status_piped_large_output() {
    let dir = temp_dir("proc-host-status-drain");
    let src = fixture(
        &dir,
        "process_host_status_drain.rs",
        PROCESS_HOST_STATUS_DRAIN_SRC,
    );
    let out = run_driver_with_process_host_timeout(
        &src,
        &[],
        &dir,
        std::time::Duration::from_secs(120),
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "process-host-status-drain-ok\n"
    );
}

const ARG0_SRC: &str = r#"
use std::env;
use std::os::unix::process::CommandExt;
use std::process::Command;
fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() > 1 {
        // Child mode: report the argv[0] this run was given.
        println!("argv0={}", args[0]);
        return;
    }
    let me = env::current_exe().unwrap();
    let out = Command::new(&me)
        .arg("child")
        .arg0("a-custom-name")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "argv0=a-custom-name\n"
    );
    println!("arg0-ok");
}
"#;

#[test]
fn run_mode_process_host_arg0() {
    let dir = temp_dir("proc-host-arg0");
    let src = fixture(&dir, "process_host_arg0.rs", ARG0_SRC);
    let out = run_driver_with_process_host(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "arg0-ok\n");
}

const EXEC_SRC: &str = r#"
use std::env;
use std::os::unix::process::CommandExt;
use std::process::Command;
fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() > 1 {
        match args[1].as_str() {
            "child" => println!("child-ran"),
            "exec-self" => {
                let me = env::current_exe().unwrap();
                let err = Command::new(&me).arg("child").exec();
                panic!("exec returned: {err}");
            }
            "exec-echo" => {
                let err = Command::new("echo")
                    .arg("passed")
                    .env_clear()
                    .exec();
                panic!("exec returned: {err}");
            }
            "exec-missing" => {
                let err = Command::new("/path/to/nowhere").exec();
                assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
                println!("passed");
            }
            "exec-nul" => {
                let me = env::current_exe().unwrap();
                let err = Command::new(&me).arg("bad\0").exec();
                assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
                println!("passed");
            }
            "exec-bad-cwd" => {
                let me = env::current_exe().unwrap();
                let err = Command::new(&me)
                    .current_dir("/path/to/nowhere")
                    .exec();
                assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
                println!("passed");
            }
            _ => panic!("unknown mode"),
        }
        return;
    }
    let me = env::current_exe().unwrap();
    // The exec'd program replaces the child run: its output
    // is the child run's output, and the run ends with the
    // program's exit code.
    let out = Command::new(&me).arg("exec-self").output().unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "child-ran\n");
    // A real program exec'd from inside a self-spawn child
    // run: the child run serves it through its own process
    // host, as the parent run serves the child.
    let out = Command::new(&me).arg("exec-echo").output().unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8(out.stdout).unwrap(), "passed\n");
    // A failed exec returns the error and the guest runs on.
    for mode in ["exec-missing", "exec-nul", "exec-bad-cwd"] {
        let out = Command::new(&me).arg(mode).output().unwrap();
        assert!(out.status.success(), "{mode}");
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            "passed\n",
            "{mode}"
        );
    }
    println!("exec-ok");
}
"#;

#[test]
fn run_mode_process_host_exec() {
    let dir = temp_dir("proc-host-exec");
    let src = fixture(&dir, "process_host_exec.rs", EXEC_SRC);
    let out = run_driver_with_process_host(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "exec-ok\n");
}

const RAW_FD_STREAM_SRC: &str = r#"
use std::fs::File;
use std::io::{Read, Write};
use std::mem;
use std::os::unix::io::FromRawFd;

fn main() {
    // A `File` built over descriptor 1 or 2 denotes the
    // guest's standard stream: its writes land where the
    // guest's own stream writes land, and reading it is
    // the native EBADF error, not a run failure.
    unsafe {
        let mut out = File::from_raw_fd(1);
        out.write_all(b"via-fd-stdout\n").unwrap();
        out.flush().unwrap();
        mem::forget(out);
        let mut err = File::from_raw_fd(2);
        err.write_all(b"via-fd-stderr\n").unwrap();
        mem::forget(err);
        let mut out2 = File::from_raw_fd(1);
        let mut buf = [0u8; 4];
        assert!(out2.read(&mut buf).is_err());
        mem::forget(out2);
    }
    println!("raw-fd-stream-ok");
}
"#;

#[test]
fn run_mode_raw_fd_standard_streams() {
    let dir = temp_dir("raw-fd-stream");
    let src = fixture(&dir, "raw_fd_stream.rs", RAW_FD_STREAM_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "via-fd-stdout\nraw-fd-stream-ok\n"
    );
    assert!(
        stderr.contains("via-fd-stderr\n"),
        "stderr={stderr}"
    );
}

const RAW_FD_CHILD_WRITES_SRC: &str = r#"
use std::env;
use std::fs::File;
use std::io::Write;
use std::mem;
use std::os::unix::io::FromRawFd;
use std::process::Command;
use std::thread;

const THREADS: usize = 4;
const WRITES: usize = 50;
const WRITE_SIZE: usize = 4096;

fn main() {
    if env::args().len() == 1 {
        // The io-stdout-blocking-writes shape: a
        // self-spawned child whose threads write through
        // a `File` over descriptor 1, collected through
        // `output()`.
        let me = env::current_exe().unwrap();
        let out = Command::new(me).arg("run-the-test").output().unwrap();
        assert!(out.status.success());
        assert_eq!(out.stderr.len(), 0);
        assert_eq!(out.stdout.len(), THREADS * WRITES * WRITE_SIZE);
        // Sampled content check: a full byte-by-byte scan
        // of the captured output through the interpreter
        // costs far more than the writes themselves.
        let n = out.stdout.len();
        for i in (0..n).step_by(4093) {
            assert_eq!(out.stdout[i], b'a');
        }
        assert_eq!(out.stdout[n - 1], b'a');
        println!("raw-fd-child-writes-ok");
    } else {
        let threads = (0..THREADS)
            .map(|_| {
                thread::spawn(|| {
                    let buf = [b'a'; WRITE_SIZE];
                    for _ in 0..WRITES {
                        unsafe {
                            let mut file = File::from_raw_fd(1);
                            file.write_all(&buf).unwrap();
                            mem::forget(file);
                        }
                    }
                })
            })
            .collect::<Vec<_>>();
        for thread in threads {
            thread.join().unwrap();
        }
    }
}
"#;

#[test]
fn run_mode_process_host_raw_fd_child_writes() {
    let dir = temp_dir("proc-host-raw-fd-writes");
    let src = fixture(
        &dir,
        "process_host_raw_fd_writes.rs",
        RAW_FD_CHILD_WRITES_SRC,
    );
    let out = run_driver_with_process_host_timeout(
        &src,
        &[],
        &dir,
        std::time::Duration::from_secs(180),
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "raw-fd-child-writes-ok\n"
    );
}

// ---- Tool children (spawn of a tool-intercepted program) ----
// A `Command::spawn` of a program the tool interception
// claims by name is answered with a child handle over real
// pipes: the invocation is deferred to the child's end and
// runs over the bytes the guest fed the child's stdin.

const TOOL_SPAWN_SRC: &str = r#"
use std::io::Write;
use std::process::{Command, Stdio};

fn main() {
    // The harness passes the tool program's path as the first
    // guest argument; spawns of it are answered by the tool
    // interception as tool children (see the module comment).
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();

    // spawn + piped stdin + wait_with_output: the invocation
    // runs when the child ends, fed with the written source,
    // and its artifact lands as a file input's would.
    let mut child = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("--crate-type=rlib")
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"pub fn f() -> u32 { 7 }\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "stdin compile failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        std::path::Path::new("librust_out.rlib").exists(),
        "stdin artifact missing"
    );

    // A failing source through the same shape: exit code 1
    // and the diagnostics on the child's stderr.
    let mut child = Command::new(&rustc)
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"fn main() { let _x: i32 = \"s\"; }\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(!out.stderr.is_empty(), "diagnostics missing");

    // try_wait reports the child still running while its
    // stdin is open; kill ends it, unanswered, by a signal.
    let mut child = Command::new(&rustc)
        .arg("-")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    assert!(
        child.try_wait().unwrap().is_none(),
        "child ended before its stdin closed"
    );
    child.kill().unwrap();
    let status = child.wait().unwrap();
    assert!(!status.success());

    println!("tool spawn ok");
}
"#;

#[test]
fn run_mode_process_spawn_tool_child_serves_stdin_compile() {
    let dir = temp_dir("proc-spawn-tool-child");
    let src = fixture(&dir, "tool_spawn.rs", TOOL_SPAWN_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &["--tool-program", driver, "--guest-arg", driver],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "tool spawn ok\n", "stderr={stderr}");
}

const TOOL_SPAWN_DRAIN_SRC: &str = r#"
use std::io::Write;
use std::process::{Command, Stdio};

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();

    // The deferred tool child's stdin is collected by a
    // drain thread on the pipe's read end; the observation
    // that settles the invocation must join that thread
    // once the write end has closed, or its snapshot can
    // settle a truncated -- here empty -- input and the
    // compile fails with E0601 (`main` function not found
    // in crate `rust_out`): the failure shape of
    // tests/run-make/llvm-outputs under host load. Loop
    // the spawn/write/close/wait cycle so a lost race in
    // any round fails the run.
    for round in 0..48 {
        let mut child = Command::new(&rustc)
            .arg("--edition=2021")
            .arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"fn main() {}\n")
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "round {round}: stdin compile failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    println!("tool spawn stdin drain ok");
}
"#;

#[test]
fn run_mode_process_spawn_tool_child_stdin_drain_settles_complete_input() {
    let dir = temp_dir("proc-spawn-tool-child-drain");
    let src = fixture(&dir, "tool_spawn_drain.rs", TOOL_SPAWN_DRAIN_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &["--tool-program", driver, "--guest-arg", driver],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "tool spawn stdin drain ok\n", "stderr={stderr}");
}

const TOOL_SPAWN_READ_FIRST_SRC: &str = r#"
use std::io::Read;
use std::process::{Command, Stdio};

fn main() {
    let rustc = std::env::args().nth(1).unwrap();

    // A blocking read on a tool child's piped stream before
    // any wait: the deferred invocation has not run yet, so
    // the read itself must settle it and then read what it
    // delivered. Before the settle-on-read fix this blocked
    // forever on the host pipe: the only writer was the
    // unanswered invocation, and the wait that would answer
    // it stood behind the read (the deadlock shape of
    // tests/run-make/broken-pipe-no-ice).
    let mut child = Command::new(&rustc)
        .arg("--print=sysroot")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut err = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut err)
        .unwrap();
    assert!(err.is_empty(), "stderr: {err}");
    let mut out = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut out)
        .unwrap();
    assert!(!out.is_empty(), "sysroot print missing");
    let status = child.wait().unwrap();
    assert!(status.success(), "status: {status}");

    println!("tool spawn read first ok");
}
"#;

#[test]
fn run_mode_process_spawn_tool_child_read_before_wait_settles() {
    let dir = temp_dir("proc-spawn-tool-child-read-first");
    let src = fixture(&dir, "tool_spawn_read_first.rs", TOOL_SPAWN_READ_FIRST_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &["--tool-program", driver, "--guest-arg", driver],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "tool spawn read first ok\n", "stderr={stderr}");
}

const TOOL_SPAWN_BIG_STDERR_SRC: &str = r#"
use std::io::Read;
use std::process::{Command, Stdio};

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    let src0 = std::env::args().next().unwrap();
    let dir = std::path::Path::new(&src0).parent().unwrap().to_path_buf();
    std::env::set_current_dir(&dir).unwrap();

    // A warnings-only source whose diagnostics far exceed
    // a host pipe buffer: read to the end of the child's
    // stderr BEFORE waiting. The read settles the deferred
    // invocation and drains everything it delivered; the
    // wait behind it then reports the compile's success.
    let mut text = String::from("fn main() {\n");
    for i in 0..2500 {
        text.push_str(&format!("    let unused_{i} = {i};\n"));
    }
    text.push_str("}\n");
    std::fs::write("noisy.rs", text).unwrap();

    let mut child = Command::new(&rustc)
        .arg("--edition=2021")
        .arg("noisy.rs")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut err = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut err)
        .unwrap();
    assert!(
        err.len() > 65536,
        "diagnostics truncated at {} bytes",
        err.len()
    );
    let status = child.wait().unwrap();
    assert!(status.success(), "status: {status}");

    println!("tool spawn big stderr ok");
}
"#;

#[test]
fn run_mode_process_spawn_tool_child_large_stderr_read_before_wait() {
    let dir = temp_dir("proc-spawn-tool-child-big-stderr");
    let src = fixture(&dir, "tool_spawn_big_stderr.rs", TOOL_SPAWN_BIG_STDERR_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &["--tool-program", driver, "--guest-arg", driver],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "tool spawn big stderr ok\n", "stderr={stderr}");
}

const TOOL_SPAWN_BROKEN_PIPE_SRC: &str = r#"
use std::io::Read;
use std::process::{Command, Stdio};

#[cfg(unix)]
fn check(rustc: &str) {
    use std::os::unix::process::ExitStatusExt;

    // The delivery half of tests/run-make/broken-pipe-no-ice:
    // the child's output is aimed at a pipe with no reader,
    // so delivering it fails with EPIPE and the child's end
    // is death by SIGPIPE: not success, not a panic (101).
    // The record spells the reader-less pipe as
    // `Stdio::from(io::PipeWriter)`; a plain guest cannot
    // convert a PipeWriter yet (a separate standing decline),
    // so this pin uses the equivalent supported spelling --
    // take the child's piped stdout and drop the handle
    // before the invocation is settled, which closes the
    // host pipe's read end under the delivery all the same.
    // Stderr is read to the end before the wait, the order
    // the record uses.
    let mut child = Command::new(rustc)
        .arg("--print=sysroot")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take().unwrap());
    let mut err = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut err)
        .unwrap();
    assert!(err.is_empty(), "stderr: {err}");
    let status = child.wait().unwrap();
    assert!(!status.success(), "status: {status}");
    assert_ne!(status.code(), Some(101));
    assert_eq!(status.signal(), Some(13), "status: {status}");
}

fn main() {
    let rustc = std::env::args().nth(1).unwrap();
    #[cfg(unix)]
    check(&rustc);
    println!("tool spawn broken pipe ok");
}
"#;

#[test]
fn run_mode_process_spawn_tool_child_broken_pipe_sigpipe() {
    let dir = temp_dir("proc-spawn-tool-child-broken-pipe");
    let src = fixture(
        &dir,
        "tool_spawn_broken_pipe.rs",
        TOOL_SPAWN_BROKEN_PIPE_SRC,
    );
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(
        &src,
        &["--tool-program", driver, "--guest-arg", driver],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
    assert_eq!(stdout, "tool spawn broken pipe ok\n", "stderr={stderr}");
}

const TOOL_SPAWN_UNCLAIMED_SRC: &str = r#"
fn main() {
    let _ = std::process::Command::new("/bin/true")
        .stdin(std::process::Stdio::piped())
        .spawn();
    println!("must not reach here");
}
"#;

#[test]
fn run_mode_process_spawn_unclaimed_still_declines_with_tool_programs() {
    // The control: with tool programs configured, a spawn of
    // a resolvable program the interception does not claim
    // by name keeps the process model's standing decline.
    let dir = temp_dir("proc-spawn-unclaimed");
    let src = fixture(&dir, "spawn_unclaimed.rs", TOOL_SPAWN_UNCLAIMED_SRC);
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = run_driver_extra(&src, &["--tool-program", driver]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "stderr={stderr}");
    assert!(
        stderr.contains("does not start child processes"),
        "stderr={stderr}"
    );
}
