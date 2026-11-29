//! Run-mode regression tests for the address identity of
//! block-scoped locals (Issue #463, the rustc suite's
//! `equal-pointers-unequal` family, rustc #107975).
//!
//! Two locals `v` declared in disjoint `{ .. }` scopes of
//! one function, each address-taken and cast to an integer
//! inside its own scope, reuse one stack slot under native
//! stack colouring, so the two integers are equal -- and
//! every observation of them (a direct comparison, an
//! `#[inline(always)]` helper, an `#[inline(never)]` helper,
//! their difference, their formatting) must agree, because
//! the model's addresses are the one consistent assignment
//! codegen's colouring implies. The suite records pin the
//! native binary's self-contradictory observations of the
//! same program (LLVM's `icmp eq` fold over the two
//! allocations), which no execution of the converted MIR
//! reproduces; the runner classifies those records as not
//! attempted (Issue #546). What the interpreter owes the
//! family is the consistent side: the sharing itself, in
//! all three address forms the suite uses (`&v as *const _
//! as usize`, `addr_of!(v).addr()` via `ptr::from_ref`,
//! and `expose_provenance()`), and distinct addresses for
//! locals that are live at the same time.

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

fn run_driver(src: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .env("RUSTC_BOOTSTRAP", "1")
        .output()
        .expect("failed to run sparagmos-driver")
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-eqptr-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

fn assert_runs(tag: &str, src: &str, marker: &str) {
    let dir = temp_dir(tag);
    let file = fixture(&dir, "main.rs", src);
    let out = run_driver(&file);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains(marker),
        "driver run failed for {tag}: status {:?}, stdout: {stdout}, stderr: {stderr}",
        out.status
    );
}

/// The `as-cast` form with the two scopes adjacent, judged
/// by every consistent observation at once (the suite's
/// `inline2` shape): the addresses format alike, compare
/// equal directly and through both inlining helpers.
#[test]
fn as_cast_scopes_share_an_address() {
    assert_runs(
        "as-cast",
        r#"
#[inline(never)]
fn cmp(a: usize, b: usize) -> bool {
    a == b
}

#[inline(always)]
fn cmp_in(a: usize, b: usize) -> bool {
    a == b
}

fn main() {
    let a = {
        let v = 0;
        &v as *const _ as usize
    };
    let b = {
        let v = 0;
        &v as *const _ as usize
    };
    assert_eq!(format!("{a}"), format!("{b}"));
    assert_eq!(format!("{}", a == b), "true");
    assert_eq!(format!("{}", cmp_in(a, b)), "true");
    assert_eq!(format!("{}", cmp(a, b)), "true");
    println!("as-cast-ok");
}
"#,
        "as-cast-ok",
    );
}

/// The same sharing when a call (the first address's own
/// formatting) separates the two scopes into different
/// blocks of `main`.
#[test]
fn as_cast_scopes_share_across_a_call() {
    assert_runs(
        "as-cast-separated",
        r#"
fn main() {
    let a = {
        let v = 0;
        &v as *const _ as usize
    };
    println!("a={a}");
    let b = {
        let v = 0;
        &v as *const _ as usize
    };
    println!("b={b}");
    assert_eq!(a, b);
    println!("as-cast-separated-ok");
}
"#,
        "as-cast-separated-ok",
    );
}

/// The strict-provenance form: the address reaches its
/// integer through the `addr()` call, whose result is live
/// across the second scope.
#[test]
fn strict_provenance_scopes_share_an_address() {
    assert_runs(
        "strict",
        r#"
use std::ptr;

#[inline(never)]
fn cmp(a: usize, b: usize) -> bool {
    a == b
}

fn main() {
    let a = {
        let v = 0;
        ptr::from_ref(&v).addr()
    };
    let b = {
        let v = 0;
        ptr::from_ref(&v).addr()
    };
    assert_eq!(format!("{a}"), format!("{b}"));
    assert_eq!(format!("{}", a == b), "true");
    assert_eq!(format!("{}", cmp(a, b)), "true");
    println!("strict-ok");
}
"#,
        "strict-ok",
    );
}

/// The exposed-provenance form of the same shape.
#[test]
fn exposed_provenance_scopes_share_an_address() {
    assert_runs(
        "exposed",
        r#"
use std::ptr;

#[inline(never)]
fn cmp(a: usize, b: usize) -> bool {
    a == b
}

fn main() {
    let a = {
        let v = 0u8;
        ptr::from_ref(&v).expose_provenance()
    };
    let b = {
        let v = 0u8;
        ptr::from_ref(&v).expose_provenance()
    };
    assert_eq!(format!("{a}"), format!("{b}"));
    assert_eq!(format!("{}", a == b), "true");
    assert_eq!(format!("{}", cmp(a, b)), "true");
    println!("exposed-ok");
}
"#,
        "exposed-ok",
    );
}

/// The suite's `zero` shape with its consistent reading:
/// the difference of the two addresses is zero, formats
/// as zero, and compares equal to zero.
#[test]
fn scoped_addresses_subtract_to_zero() {
    assert_runs(
        "zero",
        r#"
fn main() {
    let a: usize = {
        let v = 0u8;
        &v as *const _ as usize
    };
    let b: usize = {
        let v = 0u8;
        &v as *const _ as usize
    };
    let i: usize = a - b;
    assert_eq!(i, 0);
    assert_eq!(format!("{i}"), "0");
    println!("zero-ok");
}
"#,
        "zero-ok",
    );
}

/// Sharing is for disjoint scopes only: two locals that
/// are live at the same time keep distinct addresses.
#[test]
fn simultaneous_locals_stay_distinct() {
    assert_runs(
        "distinct",
        r#"
fn main() {
    let x = 1;
    let y = 2;
    let p = &x as *const _ as usize;
    let q = &y as *const _ as usize;
    assert_ne!(p, q);
    assert_eq!(x + y, 3);
    println!("distinct-ok");
}
"#,
        "distinct-ok",
    );
}
