//! Run-mode tests for a rewritten return address (Issue
//! #513): the remainder of `tests/ui/abi/stack-protector.rs`
//! after the past-end writes themselves landed in the frame
//! (the `driver_stack_past_end` family). A fill that walks a
//! raw pointer up the stack writing one function address
//! overwrites the saved return address among the slots it
//! crosses, so the vulnerable function's return goes to that
//! function instead of its caller. With a stack protector
//! the canary beside the return address is overwritten too,
//! and its check fires first: glibc's stack-smashing report
//! on the guest's stderr and an abort. On the base tree
//! every program here returns normally from the vulnerable
//! function (the guest's own `TEST BUG` panic in the first
//! two cases).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn fixture(dir: &Path, name: &str, src: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, src).unwrap();
    path
}

fn run_driver(src: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .output()
        .expect("failed to run sparagmos-driver")
}

fn run_driver_ssp(src: &Path) -> Output {
    // The `-Z` flag the ssp revision compiles with needs the
    // bootstrap opt-in the pinned toolchain's own test
    // harness runs under.
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg("--rustc-arg")
        .arg("-Z")
        .arg("--rustc-arg")
        .arg("stack-protector=all")
        .arg(src)
        .env("RUSTC_BOOTSTRAP", "1")
        .output()
        .expect("failed to run sparagmos-driver")
}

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

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-sra-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

/// The stack-protector shape, in miniature: a separate
/// function's fill writes the address of `malicious` twenty
/// times through a `*mut usize` aimed at one `usize` local
/// of `vulnerable`. `main` is the child configuration of
/// the ui test: if `vulnerable` returns, the smash failed.
const SMASH: &str = r#"
#[inline(never)]
fn malicious() {
    println!("pwned!");
    std::process::exit(0);
}

#[inline(never)]
unsafe fn fill(addr: *mut usize, val: usize, count: usize) {
    let mut addr = addr;
    for _ in 0..count {
        *addr = val;
        addr = addr.add(1);
    }
}

#[inline(never)]
fn vulnerable() {
    let mut x = 5usize;
    let stackaddr = &mut x as *mut usize;
    let bad_code_ptr = malicious as usize;
    unsafe {
        fill(stackaddr, bad_code_ptr, 20);
    }
    std::hint::black_box(stackaddr);
}

fn main() {
    vulnerable();
    panic!("TEST BUG: stack smash unsuccessful");
}
"#;

// Without a protector the return goes to the rewritten
// address: `malicious` runs, prints, and exits 0; the
// caller's `TEST BUG` panic never happens.
#[test]
fn run_mode_smashed_return_address_takes_the_return() {
    let dir = temp_dir("hijack");
    let src = fixture(&dir, "case.rs", SMASH);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "the hijacked run must exit through malicious; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "pwned!\n",
        "stdout mismatch; stderr={stderr}"
    );
}

// With a stack protector the canary check fires before the
// return: the guest's stderr carries glibc's report and the
// run aborts (the driver's crash code, 128 + SIGABRT).
#[test]
fn run_mode_smashed_return_address_under_stack_protector_aborts() {
    let dir = temp_dir("ssp");
    let src = fixture(&dir, "case.rs", SMASH);
    let out = run_driver_ssp(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(134),
        "the protected run must abort; stderr={stderr}"
    );
    assert!(
        stderr.contains("stack smashing detected"),
        "the guest stderr must carry the stack-smashing report; stderr={stderr}"
    );
    assert!(
        out.stdout.is_empty(),
        "malicious must not run under the protector; stdout={}",
        String::from_utf8_lossy(&out.stdout)
    );
}

// A repeated past-end value that is not a function address
// is not a return address: the function returns normally
// and the caller carries on.
#[test]
fn run_mode_repeated_plain_value_past_end_returns_normally() {
    let dir = temp_dir("plain");
    let src = fixture(
        &dir,
        "case.rs",
        r#"
#[inline(never)]
unsafe fn fill(addr: *mut usize, val: usize, count: usize) {
    let mut addr = addr;
    for _ in 0..count {
        *addr = val;
        addr = addr.add(1);
    }
}

#[inline(never)]
fn vulnerable() -> usize {
    let mut x = 5usize;
    let stackaddr = &mut x as *mut usize;
    unsafe {
        fill(stackaddr, 0x2a, 20);
    }
    std::hint::black_box(stackaddr);
    x
}

fn main() {
    println!("{}", vulnerable());
}
"#,
    );
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "a plain repeated value must return normally; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "42\n",
        "stdout mismatch; stderr={stderr}"
    );
}

// A single past-end window holding a function address is
// not the fill pattern that rewrites a return address: the
// function returns normally.
#[test]
fn run_mode_single_past_end_fn_ptr_window_returns_normally() {
    let dir = temp_dir("single");
    let src = fixture(
        &dir,
        "case.rs",
        r#"
#[inline(never)]
fn malicious() {
    println!("pwned!");
    std::process::exit(0);
}

#[inline(never)]
unsafe fn fill(addr: *mut usize, val: usize, count: usize) {
    let mut addr = addr;
    for _ in 0..count {
        *addr = val;
        addr = addr.add(1);
    }
}

#[inline(never)]
fn vulnerable() {
    let mut x = 5usize;
    let stackaddr = &mut x as *mut usize;
    let bad_code_ptr = malicious as usize;
    unsafe {
        fill(stackaddr, bad_code_ptr, 2);
    }
    std::hint::black_box(stackaddr);
}

fn main() {
    vulnerable();
    println!("returned");
}
"#,
    );
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "a single past-end window must return normally; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "returned\n",
        "stdout mismatch; stderr={stderr}"
    );
}
