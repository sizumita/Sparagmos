//! Anonymous constants and the link-symbol question
//! (Issue #510): converting a crate whose impls carry
//! concrete const-generic arguments materializes the
//! argument's anonymous constant (`{constant#0}`) as a
//! body of its own, and the conversion records a link
//! symbol for every instance it registers. An anonymous
//! constant is not a linkable item -- the compiler
//! evaluates it where it is used and emits no symbol for
//! it -- and the legacy symbol mangler cannot name one:
//! computing the constant's type walks its def path to
//! the crate root and reports an internal compiler error
//! ("finding type for ..., encountered def-id ... with
//! no parent"). The panic containment around the symbol
//! question caught the mangler's panic and reset the
//! session error count, but the report itself had
//! already reached stderr, where it read as a crash of a
//! compilation rustc accepts -- the legacy revisions of
//! tests/ui/symbol-names/const-generics.rs and
//! tests/ui/symbol-names/issue-76365.rs. The symbol
//! question is now skipped for an instance whose own
//! definition is an anonymous constant. The fixtures pin
//! both mangling versions converting completely with no
//! internal-error report: the constant itself, and a
//! method of the same impl (an instance that merely
//! mentions the constant in its arguments names normally
//! and keeps its symbol).

use std::path::PathBuf;
use std::process::Command;

/// Fixture directories this test process created under the
/// system temp directory, removed when the process exits.
static SCRATCH_DIRS: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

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

fn driver() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_sparagmos-driver"))
}

fn write_fixture(name: &str, src: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-anon-const-symbol-{}-{name}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create fixture dir");
    register_scratch_dir(&dir);
    let path = dir.join(format!("{name}.rs"));
    std::fs::write(&path, src).expect("write fixture");
    path
}

/// Convert `fixture` (convert mode: no subcommand), returning
/// (exit code, stdout, stderr). Mirrors the subset runner's
/// invocations, which carry RUSTC_BOOTSTRAP=1 for the embedded
/// nightly rustc.
fn convert(name: &str, src: &str, rustc_args: &[&str]) -> (Option<i32>, String, String) {
    let fixture = write_fixture(name, src);
    let mut cmd = Command::new(driver());
    cmd.arg(&fixture).arg("--edition").arg("2021");
    cmd.arg("--compiletest-check-mode");
    cmd.env("RUSTC_BOOTSTRAP", "1");
    cmd.env_remove("SPARAGMOS_DUMP");
    for a in rustc_args {
        cmd.arg("--rustc-arg").arg(a);
    }
    let out = cmd.output().expect("spawn driver");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// The conversion of the const-generic fixture under one
/// symbol-mangling version: exit 0, the target crate
/// converted completely, and no internal compiler error
/// anywhere in the output (the runner reads any such
/// report in stderr as a crash of the compilation).
fn assert_clean_conversion(name: &str, rustc_args: &[&str]) {
    let (code, stdout, stderr) = convert(name, CONST_GENERIC_RS, rustc_args);
    assert_eq!(code, Some(0), "driver failed: {stderr}");
    assert!(
        !stderr.contains("internal compiler error"),
        "the symbol question reported an internal compiler error:\n{stderr}"
    );
    let line = stdout
        .lines()
        .find(|l| l.starts_with("target-crate converted:"))
        .expect("target-crate conversion summary");
    assert!(
        line.ends_with("skipped: 0"),
        "target crate conversion incomplete: {line}\n{stdout}"
    );
    // Both bodies are present: the anonymous constant the
    // concrete argument materializes, and the method whose
    // instance merely mentions it.
    assert!(
        stdout.contains("{constant#0}"),
        "the anonymous constant body is missing:\n{stdout}"
    );
    assert!(
        stdout.contains("::foo"),
        "the impl method body is missing:\n{stdout}"
    );
}

/// The shape of tests/ui/symbol-names/const-generics.rs in
/// miniature: a const-generic struct, an impl over a
/// concrete const argument (which materializes the
/// argument's anonymous constant), and a generic impl.
const CONST_GENERIC_RS: &str = "\
pub struct S<const F: char>;

impl S<'A'> {
    pub fn foo() {}
}

impl<const F: char> S<F> {
    pub fn bar() {}
}
";

#[test]
fn anon_const_legacy_mangling_reports_no_internal_error() {
    assert_clean_conversion(
        "legacy",
        &[
            "-Z",
            "unstable-options",
            "-C",
            "symbol-mangling-version=legacy",
            "--crate-type",
            "lib",
        ],
    );
}

#[test]
fn anon_const_v0_mangling_reports_no_internal_error() {
    assert_clean_conversion(
        "v0",
        &["-C", "symbol-mangling-version=v0", "--crate-type", "lib"],
    );
}
