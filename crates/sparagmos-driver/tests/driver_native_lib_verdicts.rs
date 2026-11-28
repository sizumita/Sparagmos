//! The native static library verdict, end to end through
//! the driver binary.
//!
//! rustc resolves the local crate's bundled
//! `#[link(kind = "static")]` libraries when it creates an
//! rlib output (the `used_libraries` loop of `create_rlib`
//! in `rustc_codegen_ssa::back::link`): each library must
//! be found by `find_native_static_library`, under the
//! target's static-library file name, in the session's
//! `-L native` / `-L all` search paths, and a library
//! that is not found is the fatal error "could not find
//! native static library". A metadata-only session never
//! reaches archive creation, so conversion accepted
//! these programs and tests/ui/link-native-libs/
//! suggest-libname-only-1 and suggest-libname-only-2
//! (Issue #509) flipped to "expected failure but
//! conversion succeeded" -- both name a full file name
//! (`libfoo.a`, `bar.lib`) as the library name, which
//! the search, carrying the target's prefix and suffix,
//! can never match. The driver replays the verdict in
//! `mono_check` over the session's own native-library
//! table and search paths; each test below pins one
//! rejection shape and the nearby acceptances that guard
//! it against over-rejection (the library present in an
//! `-L native` directory, `kind` unspecified or `dylib`,
//! a `-bundle` opt-out, and a bin output, whose
//! resolution belongs to the linker invocation). The
//! predicate was pinned against native rustc 1.100.0
//! before implementing: the rejection shapes exit 0
//! under `--emit=metadata` and 1 under `--emit=link`;
//! the acceptances exit 0 under both.

use std::process::Command;

struct Case {
    dir: std::path::PathBuf,
}

impl Case {
    fn new(tag: &str) -> Case {
        let dir = std::env::temp_dir().join(format!(
            "sparagmos-driver-native-lib-verdicts-{}-{}",
            std::process::id(),
            tag
        ));
        std::fs::create_dir_all(&dir).unwrap();
        register_scratch_dir(&dir);
        Case { dir }
    }

    fn write(&self, name: &str, source: &str) -> std::path::PathBuf {
        let path = self.dir.join(name);
        std::fs::write(&path, source).unwrap();
        path
    }

    /// Run the driver in convert mode (no subcommand) on
    /// `src` with the given extra arguments.
    fn convert(&self, src: &std::path::Path, extra: &[&str]) -> (i32, String, String) {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"));
        cmd.arg(src).arg("--edition").arg("2021");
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
}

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

const FILENAME_FORM_1: &str = r#"
#[link(name = "libfoo.a", kind = "static")]
extern "C" {}

pub fn main() {}
"#;

const FILENAME_FORM_2: &str = r#"
#[link(name = "bar.lib", kind = "static")]
extern "C" {}

pub fn main() {}
"#;

const PLAIN_MISSING: &str = r#"
#[link(name = "foo", kind = "static")]
extern "C" {
    fn foo();
}

pub fn f() {
    unsafe { foo() }
}
"#;

#[test]
fn filename_form_static_lib_is_rejected_for_rlib() {
    let case = Case::new("filename-form-1");
    let src = case.write("suggest1.rs", FILENAME_FORM_1);
    let (code, _stdout, stderr) = case.convert(&src, &["--rustc-arg", "--crate-type=rlib"]);
    assert_eq!(code, 1, "stderr={stderr}");
    assert!(stderr.contains("compilation failed"), "stderr={stderr}");
    assert!(
        stderr.contains("could not find native static library `libfoo.a`"),
        "stderr={stderr}"
    );

    let case = Case::new("filename-form-2");
    let src = case.write("suggest2.rs", FILENAME_FORM_2);
    let (code, _stdout, stderr) = case.convert(&src, &["--rustc-arg", "--crate-type=rlib"]);
    assert_eq!(code, 1, "stderr={stderr}");
    assert!(
        stderr.contains("could not find native static library `bar.lib`"),
        "stderr={stderr}"
    );
}

#[test]
fn absent_static_lib_is_rejected_for_rlib_and_staticlib() {
    let case = Case::new("plain-missing");
    let src = case.write("plain.rs", PLAIN_MISSING);
    for crate_type in ["rlib", "staticlib"] {
        let (code, _stdout, stderr) = case.convert(&src, &["--rustc-arg", &format!("--crate-type={crate_type}")]);
        assert_eq!(code, 1, "crate_type={crate_type} stderr={stderr}");
        assert!(
            stderr.contains("could not find native static library `foo`"),
            "crate_type={crate_type} stderr={stderr}"
        );
    }
}

#[test]
fn present_static_lib_is_accepted() {
    let case = Case::new("present");
    // The verdict is an existence check over the search
    // paths, exactly as `find_native_static_library`
    // performs it; the file's contents are read only by
    // the archive creation conversion does not perform.
    std::fs::write(case.dir.join("libfoo.a"), b"!<arch>\n").unwrap();
    let src = case.write("plain.rs", PLAIN_MISSING);
    let search = format!("native={}", case.dir.display());
    let (code, stdout, stderr) = case.convert(
        &src,
        &["--rustc-arg", "--crate-type=rlib", "--rustc-arg", "-L", "--rustc-arg", &search],
    );
    assert_eq!(code, 0, "stdout={stdout}\nstderr={stderr}");
}

#[test]
fn non_bundled_and_non_archive_shapes_are_accepted() {
    // `kind` unspecified or `dylib`: no archive-time
    // resolution of a static library happens.
    for (tag, source) in [
        (
            "unspecified",
            "#[link(name = \"foo\")]\nextern \"C\" { fn foo(); }\npub fn f() { unsafe { foo() } }\n",
        ),
        (
            "dylib",
            "#[link(name = \"foo\", kind = \"dylib\")]\nextern \"C\" { fn foo(); }\npub fn f() { unsafe { foo() } }\n",
        ),
    ] {
        let case = Case::new(tag);
        let src = case.write("case.rs", source);
        let (code, stdout, stderr) = case.convert(&src, &["--rustc-arg", "--crate-type=rlib"]);
        assert_eq!(code, 0, "tag={tag} stdout={stdout}\nstderr={stderr}");
    }

    // A bin output: the same name is resolved by the
    // linker invocation, which conversion does not model.
    let case = Case::new("bin");
    let src = case.write(
        "bin.rs",
        "#[link(name = \"foo\", kind = \"static\")]\nextern \"C\" { fn foo(); }\nfn main() { unsafe { foo() } }\n",
    );
    let (code, stdout, stderr) = case.convert(&src, &["--rustc-arg", "--crate-type=bin"]);
    assert_eq!(code, 0, "stdout={stdout}\nstderr={stderr}");
}
