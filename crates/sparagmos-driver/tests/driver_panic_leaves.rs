//! The panic-report leaves under the MIR sysroot
//! (phase 2, Issue #1163): the failure-report entry
//! points whose callers are themselves body-served, so
//! retiring their claims lets std's own bodies produce
//! the reports.
//!
//! Retired by this family, each through the caller route
//! named:
//!
//! - `core::result::unwrap_failed`, reached from the
//!   collected body of `Result::expect`: the report is
//!   the real `panic!("{msg}: {error:?}")` over the
//!   error's `&dyn Debug`, formatted by the real `fmt`
//!   machinery. (`Result::unwrap` itself is served by
//!   the `ResultUnwrap` method model in every
//!   configuration -- that claim is a different family
//!   and its structural rendering of the error is its
//!   own remainder.)
//! - `core::num::from_ascii_bytes_radix_panic`, reached
//!   from `from_str_radix`'s collected implementation:
//!   the report gains the leaf body's own location
//!   inside `core` (the model reported none).
//! - `core::num::imp::int_log10::panic_for_nonpositive_argument`,
//!   reached from the collected `ilog` bodies.
//! - `core::slice::sort::shared::smallsort::panic_on_ord_violation`,
//!   reached from the collected sort machinery: the
//!   report gains the leaf body's own location inside
//!   `core`.
//! - `alloc::sync::panic_arc_overflow`, reached from
//!   the collected `Weak::upgrade` body when the strong
//!   count passes the maximum: the report gains the
//!   leaf body's own location inside `alloc`.
//! - `core::slice::copy_from_slice_impl::len_mismatch_fail`,
//!   reached from the collected `copy_from_slice` body.
//!
//! Four sibling leaves stay claimed in every
//! configuration, because a neighbouring family's model
//! shadows them -- the model raises the report itself
//! and no converted body calls the leaf, so retiring
//! the claim would change nothing observable. They
//! retire when the shadowing family does. The fifth,
//! `core::option::unwrap_failed`, has since retired
//! with the `Option::unwrap` method claim itself (the
//! comparison / leaf family): the collected `unwrap`
//! body now calls the leaf, whose own body produces
//! the report the battery below pins (the pin is the
//! native report either way, so it stands as the
//! control for both arrangements).
//! - `core::cell::panic_already_borrowed`, shadowed by
//!   the `RefCell` borrow model, which raises the
//!   message directly (without the caller's location;
//!   that gap is the borrow model's own remainder).
//! - `core::slice::index::slice_index_fail`,
//!   `core::str::slice_error_fail` and
//!   `core::slice::index::RangeError::report`, shadowed
//!   by the `Index` models, which compute the reports
//!   through the shared message helpers. Measured
//!   against the native reports, the models differ in
//!   three places the leaves' bodies would get right:
//!   a range whose start is out of bounds is reported
//!   as an end failure, a non-char-boundary string
//!   range is worded `(bytes 1..3) of string` where
//!   core writes `(bytes 1..3 of string)`, and the
//!   reports carry the guest location core's
//!   `#[track_caller]` chain also produces -- the
//!   branch and wording differences are the `Index`
//!   family's remainders, recorded here so the
//!   shadowing verdict is checkable.
//!
//! Two measured limits ride on other machinery, not on
//! these leaves:
//!
//! - `Result::expect` with a guest-defined error type
//!   stops under the MIR sysroot in the panic entry's
//!   own formatting: the `panic_fmt` model renders a
//!   guest ADT's `{:?}` argument through a `Formatter`
//!   whose `Write` sink has no body in the program. A
//!   bare `panic!("val: {:?}", guest_adt)` stops the
//!   same way with no leaf involved, and the default
//!   configuration (whose leaf model renders the error
//!   structurally) is exact -- the battery pins the
//!   default half of that shape.
//! - The `Arc` counter guard is reachable only through
//!   a forged refcount (a raw-pointer write into the
//!   allocation's counter prefix). Under the MIR
//!   sysroot the write lands and the leaf's report is
//!   native-identical, but the forged allocation's
//!   stored form no longer reads back as an `ArcInner`
//!   aggregate, so the exit cleanup stops the run with
//!   exit code 2 after the report -- the same stop the
//!   unretired model produced after its own report. In
//!   the default configuration the forged write itself
//!   is rejected at conversion. The battery pins both
//!   halves as they stand.
//!
//! Every expectation below is the native compiler's own
//! output for the same guest (exit code, stdout, and
//! the panic report on stderr, file/line/column
//! included), required in the default configuration
//! and under the MIR sysroot alike, except where a
//! limit above says otherwise. For the leaves whose
//! report location is a site inside `core` / `alloc`,
//! the expectation pins the location from `library/`
//! onward: the path prefix is the sysroot build's own
//! source remapping and differs between hosts, while
//! the file, line and column are properties of the
//! library source. The MIR sysroot is a host artifact,
//! not a repo one: the tests locate it through
//! `SPARAGMOS_MIR_SYSROOT`, falling back to
//! `~/sysroot-mir-1.100.0-rel`, and skip when it is
//! absent (CI has none, and its behaviour must stay
//! the default one). The default-configuration tests
//! need no sysroot and always run.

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
        "sparagmos-driver-panicleaves-{}-{tag}",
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

/// Run `src` in the default configuration and, when a
/// MIR sysroot is present, under it too.
fn run_both(tag: &str, src: &str) -> (Output, Option<Output>) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let default = run_driver(&guest, &[], &[]);
    let mir = mir_sysroot().map(|sysroot| {
        run_driver(
            &guest,
            &["--mir-sysroot", sysroot.to_str().unwrap()],
            &[],
        )
    });
    (default, mir)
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

/// Run `src` in both configurations and require the
/// exact exit code and stream contents; `stderr` names
/// the guest file with the placeholder `{path}`.
fn assert_both(
    tag: &str,
    src: &str,
    code: i32,
    stdout: &str,
    stderr: &str,
) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let stderr = stderr.replace("{path}", &guest.display().to_string());
    let out = run_driver(&guest, &[], &[]);
    assert_run(&format!("{tag}/default"), &out, code, stdout, &stderr);
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
        &[],
    );
    assert_run(&format!("{tag}/mir"), &out, code, stdout, &stderr);
}

/// A failing guest: exit code 101, empty stdout, and
/// the panic report `report` (with its location line)
/// on stderr.
fn assert_panic_both(tag: &str, src: &str, location: &str, report: &str) {
    let stderr = format!(
        "\nthread 'main' (1) panicked at {{path}}:{location}:\n{report}\
         \nnote: run with `RUST_BACKTRACE=1` environment variable \
         to display a backtrace\n"
    );
    assert_both(tag, src, 101, "", &stderr);
}

#[test]
fn expect_string_error() {
    assert_panic_both(
        "expect-string",
        r#"fn main() {
    let r: Result<i32, String> = Err("oops".to_string());
    let _y = r.expect("ctx str");
    println!("unreachable");
}
"#,
        "3:16",
        "ctx str: \"oops\"",
    );
}

#[test]
fn expect_int_error() {
    assert_panic_both(
        "expect-int",
        r#"fn main() {
    let r: Result<i32, i32> = Err(42);
    let _y = r.expect("ctx int");
    println!("unreachable");
}
"#,
        "3:16",
        "ctx int: 42",
    );
}

#[test]
fn expect_parse_int_error() {
    assert_panic_both(
        "expect-pie",
        r#"fn main() {
    let r: Result<i32, std::num::ParseIntError> = "zz".parse::<i32>();
    let _y = r.expect("ctx pie");
    println!("unreachable");
}
"#,
        "3:16",
        "ctx pie: ParseIntError { kind: InvalidDigit }",
    );
}

/// The guest-ADT error shape: exact in the default
/// configuration. Under the MIR sysroot it stops in
/// the panic entry's own formatting (see the module
/// docs); that half is not pinned until the panic
/// entry's `Formatter` sink is body-served.
#[test]
fn expect_adt_error_default() {
    let src = r#"#[derive(Debug)]
struct MyErr(u32);
fn main() {
    let r: Result<i32, MyErr> = Err(MyErr(9));
    let _y = r.expect("context here");
    println!("unreachable");
}
"#;
    let dir = temp_dir("expect-adt");
    let guest = fixture(&dir, "guest.rs", src);
    let stderr = format!(
        "\nthread 'main' (1) panicked at {}:5:16:\ncontext here: MyErr(9)\
         \nnote: run with `RUST_BACKTRACE=1` environment variable \
         to display a backtrace\n",
        guest.display()
    );
    let out = run_driver(&guest, &[], &[]);
    assert_run("expect-adt/default", &out, 101, "", &stderr);
}

#[test]
fn radix_out_of_range() {
    let src = r#"fn main() {
    let _y = u32::from_str_radix("10", 37);
    println!("unreachable");
}
"#;
    let (default, mir) = run_both("radix", src);
    // The default configuration's model reports no
    // location; the message is core's.
    assert_run(
        "radix/default",
        &default,
        101,
        "",
        "\nthread 'main' (1) panicked:\n\
         from_ascii_bytes_radix: radix must lie in the range `[2, 36]` - found 37\
         \nnote: run with `RUST_BACKTRACE=1` environment variable \
         to display a backtrace\n",
    );
    let Some(mir) = mir else { return };
    // The retired leaf's body reports its own location
    // inside core; pin it from `library/` onward (the
    // prefix is the sysroot build's source remapping).
    let stderr = String::from_utf8_lossy(&mir.stderr).into_owned();
    assert_eq!(mir.status.code(), Some(101), "radix/mir stderr: {stderr}");
    assert!(
        stderr.contains("library/core/src/num/mod.rs:1885:1:\n"),
        "radix/mir reported the wrong location: {stderr}"
    );
    assert!(
        stderr.contains(
            "from_ascii_bytes_radix: radix must lie in the range `[2, 36]` - found 37\n"
        ),
        "radix/mir reported the wrong message: {stderr}"
    );
}

#[test]
fn ilog_nonpositive() {
    assert_panic_both(
        "ilog",
        r#"fn main() {
    let _y = 0i32.ilog10();
    println!("unreachable");
}
"#,
        "2:19",
        "argument of integer logarithm must be positive",
    );
}

#[test]
fn ord_violation() {
    // A comparator whose answers alternate by call
    // parity cannot implement a total order; the sort
    // machinery's bidirectional merge detects the
    // inconsistency and calls the leaf.
    let src = r#"use std::sync::atomic::{AtomicUsize, Ordering as AOrd};
static N: AtomicUsize = AtomicUsize::new(0);
fn main() {
    let mut v: Vec<i32> = (0..64).collect();
    v.sort_by(|a, b| {
        let n = N.fetch_add(1, AOrd::SeqCst);
        if n % 2 == 0 { a.cmp(b) } else { b.cmp(a) }
    });
    println!("sorted {}", v.len());
}
"#;
    let (default, mir) = run_both("ord", src);
    assert_run(
        "ord/default",
        &default,
        101,
        "",
        "\nthread 'main' (1) panicked:\n\
         user-provided comparison function does not correctly implement a total order\
         \nnote: run with `RUST_BACKTRACE=1` environment variable \
         to display a backtrace\n",
    );
    let Some(mir) = mir else { return };
    let stderr = String::from_utf8_lossy(&mir.stderr).into_owned();
    assert_eq!(mir.status.code(), Some(101), "ord/mir stderr: {stderr}");
    assert!(
        stderr.contains(
            "library/core/src/slice/sort/shared/smallsort.rs:854:5:\n"
        ),
        "ord/mir reported the wrong location: {stderr}"
    );
    assert!(
        stderr.contains(
            "user-provided comparison function does not correctly implement a total order\n"
        ),
        "ord/mir reported the wrong message: {stderr}"
    );
}

#[test]
fn arc_counter_overflow() {
    // Forge the strong count past the maximum through
    // the allocation's counter prefix, then let the
    // collected `Weak::upgrade` body run into the
    // guard. See the module docs for why the run's
    // tail differs between configurations.
    let src = r#"use std::sync::Arc;
fn main() {
    let a = Arc::new(1u32);
    let w = Arc::downgrade(&a);
    let ptr = Arc::into_raw(a);
    unsafe {
        let strong = (ptr as *mut u8).sub(16) as *mut usize;
        *strong = (isize::MAX as usize) + 1;
        let r = w.upgrade();
        println!("upgrade returned some: {}", r.is_some());
        std::mem::forget(r);
    }
    std::mem::forget(w);
    println!("done");
}
"#;
    let (default, mir) = run_both("arc-overflow", src);
    let stderr = String::from_utf8_lossy(&default.stderr).into_owned();
    assert_eq!(
        default.status.code(),
        Some(2),
        "arc/default stderr: {stderr}"
    );
    assert!(
        stderr.contains("displaced -16 bytes from a value boundary"),
        "arc/default stopped elsewhere: {stderr}"
    );
    let Some(mir) = mir else { return };
    let stderr = String::from_utf8_lossy(&mir.stderr).into_owned();
    assert_eq!(mir.status.code(), Some(2), "arc/mir stderr: {stderr}");
    assert!(
        stderr.contains("library/alloc/src/sync.rs:3447:17:\nArc counter overflow\n"),
        "arc/mir reported the wrong report: {stderr}"
    );
    assert!(
        stderr.contains("type mismatch in reference-counted allocation"),
        "arc/mir stopped elsewhere: {stderr}"
    );
}

#[test]
fn len_mismatch() {
    assert_panic_both(
        "len-mismatch",
        r#"fn main() {
    let mut dst = [0u8; 5];
    let src = [1u8, 2, 3];
    dst.copy_from_slice(&src);
    println!("unreachable");
}
"#,
        "4:9",
        "copy_from_slice: source slice length (3) does not match destination slice length (5)",
    );
}

/// The `Option` leaf's control: the report is
/// native-identical in both configurations -- served
/// by the `Option::unwrap` method model in the default
/// configuration, and by the leaf's own body (reached
/// from the collected `unwrap` body) under the MIR
/// sysroot, now that both claims have retired.
#[test]
fn option_unwrap_none_control() {
    assert_panic_both(
        "opt-unwrap",
        r#"fn main() {
    let x: Option<i32> = None;
    let _y = x.unwrap();
    println!("unreachable");
}
"#,
        "3:16",
        "called `Option::unwrap()` on a `None` value",
    );
}

/// The success paths through the retired leaves'
/// callers are unchanged in both configurations.
#[test]
fn success_paths() {
    assert_both(
        "success",
        r#"fn main() {
    let r: Result<i32, String> = Ok(5);
    println!("{}", r.expect("ctx"));
    println!("{:?}", u32::from_str_radix("ff", 16));
    let mut dst = [0u8; 3];
    dst.copy_from_slice(&[7, 8, 9]);
    println!("{:?}", dst);
    println!("{}", 1000i32.ilog10());
}
"#,
        0,
        "5\nOk(255)\n[7, 8, 9]\n3\n",
        "",
    );
}
