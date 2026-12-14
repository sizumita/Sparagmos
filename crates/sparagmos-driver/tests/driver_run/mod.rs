//! Run-mode smoke tests: build small fixture programs in a temp dir,
//! execute them with `sparagmos-driver run`, and check the exit-code
//! contract (0 = normal termination, 101 = guest panic, 2 = could
//! not convert/execute, with the reason on stderr). The test only
//! spawns the binary; the driver itself must have been built with
//! the pinned 1.100.0 toolchain (see the crate README).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
mod alloc_error;
mod asm_intrinsics;
mod aux_crates;
mod black_box_fabs;
mod cargo_shim;
mod closures_coroutines;
mod collections;
mod constants;
mod coverage;
mod debug_mode;
mod deref_patterns;
mod drop_box;
mod dst_size_of_val;
mod dyn_vtable;
mod env_values;
mod extern_types;
mod feature_detect;
mod ffi;
mod foreign_decls;
mod fmt_body_place;
mod fs_paths;
mod generics;
mod global_asm;
mod heap_align;
mod huge_stacks;
mod io;
mod libtest;
mod mono;
mod net;
mod numerics;
mod panic_unwind;
mod pointers;
mod premain_ctors;
mod process;
mod random;
mod range_contains;
mod real_ffi;
mod run_basics;
mod rustdoc_path;
mod stack_overflow;
mod static_align;
mod string_mutators;
mod strings;
mod summary_mode;
mod sort;
mod sync;
mod tail_calls;
mod tool_interception;
mod simd_displaced;
mod simd_shuffle_const_generic;
mod simd_value_form;
mod transmute;
mod validity_assert;
mod vec_slice;

/// Fixture directories this test process created under the
/// system temp directory, removed when the process exits.
/// Tests spawn the driver per case and used to leave every
/// fixture directory behind (#537); the registry keeps the
/// per-test `temp_dir` shape and sweeps at exit instead.
/// The exit sweep only runs on paths the process itself
/// reaches: a test process killed at a timeout or by the
/// host never runs it, and every fixture directory it had
/// already created then stays behind forever -- on the dev
/// host 8 killed processes accounted for 10,346 orphaned
/// `sparagmos-driver-run-*` directories. The first fixture
/// registration therefore also reaps the orphans earlier
/// processes left (see `reap_stale_fixture_dirs`).
static SCRATCH_DIRS: std::sync::Mutex<Vec<std::path::PathBuf>> =
    std::sync::Mutex::new(Vec::new());

fn register_scratch_dir(dir: &std::path::Path) {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        reap_stale_fixture_dirs();
        unsafe {
            let _ = libc::atexit(remove_scratch_dirs);
        }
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

/// The prefix of this test binary's fixture directory names
/// in the system temp directory; the next segment is the
/// creating process's pid and the rest is the per-test tag
/// (`sparagmos-driver-run-{pid}-{tag}`, see `temp_dir`).
const FIXTURE_DIR_PREFIX: &str = "sparagmos-driver-run-";

/// How long a fixture directory must go unmodified before
/// the orphan reaper (see `reap_stale_fixture_dirs`) may
/// remove it. The creator's death is the primary signal;
/// the age margin covers pid recycling and a killed
/// process's children briefly writing into its fixture
/// dirs. One hour is far beyond any single test run's
/// lifetime. The driver's own scratch reaper uses the same
/// margin for the same reason (see `reap_stale_scratch` in
/// the driver binary).
const FIXTURE_REAP_MIN_AGE: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// Parse the creator pid out of a fixture directory name
/// (`sparagmos-driver-run-{pid}-{tag}`). Only a plain
/// positive `pid_t` followed by a `-` and a tag is accepted:
/// pid 0 and negative values are process-group addresses
/// to `kill`, never a creator, and a name without the tag
/// segment is not one this binary produced.
fn fixture_dir_pid(file_name: &std::ffi::OsStr) -> Option<u32> {
    let name = file_name.to_str()?;
    let rest = name.strip_prefix(FIXTURE_DIR_PREFIX)?;
    let (pid_part, tag) = rest.split_once('-')?;
    if pid_part.is_empty() || tag.is_empty() || !pid_part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let pid: u32 = pid_part.parse().ok()?;
    if pid == 0 || pid > i32::MAX as u32 {
        return None;
    }
    Some(pid)
}

/// Whether a process with `pid` currently exists. Signal 0
/// performs the existence check without delivering a
/// signal; EPERM means the process exists but is owned by
/// another user, which is still alive for the reaper's
/// purpose. On platforms without signals the answer is
/// conservatively "alive": the reaper then removes nothing
/// there. Mirrors the driver binary's probe of the same
/// name.
fn fixture_process_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

/// Whether the orphan reaper may remove a fixture
/// directory: its creator is another process, that process
/// is gone, and the directory has been unmodified for at
/// least `FIXTURE_REAP_MIN_AGE` (see there).
fn fixture_dir_reapable(pid: u32, own_pid: u32, alive: bool, age: std::time::Duration) -> bool {
    pid != own_pid && !alive && age >= FIXTURE_REAP_MIN_AGE
}

/// Remove fixture directories under `base` whose creating
/// test process is gone (see `fixture_dir_reapable`). The
/// exit-time sweep in `remove_scratch_dirs` cannot cover
/// them: it never runs when the test process is killed.
/// Best-effort throughout: a directory a concurrent reaper
/// already removed, or one that cannot be read, is not an
/// error.
fn reap_stale_fixture_dirs_in(base: &Path) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    let own_pid = std::process::id();
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let Some(pid) = fixture_dir_pid(&entry.file_name()) else {
            continue;
        };
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_dir() {
            continue;
        }
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        let age = now.duration_since(modified).unwrap_or_default();
        if fixture_dir_reapable(pid, own_pid, fixture_process_alive(pid), age) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Reap orphaned fixture directories from the system temp
/// directory (see `reap_stale_fixture_dirs_in`). Runs once
/// per test process, at the first fixture registration:
/// test runs are frequent, so the sweep keeps up with the
/// orphans killed runs leave behind.
fn reap_stale_fixture_dirs() {
    reap_stale_fixture_dirs_in(&std::env::temp_dir());
}

#[test]
fn fixture_dir_names_parse_only_plain_creator_pids() {
    let pid_of = |n: &str| fixture_dir_pid(std::ffi::OsStr::new(n));
    assert_eq!(pid_of("sparagmos-driver-run-1-sort"), Some(1));
    assert_eq!(pid_of("sparagmos-driver-run-4194304-a-b-c"), Some(4194304));
    assert_eq!(pid_of("sparagmos-driver-run-0-sort"), None);
    assert_eq!(pid_of("sparagmos-driver-run--1-sort"), None);
    assert_eq!(pid_of("sparagmos-driver-run-12x-sort"), None);
    assert_eq!(pid_of("sparagmos-driver-run-99999999999-sort"), None);
    assert_eq!(pid_of("sparagmos-driver-run-42"), None);
    assert_eq!(pid_of("sparagmos-driver-run-42-"), None);
    assert_eq!(pid_of("sparagmos-driver-out-42-sort"), None);
    assert!(fixture_dir_reapable(7, 42, false, FIXTURE_REAP_MIN_AGE));
    assert!(!fixture_dir_reapable(42, 42, false, FIXTURE_REAP_MIN_AGE));
    assert!(!fixture_dir_reapable(7, 42, true, FIXTURE_REAP_MIN_AGE));
    assert!(!fixture_dir_reapable(
        7,
        42,
        false,
        FIXTURE_REAP_MIN_AGE - std::time::Duration::from_secs(1)
    ));
}

#[test]
fn stale_fixture_dirs_from_dead_processes_are_reaped() {
    // Pids above every kernel's pid cap (Linux: 2^22, macOS:
    // below 100_000) cannot belong to a live process.
    const DEAD_PID: u32 = 999_999_999;
    let base = temp_dir("reap-probe");
    let stale = base.join(format!("sparagmos-driver-run-{DEAD_PID}-stale"));
    let young = base.join(format!("sparagmos-driver-run-{}-young", DEAD_PID - 1));
    let live = base.join(format!("sparagmos-driver-run-{}-live", std::process::id()));
    let other = base.join("sparagmos-driver-run-notapid-stale");
    for fake in [&stale, &young, &live, &other] {
        std::fs::create_dir_all(fake).unwrap();
        std::fs::write(fake.join("marker"), b"x").unwrap();
    }
    // Age the stale, live and non-matching dirs past the
    // reaper's margin; the young one keeps fresh timestamps.
    let long_ago = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        - 2 * 60 * 60) as libc::time_t;
    for aged in [&stale, &live, &other] {
        let c_path = std::ffi::CString::new(aged.to_str().unwrap()).unwrap();
        let times = libc::utimbuf {
            actime: long_ago,
            modtime: long_ago,
        };
        assert_eq!(unsafe { libc::utime(c_path.as_ptr(), &times) }, 0);
    }
    reap_stale_fixture_dirs_in(&base);
    assert!(!stale.exists(), "dead creator + old: reaped");
    assert!(young.exists(), "dead creator but young: kept");
    assert!(live.exists(), "live creator: kept");
    assert!(other.exists(), "not a fixture dir name: kept");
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
        .output()
        .expect("failed to run sparagmos-driver")
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("sparagmos-driver-run-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

const TAIL_CALL_SRC: &str = r#"
#![allow(incomplete_features)]
#![feature(explicit_tail_calls)]
fn countdown(n: u32) -> u32 {
    if n == 0 { 0 } else { become countdown(n - 1) }
}
fn main() { let _ = countdown(3); }
"#;

fn run_driver_with_aux(src: &Path, aux: &[(&str, &Path)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"));
    cmd.arg("run").arg(src);
    for (name, path) in aux {
        cmd.arg("--aux").arg(format!("{}={}", name, path.display()));
    }
    cmd.output().expect("failed to run sparagmos-driver")
}

fn run_driver_with_aux_specs(
    src: &Path,
    edition: Option<&str>,
    specs: &[String],
) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"));
    cmd.arg("run").arg(src);
    if let Some(ed) = edition {
        cmd.arg("--edition").arg(ed);
    }
    for spec in specs {
        cmd.arg("--aux").arg(spec);
    }
    cmd.output().expect("failed to run sparagmos-driver")
}

fn aux_spec(name: &str, path: &Path, attrs: &str) -> String {
    format!("{}={}{}", name, path.display(), attrs)
}

// ----- closures (Lane AU) ----------------------------------------------------

fn summarize_driver(src: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg(src)
        .output()
        .expect("failed to run sparagmos-driver")
}

const CLOSURE_GENERIC_CONTEXT_SRC: &str = r#"
fn wrap<T: Copy>(v: T) -> T {
    let id = |x: T| x;
    id(v)
}
fn main() { println!("{}", wrap::<i32>(7)); }
"#;

const DYN_DEFAULT_SRC: &str = r#"
trait Foo {
    fn a(&self) -> i32 { 100 }
    fn b(&self) -> i32 { self.a() + 1 }
}
impl Foo for i32 {}
trait Greeter {
    fn name(&self) -> i32;
    fn greet(&self) -> i32 { self.name() + 1 }
}
struct S;
impl Greeter for S {
    fn name(&self) -> i32 { 41 }
}
fn main() {
    let f: &dyn Foo = &1i32;
    assert_eq!(f.a(), 100);
    assert_eq!(f.b(), 101);
    let g: Box<dyn Foo> = Box::new(2i32);
    assert_eq!(g.a(), 100);
    assert_eq!(g.b(), 101);
    let h: &dyn Greeter = &S;
    assert_eq!(h.greet(), 42);
    let h2: Box<dyn Greeter> = Box::new(S);
    assert_eq!(h2.greet(), 42);
    println!("dyn-default ok");
}
"#;

// ----- anonymous constants (Lane BW) -----

const ANON_CONST_GENERIC_SRC: &str = r#"
fn f<T>(x: T) -> usize {
    let a = [0u32; 1 + 2];
    a.len() + std::mem::size_of::<T>()
}
fn main() {
    println!("{}", f::<u8>(0));
}
"#;

// ----- external-demand instances (Lane BX) -----

const EXTERNAL_DEMAND_SRC: &str = r#"
struct RepeatN<T> { v: T, n: usize }
impl<T: Copy> Iterator for RepeatN<T> {
    type Item = T;
    fn next(&mut self) -> Option<T> {
        if self.n == 0 { None } else { self.n -= 1; Some(self.v) }
    }
}

struct Total(i32);
impl std::iter::Sum<i32> for Total {
    fn sum<I: Iterator<Item = i32>>(mut iter: I) -> Self {
        let mut acc = 0i32;
        while let Some(x) = iter.next() {
            acc += x;
        }
        Total(acc)
    }
}

fn unused<T>(x: T) -> T { x }

fn main() {
    let t: Total = RepeatN { v: 7i32, n: 3 }.sum();
    println!("{}", t.0);
}
"#;

// ----- generic constructors (Lane CF) -----
//
// A generic tuple-struct / tuple-variant constructor has no
// monomorphic instance as an item. Its direct uses are aggregate
// rvalues in the callers, so nothing is left unconverted; used as
// a value, the instance its FnDef constant demands is converted
// (the synthetic one-block body that aggregates the fields) and
// the call through the value runs it.

const CTOR_VALUE_SRC: &str = r#"
struct Pair<T>(T, i32);
fn main() {
    let f = Pair;
    let p = f(3, 4);
    println!("{}", p.0 + p.1);
}
"#;

fn run_ok(tag: &str, src: &str, expected_stdout: &str) {
    let dir = temp_dir(tag);
    let src_path = fixture(&dir, "case.rs", src);
    let out = run_driver(&src_path);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "catch_unwind case {tag} must run to completion; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected_stdout,
        "catch_unwind case {tag} stdout mismatch; stderr={stderr}"
    );
}

fn run_driver_extra(src: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .args(extra)
        .output()
        .expect("failed to run sparagmos-driver")
}

// ---------------------------------------------------------------------
// Async execution base (Lane JF, Issue #167): the modelled waker
// machinery - RawWaker vtable function-pointer calls, `Arc::from_raw`
// reconstruction, waker drop through the vtable, and `Future::poll`
// dispatch, static and through a `dyn` receiver.

fn run_ok_edition(tag: &str, src: &str, expected_stdout: &str) {
    let dir = temp_dir(tag);
    let src_path = fixture(&dir, "case.rs", src);
    let out = run_driver_extra(&src_path, &["--edition", "2021"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "case {tag} must run to completion; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected_stdout,
        "case {tag} stdout mismatch; stderr={stderr}"
    );
}

const DYN_CONST_DISPATCH_SRC: &str = r#"
trait Sub { fn x(&self) -> u32; }
struct NoSub;
impl Sub for NoSub { fn x(&self) -> u32 { 7 } }
static NO_SUB: NoSub = NoSub;
enum Kind { Global(&'static (dyn Sub + Send + Sync)), Other }
struct Dispatch { subscriber: Kind }
static mut GLOBAL_DISPATCH: Dispatch = Dispatch { subscriber: Kind::Global(&NO_SUB) };
fn get_global() -> &'static Dispatch { unsafe { &*std::ptr::addr_of!(GLOBAL_DISPATCH) } }
fn main() {
    match &get_global().subscriber {
        Kind::Global(s) => println!("x={}", s.x()),
        Kind::Other => println!("other"),
    }
}
"#;
