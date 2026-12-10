//! Regression battery for Issue #1275: a `fmt` trait
//! method named by a function-item value (the formatter
//! pointer of a raw `fmt::Argument` a library body builds
//! when `format_args!` is inlined into it at opt-level 2+)
//! is served by the structural fmt engine in the default
//! configuration, never by a collected impl body.
//!
//! `fn_def_value_key` names such a value by the impl
//! instance the resolution in `find_impl_key_for` finds,
//! and only when no body resolves does it fall back to the
//! synthetic instance name the engine denominates the
//! `Self` type from. The resolution used to fail on its
//! own for a `Vec` `Self`: the exact candidate spells the
//! allocator argument (`Vec<i32, Global>`) the body keys
//! elide (`Vec<i32>`), and the fallback scan reported the
//! plain and bracket spellings of one impl as two
//! candidates, hence an ambiguity. Since the scan equates
//! those spellings (the phase-2 impl-key judgement), the
//! scan resolves the instance, the value is named by the
//! collected body, and the engine is handed a value it
//! cannot denominate: formatting `&Vec<i32>` stopped with
//! "Debug formatting for an ADT value (no derived-Debug
//! shape was recorded for its type)" and the record pair
//! `tests/coverage/iffy/uses_crate.rs` /
//! `uses_inline_crate.rs` regressed in the official
//! measurement (runs 48539925170 / 48542209265).
//!
//! The fix states the designated-server rule in
//! `fn_def_value_key` itself, mirroring the guard
//! `find_impl_callee` applies to direct calls: in the
//! default configuration a `fmt` method on a foreign
//! `Self` type (a `std` / `core` / `alloc` type, or a
//! `dyn` receiver) is not resolved to a collected body
//! from a function-item value either. Under the MIR
//! sysroot the rule does not apply and the bodies serve,
//! as before.
//!
//! The guest is the `uses_crate.rs` shape in one file:
//! generic functions over a `Debug` bound whose bodies
//! print their argument, instantiated over `&Vec<i32>`,
//! `Vec<i32>` and string slices from two call sites, run
//! at opt-level 2 and 3 (the levels at which the
//! `Argument` construction inlines into the generic
//! bodies) in both configurations at the native output.
//! On the unfixed base the opt-level runs print the
//! library-side lines and stop at the `&Vec` call with
//! the error above (exit 2).

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn driver_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_sparagmos-driver"))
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

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-fmt-fn-def-{}-{tag}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_driver(src: &Path, cwd: &Path, extra: &[&str]) -> Output {
    Command::new(driver_bin())
        .arg("run")
        .arg(src)
        .args(extra)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("failed to run sparagmos-driver")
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

const GUEST: &str = r#"use std::fmt::Debug;

pub fn used_function() {
    let is_true = std::env::args().len() == 1;
    let mut countdown = 0;
    if is_true {
        countdown = 10;
    }
    println!("countdown {countdown}");
    use_this_lib_crate();
}

pub fn used_only_from_bin_crate_generic_function<T: Debug>(arg: T) {
    println!("used_only_from_bin_crate_generic_function with {arg:?}");
}

pub fn used_only_from_this_lib_crate_generic_function<T: Debug>(arg: T) {
    println!("used_only_from_this_lib_crate_generic_function with {arg:?}");
}

pub fn used_from_bin_crate_and_lib_crate_generic_function<T: Debug>(arg: T) {
    println!("used_from_bin_crate_and_lib_crate_generic_function with {arg:?}");
}

pub fn used_with_same_type_from_bin_crate_and_lib_crate_generic_function<T: Debug>(arg: T) {
    println!("used_with_same_type_from_bin_crate_and_lib_crate_generic_function with {arg:?}");
}

fn use_this_lib_crate() {
    used_from_bin_crate_and_lib_crate_generic_function("used from library used_crate.rs");
    used_with_same_type_from_bin_crate_and_lib_crate_generic_function(
        "used from library used_crate.rs",
    );
    let some_vec = vec![5, 6, 7, 8];
    used_only_from_this_lib_crate_generic_function(some_vec);
    used_only_from_this_lib_crate_generic_function("used ONLY from library used_crate.rs");
}

fn main() {
    used_function();
    let some_vec = vec![1, 2, 3, 4];
    used_only_from_bin_crate_generic_function(&some_vec);
    used_only_from_bin_crate_generic_function("used from bin uses_crate.rs");
    used_from_bin_crate_and_lib_crate_generic_function(some_vec);
    used_with_same_type_from_bin_crate_and_lib_crate_generic_function("interesting?");
}
"#;

const EXPECTED: &str = "countdown 10\nused_from_bin_crate_and_lib_crate_generic_function with \"used from library used_crate.rs\"\nused_with_same_type_from_bin_crate_and_lib_crate_generic_function with \"used from library used_crate.rs\"\nused_only_from_this_lib_crate_generic_function with [5, 6, 7, 8]\nused_only_from_this_lib_crate_generic_function with \"used ONLY from library used_crate.rs\"\nused_only_from_bin_crate_generic_function with [1, 2, 3, 4]\nused_only_from_bin_crate_generic_function with \"used from bin uses_crate.rs\"\nused_from_bin_crate_and_lib_crate_generic_function with [1, 2, 3, 4]\nused_with_same_type_from_bin_crate_and_lib_crate_generic_function with \"interesting?\"\n";

/// Run the guest at one opt-level in both
/// configurations and require the native output.
fn assert_guest(tag: &str, opt: &str) {
    let dir = temp_dir(tag);
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let guest = dir.join("guest.rs");
    std::fs::File::create(&guest)
        .unwrap()
        .write_all(GUEST.as_bytes())
        .unwrap();
    let out = run_driver(&guest, &work, &["--rustc-arg", opt]);
    assert_run(&format!("{tag}/default"), &out, 0, EXPECTED, "");
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_driver(
        &guest,
        &work,
        &[
            "--mir-sysroot",
            sysroot.to_str().unwrap(),
            "--rustc-arg",
            opt,
        ],
    );
    assert_run(&format!("{tag}/mir"), &out, 0, EXPECTED, "");
}

#[test]
fn fmt_fn_def_value_opt_level_2() {
    assert_guest("opt2", "-Copt-level=2");
}

#[test]
fn fmt_fn_def_value_opt_level_3() {
    assert_guest("opt3", "-Copt-level=3");
}
