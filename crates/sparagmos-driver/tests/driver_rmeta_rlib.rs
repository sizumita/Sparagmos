//! A metadata-only auxiliary crate and the rlib form a
//! linked output requires of it, end to end through the
//! driver binary.
//!
//! The auxiliary crate of the `tests/ui/rmeta` family is
//! built with `--emit=metadata`: its native build produces
//! an `.rmeta` and no rlib. A dependent compilation that
//! creates a linked output (an executable, a static
//! library) loads every upstream crate in rlib form, so
//! rustc rejects it with "crate `rmeta_meta` required to
//! be available in rlib format, but was not found in this
//! form" (`tests/ui/rmeta/rmeta_bin.rs`, and
//! `rmeta_lib.rs`, whose root's `main` makes it a binary
//! crate). The same dependent under `--emit=metadata` or
//! `--emit=obj,metadata` links nothing and is accepted
//! (`rmeta-pass.rs`, `rmeta_bin-pass.rs`), and an rlib
//! dependent records the crate by name without loading it
//! in rlib form, so it is accepted too. The driver builds
//! the auxiliary's MIR anyway (its auxiliary builds encode
//! MIR a native metadata build would not), so conversion
//! succeeded for every shape until the rlib-form verdict
//! replayed the loader's rule.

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

/// The metadata-only auxiliary crate: the
/// `tests/ui/rmeta/auxiliary/rmeta-meta.rs` shape.
const META: &str = r#"//@ compile-flags: --emit=metadata
#![crate_type = "rlib"]

pub struct Foo {
    pub field: i32,
}

pub fn missing_optimized_mir() {
    println!("indeed");
}
"#;

/// The `rmeta_bin.rs` dependent: a binary crate using only
/// a struct literal of the metadata-only crate.
const MAIN_BIN: &str = r#"extern crate rmeta_meta;
use rmeta_meta::Foo;

fn main() {
    let _ = Foo { field: 42 };
}
"#;

/// The `rmeta_lib.rs` dependent: no `--crate-type` flag,
/// the root's `main` makes it a binary crate.
const MAIN_DEFAULT: &str = r#"extern crate rmeta_meta;
use rmeta_meta::Foo;

fn main() {
    let _ = Foo { field: 42 };
}
"#;

/// A staticlib dependent that declares the metadata-only
/// crate without using anything of it: creating the
/// archive still loads every upstream crate in rlib form.
const MAIN_STATICLIB: &str = r#"#![crate_type = "staticlib"]
extern crate rmeta_meta;

#[no_mangle]
pub extern "C" fn g() {}
"#;

/// An rlib dependent using the metadata-only crate's type:
/// an rlib records its upstream crates by name and loads
/// none of them in rlib form.
const MAIN_RLIB: &str = r#"#![crate_type = "rlib"]
extern crate rmeta_meta;

pub fn g() -> rmeta_meta::Foo {
    rmeta_meta::Foo { field: 1 }
}
"#;

fn run_driver(tag: &str, main_src: &str, rustc_args: &[&str]) -> std::process::Output {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-rmeta-rlib-{tag}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    let meta = dir.join("rmeta-meta.rs");
    std::fs::write(&meta, META).unwrap();
    let src = dir.join("main.rs");
    std::fs::write(&src, main_src).unwrap();

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"));
    cmd.arg(&src)
        .arg("--edition")
        .arg("2021")
        .arg("--aux")
        .arg(format!("rmeta_meta={}", meta.display()));
    for arg in rustc_args {
        cmd.arg("--rustc-arg").arg(arg);
    }
    cmd.output().expect("failed to run sparagmos-driver")
}

fn assert_rlib_rejection(tag: &str, main_src: &str, rustc_args: &[&str]) {
    let out = run_driver(tag, main_src, rustc_args);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "{tag}: the compilation must fail:\nstdout={stdout}\nstderr={stderr}"
    );
    assert!(
        stderr.contains("crate `rmeta_meta` required to be available in rlib format"),
        "{tag}: the failure must name the rlib form:\n{stderr}"
    );
}

fn assert_accepted(tag: &str, main_src: &str, rustc_args: &[&str]) {
    let out = run_driver(tag, main_src, rustc_args);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "{tag}: driver failed: status={:?}\nstdout={stdout}\nstderr={stderr}",
        out.status
    );
    assert!(
        stdout.contains("converted:"),
        "{tag}: summary should report counts:\n{stdout}"
    );
}

#[test]
fn bin_dependent_of_metadata_only_aux_is_rejected() {
    assert_rlib_rejection("bin", MAIN_BIN, &["--crate-type=bin"]);
}

#[test]
fn default_bin_dependent_of_metadata_only_aux_is_rejected() {
    assert_rlib_rejection("default", MAIN_DEFAULT, &[]);
}

#[test]
fn staticlib_dependent_of_metadata_only_aux_is_rejected() {
    assert_rlib_rejection("staticlib", MAIN_STATICLIB, &[]);
}

#[test]
fn metadata_bin_dependent_of_metadata_only_aux_is_accepted() {
    // The `rmeta-pass.rs` shape: `--emit=metadata` links
    // nothing, so no rlib form is required.
    assert_accepted(
        "metadata",
        MAIN_BIN,
        &["--crate-type=bin", "--emit=metadata"],
    );
}

#[test]
fn obj_metadata_bin_dependent_of_metadata_only_aux_is_accepted() {
    // The `rmeta_bin-pass.rs` shape: `--emit=obj,metadata`
    // produces codegen by-products but no linked output.
    assert_accepted(
        "obj-metadata",
        MAIN_BIN,
        &["--crate-type=bin", "--emit=obj,metadata"],
    );
}

#[test]
fn rlib_dependent_of_metadata_only_aux_is_accepted() {
    assert_accepted("rlib", MAIN_RLIB, &[]);
}
