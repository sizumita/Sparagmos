//! Run-mode tests for the address identity of a reference
//! constant that reaches the interpreter as a detached copy
//! of a static's storage (the `tests/ui/statics/const_generics.rs`
//! shape, Refs #511): a `&'static usize` const generic argument
//! whose value is `&FOO` materialises in the optimised MIR as a
//! plain memory allocation holding a byte copy of `FOO`'s
//! initialiser, its provenance naming the copy, not the static.
//! The conversion identifies such a copy with the one local
//! static it duplicates (see `identify_static_copy`), so under
//! optimisation -- where native codegen merges the copy with
//! the static -- `ptr::eq` against the static itself answers
//! true, while an unoptimised build keeps the two at distinct
//! addresses and the same program answers false there.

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

fn run_driver_extra(src: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .args(extra)
        .env("RUSTC_BOOTSTRAP", "1")
        .output()
        .expect("failed to run sparagmos-driver")
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-const-static-identity-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

/// Run one fixture at one opt-level and require the exact
/// native stdout.
fn run_ok(tag: &str, src: &str, opt: &str, expected_stdout: &str) {
    let dir = temp_dir(tag);
    let path = fixture(&dir, "case.rs", src);
    let out = run_driver_extra(&path, &["--rustc-arg", opt]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "case {tag} must run to completion at {opt}; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected_stdout,
        "case {tag} stdout mismatch at {opt}; stderr={stderr}"
    );
}

/// The record's shape: the const generic argument is `&FOO`
/// itself. Under optimisation the argument's materialised copy
/// is the static, so the equality holds; unoptimised, the copy
/// is a distinct object and it does not. The value read through
/// the argument is the static's contents at both levels.
const RECORD_SHAPE: &str = r#"
#![feature(adt_const_params, unsized_const_params)]
#![allow(incomplete_features)]
static FOO: usize = 42;
const BAR: &usize = &FOO;
fn foo<const X: &'static usize>() {
    println!("eq={} val={}", std::ptr::eq(X, &FOO), *X);
}
fn main() { foo::<BAR>(); }
"#;

#[test]
fn const_generic_ref_to_static_identified_when_optimised() {
    run_ok("record-opt", RECORD_SHAPE, "-Copt-level=2", "eq=true val=42\n");
}

#[test]
fn const_generic_ref_to_static_distinct_when_unoptimised() {
    run_ok("record-noopt", RECORD_SHAPE, "-Copt-level=0", "eq=false val=42\n");
}

/// A copy whose contents match a *different* static is
/// identified with that static, not with the first one whose
/// type fits: the identification is by exact contents.
#[test]
fn const_generic_ref_identifies_the_matching_static() {
    run_ok(
        "matching-static",
        r#"
#![feature(adt_const_params, unsized_const_params)]
#![allow(incomplete_features)]
static FOO: usize = 42;
static BAZ: usize = 43;
const BAR: &usize = &BAZ;
fn foo<const X: &'static usize>() {
    println!("foo={} baz={}", std::ptr::eq(X, &FOO), std::ptr::eq(X, &BAZ));
}
fn main() { foo::<BAR>(); }
"#,
        "-Copt-level=2",
        "foo=false baz=true\n",
    );
}

/// Two statics with identical contents leave a copy
/// unidentified -- it names neither -- but reads through it
/// still yield the contents, at either opt-level.
#[test]
fn const_generic_ref_with_ambiguous_contents_still_reads() {
    let src = r#"
#![feature(adt_const_params, unsized_const_params)]
#![allow(incomplete_features)]
static FOO: usize = 42;
static TWIN: usize = 42;
const BAR: &usize = &FOO;
fn foo<const X: &'static usize>() {
    println!("val={}", *X);
}
fn main() { foo::<BAR>(); }
"#;
    run_ok("ambiguous-opt", src, "-Copt-level=2", "val=42\n");
    run_ok("ambiguous-noopt", src, "-Copt-level=0", "val=42\n");
}

/// The same identification for a small aggregate static: the
/// copy of the pair's initialiser is the pair itself under
/// optimisation.
#[test]
fn const_generic_ref_to_aggregate_static_identified_when_optimised() {
    run_ok(
        "aggregate-opt",
        r#"
#![feature(adt_const_params, unsized_const_params)]
#![allow(incomplete_features)]
static PAIR: (u32, u32) = (7, 9);
const BAR: &(u32, u32) = &PAIR;
fn foo<const X: &'static (u32, u32)>() {
    println!("eq={} sum={}", std::ptr::eq(X, &PAIR), X.0 + X.1);
}
fn main() { foo::<BAR>(); }
"#,
        "-Copt-level=2",
        "eq=true sum=16\n",
    );
}
