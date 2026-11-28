//! Crate-type handling, end to end through the driver binary.
//!
//! Convert mode mirrors compiletest, which passes no `--crate-type`
//! for a test file: a forwarded `--crate-type` or a source-level
//! `#![crate_type]` declaration governs when present, and rustc's
//! default (bin) applies otherwise -- entry-point checks and
//! dead-code reachability roots included. Run mode keeps its
//! `--crate-type=lib` pin but caps lints: the pin removes the
//! entry-point reachability roots, so lint levels under it are
//! not the native compile's. Each test writes a tiny crate to a temp
//! dir and spawns the driver binary (built with the pinned 1.100.0
//! toolchain, see the crate README).

use std::process::Command;

/// Fixture directories this test process created under the
/// system temp directory, removed when the process exits.
/// Tests spawn the driver per case and used to leave every
/// fixture directory behind (#537); the registry keeps the
/// per-test `temp_dir` shape and sweeps at exit instead.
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

fn run_driver(mode: Option<&str>, source: &str, extra: &[&str]) -> (i32, String, String) {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-crate-type-{}-{}",
        std::process::id(),
        source.len() * 131 + extra.len()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    let src = dir.join("case.rs");
    std::fs::write(&src, source).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"));
    if let Some(mode) = mode {
        cmd.arg(mode);
    }
    cmd.arg(&src).arg("--edition").arg("2021");
    for a in extra {
        cmd.arg(a);
    }
    let out = cmd.output().expect("failed to run sparagmos-driver");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn convert_mode_main_is_a_dead_code_root() {
    // Under the old `--crate-type=lib` pin this was rejected with
    // "function `main` is never used": in a library crate `main` is
    // an ordinary private function. As a bin (compiletest's shape)
    // it is the entry point and a reachability root.
    let (code, stdout, stderr) = run_driver(
        None,
        "#![deny(dead_code)]\nfn main() {}\n",
        &[],
    );
    assert_eq!(code, 0, "stdout={stdout}\nstderr={stderr}");
    assert!(stdout.contains("converted:"), "stdout={stdout}");
}

#[test]
fn convert_mode_without_main_is_a_compilation_failure() {
    // No `main`, no `#![no_main]`, no crate-type declaration: rustc's
    // bin default applies and the entry-point check fires (E0601),
    // as it does under compiletest.
    let (code, _stdout, stderr) = run_driver(None, "pub fn f() {}\n", &[]);
    assert_eq!(code, 1, "stderr={stderr}");
    assert!(
        stderr.contains("compilation failed"),
        "stderr={stderr}"
    );
    assert!(stderr.contains("E0601"), "stderr={stderr}");
}

#[test]
fn convert_mode_declared_crate_type_governs() {
    // A source-level `#![crate_type]` declaration decides, as under
    // compiletest (which passes no flag of its own).
    let (code, stdout, stderr) = run_driver(
        None,
        "#![crate_type = \"rlib\"]\npub fn f() {}\n",
        &[],
    );
    assert_eq!(code, 0, "stdout={stdout}\nstderr={stderr}");
    assert!(stdout.contains("converted:"), "stdout={stdout}");
}

#[test]
fn convert_mode_forwarded_crate_type_governs() {
    // A caller-forwarded `--crate-type` (a test's own compile-flags,
    // forwarded by the subset runner) decides.
    let (code, stdout, stderr) = run_driver(
        None,
        "pub fn f() {}\n",
        &["--rustc-arg", "--crate-type=rlib"],
    );
    assert_eq!(code, 0, "stdout={stdout}\nstderr={stderr}");
    assert!(stdout.contains("converted:"), "stdout={stdout}");
}

#[test]
fn run_mode_caps_lints_under_the_lib_pin() {
    // Run mode still pins `--crate-type=lib`, under which this
    // program's `main` is dead code -- but run mode caps lints at
    // allow, so the front end accepts it and the program runs,
    // exactly as the native binary compile (the run's reference)
    // accepts it: in a bin crate `main` is a reachability root
    // and the denied lint never fires. Lint levels are not part
    // of an execution verdict; a lint that fails the native
    // compile keeps a program from ever reaching the driver.
    let (code, stdout, stderr) = run_driver(
        Some("run"),
        "#![deny(dead_code)]\nfn main() { println!(\"hi\"); }\n",
        &[],
    );
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(stdout.contains("hi"), "stdout={stdout}");
}

#[test]
fn convert_mode_lint_errors_still_fail() {
    // The cap is run-mode only: convert mode's front end mirrors
    // compiletest's, so a denied lint on a function that is dead
    // code in any crate shape still fails the compilation.
    let (code, _stdout, stderr) = run_driver(
        None,
        "#![deny(dead_code)]\nfn unused() {}\nfn main() {}\n",
        &[],
    );
    assert_eq!(code, 1, "stderr={stderr}");
    assert!(
        stderr.contains("function `unused` is never used"),
        "stderr={stderr}"
    );
}
#[test]
fn run_mode_randomize_layout_keeps_the_binary_shape() {
    // The `tests/ui/layout/randomize.rs` randomize-layout
    // revision shape: under `-Zrandomize-layout` the front end
    // must evaluate this `offset_of!` constant against the
    // randomized layouts, under which the two instantiations'
    // field offsets differ. Under run mode's `--crate-type=lib`
    // pin the constant is evaluated against un-randomized
    // layouts and the compilation fails with E0080 (the same
    // failure the reference toolchain gives the lib shape);
    // with the pin lifted for this flag the program compiles
    // and runs, as the native binary compile does.
    let source = "\
#![feature(offset_of_enum)]
pub struct Foo<T>(u32, T, u8);
#[repr(transparent)]
pub struct TransparentWrapper(u16);
const _: () = {
    assert!(
        std::mem::offset_of!(Foo::<u16>, 1)
            != std::mem::offset_of!(Foo::<TransparentWrapper>, 1)
    );
};
fn main() { println!(\"ran\"); }
";
    let (code, stdout, stderr) = run_driver(
        Some("run"),
        source,
        &[
            "--rustc-arg",
            "--cfg=randomize_layout",
            "--rustc-arg",
            "-Zrandomize-layout",
            "--rustc-arg",
            "-Zlayout-seed=2",
        ],
    );
    assert_eq!(code, 0, "stdout={stdout}\nstderr={stderr}");
    assert!(stdout.contains("ran"), "stdout={stdout}");
}
