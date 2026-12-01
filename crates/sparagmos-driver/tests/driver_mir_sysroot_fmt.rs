//! Formatted output produced by std's own fmt MIR, end to
//! end: with a MIR sysroot configured (`--mir-sysroot`), the
//! print/fmt family's builtin claims are retired, so
//! `std::io::_print`, `core::fmt::write`, the `Formatter`
//! machinery and the `fmt::Write` impls are converted from
//! the sysroot's MIR and executed by the interpreter. These
//! tests assert the exact stdout of guests whose formatting
//! arguments are runtime values (`std::hint::black_box`
//! keeps rustc from folding the format into a constant
//! string, which would not exercise the machinery).
//!
//! The MIR sysroot is a host artifact, not a repo one: the
//! tests locate it through `SPARAGMOS_MIR_SYSROOT`, falling
//! back to `~/sysroot-mir-1.100.0-rel`, and skip when it is
//! absent (CI has none, and its behaviour must stay the
//! default one). The default-configuration test at the end
//! needs no sysroot and always runs: the same guest prints
//! the same text with no MIR sysroot configured.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Fixture directories this test process created under the
/// system temp directory, removed when the process exits.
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
        "sparagmos-driver-mir-sysroot-fmt-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

/// The MIR sysroot to test against, when this host has one.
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

fn run_driver(src: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .args(extra)
        .output()
        .expect("failed to run sparagmos-driver")
}

fn convert_driver(src: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg(src)
        .args(extra)
        .output()
        .expect("failed to run sparagmos-driver")
}

/// Run `src` under the MIR sysroot and require success with
/// exactly `expected` on stdout. Skips (returns) when the
/// host has no MIR sysroot.
fn assert_mir_output(tag: &str, src: &str, expected: &str) {
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "guest {tag} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "guest {tag} printed the wrong text"
    );
}

#[test]
fn mir_fmt_integers_padding_and_radix() {
    assert_mir_output(
        "ints",
        r#"fn main() {
    let x = std::hint::black_box(42);
    println!("[{:>8}]", x);
    println!("[{:<8}]", x);
    println!("[{:05}]", x);
    println!("[{:+}]", std::hint::black_box(7));
    println!("[{:x} {:b} {:#x} {:o}]", std::hint::black_box(255), 5, 255, 64);
}
"#,
        "[      42]\n[42      ]\n[00042]\n[+7]\n[ff 101 0xff 100]\n",
    );
}

#[test]
fn mir_fmt_strings_alignment_and_precision() {
    assert_mir_output(
        "strs",
        r#"fn main() {
    let s = std::hint::black_box("ab");
    println!("[{:<8}|{:^9}|{:.3}]", s, "xy", "abcdef");
    println!("[{:>8}]", std::hint::black_box("hello"));
}
"#,
        "[ab      |   xy    |abc]\n[   hello]\n",
    );
}

#[test]
fn mir_fmt_custom_display() {
    assert_mir_output(
        "display",
        r#"use std::fmt;
struct Point { x: i32, y: i32 }
impl fmt::Display for Point {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "({}, {})", self.x, self.y)
    }
}
fn main() {
    let p = Point { x: std::hint::black_box(3), y: -4 };
    println!("point={p} again {0}", p);
}
"#,
        "point=(3, -4) again (3, -4)\n",
    );
}

#[test]
fn mir_fmt_debug_derived_and_pretty() {
    assert_mir_output(
        "debug",
        r#"#[derive(Debug)]
struct Pair { a: i32, b: String }
fn main() {
    let pr = Pair { a: std::hint::black_box(1), b: "two".to_string() };
    println!("debug={pr:?}");
    println!("pretty={pr:#?}");
    println!("vec={:?}", vec![1, 2, std::hint::black_box(3)]);
}
"#,
        "debug=Pair { a: 1, b: \"two\" }\npretty=Pair {\n    a: 1,\n    b: \"two\",\n}\nvec=[1, 2, 3]\n",
    );
}

#[test]
fn mir_fmt_write_to_string_and_format() {
    assert_mir_output(
        "write-string",
        r#"use std::fmt::Write as _;
fn main() {
    let v = std::hint::black_box(9);
    let mut s = String::new();
    write!(s, "w={:>4}|", v).unwrap();
    writeln!(s, "end").unwrap();
    println!("len={} s={s}", s.len());
    let t = format!("fmt {} {:03}", "x", std::hint::black_box(7));
    println!("t={t}");
}
"#,
        "len=11 s=w=   9|end\n\nt=fmt x 007\n",
    );
}

#[test]
fn mir_fmt_floats() {
    assert_mir_output(
        "floats",
        r#"fn main() {
    println!("{} {:.2} {:e}", std::hint::black_box(1.5f64), 3.14159f64, 12345.678f64);
}
"#,
        "1.5 3.14 1.2345678e4\n",
    );
}

#[test]
fn mir_fmt_eprint_goes_to_stderr() {
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let dir = temp_dir("eprint");
    let guest = fixture(
        &dir,
        "guest.rs",
        "fn main() { eprintln!(\"err-line {}\", std::hint::black_box(99)); println!(\"out-line\"); }\n",
    );
    let out = run_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
    );
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "out-line\n");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("err-line 99"),
        "guest stderr missing its eprintln line: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The conversion contrast the configuration stands on:
/// with a MIR sysroot, the family's bodies are converted
/// from std's MIR; without one, `_print` keeps its builtin
/// claim and no fmt body is collected.
#[test]
fn mir_sysroot_conversion_contrast() {
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let dir = temp_dir("contrast");
    let guest = fixture(
        &dir,
        "guest.rs",
        "fn main() { println!(\"{:>8}\", std::hint::black_box(42)); }\n",
    );
    let with = convert_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
    );
    let with = String::from_utf8_lossy(&with.stdout);
    assert!(
        with.contains("fn std::io::_print:") && with.contains("[converted]"),
        "with the MIR sysroot, _print must be converted:\n{with}"
    );
    assert!(
        with.lines()
            .any(|l| l.starts_with("fn std::fmt::write:") && l.contains("[converted]")),
        "with the MIR sysroot, core::fmt::write must be converted:\n{with}"
    );
    let without = convert_driver(&guest, &[]);
    let without = String::from_utf8_lossy(&without.stdout);
    assert!(
        without.contains("fn std::io::_print: SKIPPED (implemented as an interpreter builtin"),
        "without a MIR sysroot, _print must keep its builtin claim:\n{without}"
    );
}

/// The default configuration is behaviour-identical: the
/// same guest, run with no MIR sysroot configured, prints
/// the same text through the modelled family.
#[test]
fn default_configuration_prints_the_same() {
    let dir = temp_dir("default");
    let guest = fixture(
        &dir,
        "guest.rs",
        "fn main() { println!(\"[{:>8}]\", std::hint::black_box(42)); }\n",
    );
    let out = run_driver(&guest, &[]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "default-mode guest failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "[      42]\n");
}
