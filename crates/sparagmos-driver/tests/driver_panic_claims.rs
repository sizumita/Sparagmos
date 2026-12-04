//! The panic-report family's claims under the MIR
//! sysroot: `core::panicking::assert_failed` /
//! `assert_failed_inner` and the bound-failure entries
//! nested in `Vec::remove` / `Vec::insert_mut`.
//!
//! The models these claims served built the failure
//! message themselves; under the MIR sysroot the claims
//! retire and std's own bodies run: `assert_failed_inner`
//! composes the report through a real `panic!`, and the
//! `Vec` entries are one formatted `panic!` each. The
//! panic entry points themselves (`panic_fmt` and its
//! nounwind sibling) stay claimed -- they are the runtime
//! boundary the shim keeps.
//!
//! Two mechanism defects stood between the retirement and
//! native-identical reports, and the battery below pins
//! both:
//!
//! - A `fmt::Arguments` value the real bodies build reaches
//!   the display/debug formatters as an enum-shaped
//!   aggregate rather than the interpreter's captured form;
//!   the formatters now coerce that shape through the same
//!   argument coercion the string builders keep, so an
//!   assertion with a custom message formats instead of
//!   stopping the run with a hard error.
//! - The driver withheld the caller-location stamp from a
//!   call whose callee a non-consuming builtin claimed, on
//!   the ground that a builtin-served callee has no body to
//!   bind it to. A claim the MIR sysroot retires is the
//!   exception the trait-method case already kept: the
//!   interpreter runs the callee's own body, so the stamp
//!   is appended exactly as for a body call -- without it
//!   the `Vec` entries reported their own definition site
//!   inside `alloc` instead of the caller's line, through
//!   guest `#[track_caller]` wrappers as well.
//!
//! Every expectation below is the native compiler's own
//! output for the same guest (exit code, stdout, and the
//! panic report on stderr, file/line/column included),
//! required in the default configuration and under the
//! MIR sysroot alike. The MIR sysroot is a host artifact,
//! not a repo one: the tests locate it through
//! `SPARAGMOS_MIR_SYSROOT`, falling back to
//! `~/sysroot-mir-1.100.0-rel`, and skip when it is absent
//! (CI has none, and its behaviour must stay the default
//! one). The default-configuration tests need no sysroot
//! and always run.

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
        "sparagmos-driver-panicfam-{}-{tag}",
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

/// Run `src` in both configurations and require the exact
/// exit code and stream contents; `stderr` names the
/// guest file with the placeholder `{path}`.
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

/// A failing guest: exit code 101, empty stdout, and the
/// panic report `report` (with its location line) on
/// stderr.
fn assert_panic_both(tag: &str, src: &str, location: &str, report: &str) {
    let stderr = format!(
        "\nthread 'main' (1) panicked at {{path}}:{location}:\n{report}\
         \nnote: run with `RUST_BACKTRACE=1` environment variable \
         to display a backtrace\n"
    );
    assert_both(tag, src, 101, "", &stderr);
}

#[test]
fn assert_plain() {
    assert_panic_both(
        "assert-plain",
        r#"fn main() {
    let x = 1;
    assert!(x == 2);
    println!("unreachable");
}
"#,
        "3:5",
        "assertion failed: x == 2",
    );
}

#[test]
fn assert_with_message() {
    assert_panic_both(
        "assert-msg",
        r#"fn main() {
    let n = 41;
    assert!(n > 100, "custom {} and {}", n, "text");
    println!("unreachable");
}
"#,
        "3:5",
        "custom 41 and text",
    );
}

#[test]
fn assert_eq_plain() {
    assert_panic_both(
        "assert-eq",
        r#"fn main() {
    assert_eq!(1 + 1, 3);
    println!("unreachable");
}
"#,
        "2:5",
        "assertion `left == right` failed\n  left: 2\n right: 3",
    );
}

#[test]
fn assert_eq_with_message() {
    assert_panic_both(
        "assert-eq-msg",
        r#"fn main() {
    assert_eq!("a", "b", "ctx {}", 7);
    println!("unreachable");
}
"#,
        "2:5",
        "assertion `left == right` failed: ctx 7\n  left: \"a\"\n right: \"b\"",
    );
}

#[test]
fn assert_ne_plain() {
    assert_panic_both(
        "assert-ne",
        r#"fn main() {
    assert_ne!(3, 3);
    println!("unreachable");
}
"#,
        "2:5",
        "assertion `left != right` failed\n  left: 3\n right: 3",
    );
}

#[test]
fn assert_ne_with_message() {
    assert_panic_both(
        "assert-ne-msg",
        r#"fn main() {
    assert_ne!(2 + 2, 4, "ne ctx");
    println!("unreachable");
}
"#,
        "2:5",
        "assertion `left != right` failed: ne ctx\n  left: 4\n right: 4",
    );
}

#[test]
fn assert_eq_string_operands() {
    assert_panic_both(
        "assert-eq-string",
        r#"fn main() {
    let a = String::from("hello");
    let b = String::from("world");
    assert_eq!(a, b);
    println!("unreachable");
}
"#,
        "4:5",
        "assertion `left == right` failed\n  left: \"hello\"\n right: \"world\"",
    );
}

#[test]
fn assert_eq_vec_operands() {
    assert_panic_both(
        "assert-eq-vec",
        r#"fn main() {
    assert_eq!(vec![1, 2, 3], vec![1, 9, 3]);
    println!("unreachable");
}
"#,
        "2:5",
        "assertion `left == right` failed\n  left: [1, 2, 3]\n right: [1, 9, 3]",
    );
}

#[test]
fn assert_eq_pair_operands() {
    assert_panic_both(
        "assert-eq-pair",
        r#"fn main() {
    assert_eq!((1, "a"), (1, "b"));
    println!("unreachable");
}
"#,
        "2:5",
        "assertion `left == right` failed\n  left: (1, \"a\")\n right: (1, \"b\")",
    );
}

#[test]
fn assert_matches_failure() {
    assert_panic_both(
        "assert-matches",
        r#"use std::assert_matches;

fn main() {
    let v = Some(1);
    assert_matches!(v, Some(2));
    println!("unreachable");
}
"#,
        "5:5",
        "assertion `left matches right` failed\n  left: Some(1)\n right: Some(2)",
    );
}

#[test]
fn vec_remove_out_of_bounds() {
    assert_panic_both(
        "vec-remove",
        r#"fn main() {
    let mut v = vec![10, 20, 30];
    let x = v.remove(5);
    println!("unreachable {x}");
}
"#,
        "3:15",
        "removal index (is 5) should be < len (is 3)",
    );
}

#[test]
fn vec_remove_at_len() {
    assert_panic_both(
        "vec-remove-edge",
        r#"fn main() {
    let mut v = vec![10, 20, 30];
    let x = v.remove(3);
    println!("unreachable {x}");
}
"#,
        "3:15",
        "removal index (is 3) should be < len (is 3)",
    );
}

#[test]
fn vec_insert_out_of_bounds() {
    assert_panic_both(
        "vec-insert",
        r#"fn main() {
    let mut v = vec![10, 20, 30];
    v.insert(5, 99);
    println!("unreachable");
}
"#,
        "3:7",
        "insertion index (is 5) should be <= len (is 3)",
    );
}

#[test]
fn vec_index_out_of_bounds() {
    assert_panic_both(
        "vec-index",
        r#"fn main() {
    let v = vec![10, 20, 30];
    println!("unreachable {}", v[10]);
}
"#,
        "3:33",
        "index out of bounds: the len is 3 but the index is 10",
    );
}

#[test]
fn catch_unwind_assert_payload() {
    assert_both(
        "catch-assert",
        r#"fn main() {
    let r = std::panic::catch_unwind(|| {
        assert_eq!(10, 20);
    });
    match r {
        Ok(()) => println!("no panic"),
        Err(e) => {
            if let Some(s) = e.downcast_ref::<String>() {
                println!("caught String: {s}");
            } else if let Some(s) = e.downcast_ref::<&str>() {
                println!("caught &str: {s}");
            } else {
                println!("caught other");
            }
        }
    }
    println!("continued");
}
"#,
        0,
        "caught String: assertion `left == right` failed\n  left: 10\n right: 20\ncontinued\n",
        "\nthread 'main' (1) panicked at {path}:3:9:\nassertion `left == right` failed\n  left: 10\n right: 20\nnote: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n",
    );
}

#[test]
fn catch_unwind_remove_payload() {
    assert_both(
        "catch-remove",
        r#"fn main() {
    let r = std::panic::catch_unwind(|| {
        let mut v = vec![1, 2];
        v.remove(9);
    });
    match r {
        Ok(()) => println!("no panic"),
        Err(e) => {
            if let Some(s) = e.downcast_ref::<String>() {
                println!("caught String: {s}");
            } else if let Some(s) = e.downcast_ref::<&str>() {
                println!("caught &str: {s}");
            } else {
                println!("caught other");
            }
        }
    }
    println!("continued");
}
"#,
        0,
        "caught String: removal index (is 9) should be < len (is 2)\ncontinued\n",
        "\nthread 'main' (1) panicked at {path}:4:11:\nremoval index (is 9) should be < len (is 2)\nnote: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n",
    );
}

#[test]
fn track_caller_forwards_one_level() {
    assert_panic_both(
        "tc-one",
        r#"#[track_caller]
fn fail() -> ! {
    panic!("inner boom")
}

fn main() {
    fail();
}
"#,
        "7:5",
        "inner boom",
    );
}

#[test]
fn track_caller_forwards_two_levels() {
    assert_panic_both(
        "tc-two",
        r#"#[track_caller]
fn inner() -> ! {
    panic!("deep boom")
}

#[track_caller]
fn outer() {
    inner();
}

fn main() {
    outer();
}
"#,
        "12:5",
        "deep boom",
    );
}

#[test]
fn track_caller_wrapper_remove() {
    assert_panic_both(
        "tc-remove-wrap",
        r#"#[track_caller]
fn my_remove(v: &mut Vec<i32>, i: usize) -> i32 {
    v.remove(i)
}

fn main() {
    let mut v = vec![1, 2];
    my_remove(&mut v, 9);
}
"#,
        "8:5",
        "removal index (is 9) should be < len (is 2)",
    );
}

#[test]
fn passing_family_members() {
    assert_both(
        "ok-control",
        r#"fn main() {
    assert_eq!(2, 2);
    assert_ne!(2, 3);
    assert!(true, "fine");
    let mut v = vec![10, 20, 30];
    let x = v.remove(1);
    v.insert(1, 99);
    println!("ok {x} {:?}", v);
}
"#,
        0,
        "ok 20 [10, 99, 30]\n",
        "",
    );
}
