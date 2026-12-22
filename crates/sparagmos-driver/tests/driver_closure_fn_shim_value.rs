//! Regression battery for the closure `Fn`-shim value
//! family (Issue #1374, the `tests/ui/sanitizer/cfi/
//! closures.rs` regression PR #1372 exposed): a
//! closure's `Fn::call` / `FnMut::call_mut` /
//! `FnOnce::call_once` taken as a function-item value
//! (`let call = Fn::<()>::call;`) and called through a
//! function pointer.
//!
//! The compiler serves a closure's `Fn` trait through
//! a generated shim, and no MIR body exists for the
//! shim instance, so conversion cannot resolve the
//! value to a collected impl body. The interpreter's
//! designated server for the call is the receiver
//! dispatch (`try_plain_fn_trait_call`), which keys on
//! the PLAIN trait path and applies the closure body
//! to the (receiver, argument tuple) the shim would
//! have received. `fn_def_value_key` therefore names
//! such a value by the plain trait path when its
//! `Self` type is a closure.
//!
//! The naming matters only when a body IS registered
//! under the plain name for a different instance --
//! here a `dyn Fn` forwarder, collected under
//! `std::ops::Fn::call` by the `Box<dyn Fn>` call
//! below. Before the fix, PR #1372's wrong-instance
//! guard renamed the closure's value to its impl
//! instance name (`<{closure} as std::ops::Fn>::
//! call`), which no body and no dispatch serves, and
//! the run stopped there as an unknown function
//! (exit 2).
//!
//! The guest exercises, in one program: the `dyn Fn`
//! and `dyn FnOnce` calls that register the plain-name
//! forwarders, then a closure's `Fn::call`,
//! `FnMut::call_mut` and `FnOnce::call_once` each
//! taken as a value and called through an
//! `extern "rust-call"` function pointer.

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
        "sparagmos-driver-closure-fn-shim-{}-{tag}",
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

const GUEST: &str = r##"#![feature(fn_traits)]
#![feature(unboxed_closures)]

fn use_fn<C>(call: extern "rust-call" fn(&C, ()) -> i32, f: &C) -> i32 {
    call(f, ())
}

fn use_fn_mut<C>(call: extern "rust-call" fn(&mut C, ()) -> i32, f: &mut C) -> i32 {
    call(f, ())
}

fn use_fn_once<C>(call: extern "rust-call" fn(C, ()) -> i32, f: C) -> i32 {
    call(f, ())
}

fn main() {
    let b: Box<dyn Fn(&i32) -> i32> = Box::new(|v| *v + 1);
    assert_eq!(b(&1), 2);
    let b1: Box<dyn FnOnce() -> i32> = Box::new(|| 5);
    assert_eq!(b1(), 5);

    let x = 3i32;
    let f = || x;
    let call = Fn::<()>::call;
    assert_eq!(use_fn(call, &f), 3);

    let mut y = 10i32;
    let mut g = || {
        y += 1;
        y
    };
    let call_mut = FnMut::<()>::call_mut;
    assert_eq!(use_fn_mut(call_mut, &mut g), 11);

    let h = || 7;
    let call_once = FnOnce::<()>::call_once;
    assert_eq!(use_fn_once(call_once, h), 7);

    println!("fn shim values ok");
}
"##;

const EXPECTED: &str = "fn shim values ok\n";

#[test]
fn closure_fn_shim_value() {
    let dir = temp_dir("value");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let guest = dir.join("guest.rs");
    std::fs::File::create(&guest)
        .unwrap()
        .write_all(GUEST.as_bytes())
        .unwrap();
    let out = run_driver(&guest, &work, &[]);
    assert_run("default", &out, 0, EXPECTED, "");
    // No MIR-sysroot leg: under a MIR sysroot this guest
    // stops earlier on an unrelated pre-existing gap
    // (`type mismatch in dereference: expected reference,
    // found address-only pointer` in the `Box<dyn Fn>`
    // call), identically with and without this fix, so
    // the leg would pin that gap, not this family.
    let _ = mir_sysroot();
}
