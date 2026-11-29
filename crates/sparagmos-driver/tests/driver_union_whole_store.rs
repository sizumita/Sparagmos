//! Run-mode tests for whole-value stores into union-typed
//! places nested inside other aggregates (Issue #513): a
//! `MaybeUninit` field reached through an `UnsafeCell` inside a
//! struct — the shape a `OnceLock` static's value cell has — is
//! written by a whole-value shaped store (the assignment inside
//! `MaybeUninit::write` through the raw pointer the cell hands
//! out) and read back through the payload descent
//! (`assume_init_ref`, a pointee deref). The store's shape covers
//! the union position exactly, so the store is a whole-value
//! store of that position and must keep the value's own form;
//! splicing its bytes through the byte view instead left the
//! slot in its byte form (`Value::UnionBytes`), which the
//! payload-descent reads cannot denominate, and every program
//! here stopped with a field-projection type mismatch on the
//! base. The byte view's exact-cover decline keyed only on the
//! position type's size, and the type walk loses the position
//! type at a union field (union layouts are not recorded in the
//! field layout tables), so the decline never fired for these
//! positions; it now also keys on the position size the layout
//! walk prices from the field rows.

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


/// Fixture directories this test process created under the
/// system temp directory, removed when the process exits.
/// Tests spawn the driver per case and used to leave every
/// fixture directory behind (#537); the registry keeps the
/// per-test temp_dir shape and sweeps at exit instead.
/// The exit sweep only runs on paths the process itself
/// reaches: a test process killed at a timeout or by the
/// host never runs it, and every fixture directory it had
/// already created then stays behind forever. The first
/// fixture registration therefore also reaps the orphans
/// earlier processes left (see `reap_stale_fixture_dirs`),
/// mirroring the `driver_run` fixture reaper.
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
/// (`sparagmos-driver-uws-{pid}-{tag}`, see `temp_dir`).
const FIXTURE_DIR_PREFIX: &str = "sparagmos-driver-uws-";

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
/// (`sparagmos-driver-uws-{pid}-{tag}`). Only a plain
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
    assert_eq!(pid_of("sparagmos-driver-uws-1-sort"), Some(1));
    assert_eq!(pid_of("sparagmos-driver-uws-4194304-a-b-c"), Some(4194304));
    assert_eq!(pid_of("sparagmos-driver-uws-0-sort"), None);
    assert_eq!(pid_of("sparagmos-driver-uws--1-sort"), None);
    assert_eq!(pid_of("sparagmos-driver-uws-12x-sort"), None);
    assert_eq!(pid_of("sparagmos-driver-uws-99999999999-sort"), None);
    assert_eq!(pid_of("sparagmos-driver-uws-42"), None);
    assert_eq!(pid_of("sparagmos-driver-uws-42-"), None);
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
    const DEAD_PID: u32 = 999_999_999;
    let base = temp_dir("reap-probe");
    let stale = base.join(format!("sparagmos-driver-uws-{DEAD_PID}-stale"));
    let young = base.join(format!("sparagmos-driver-uws-{}-young", DEAD_PID - 1));
    let live = base.join(format!("sparagmos-driver-uws-{}-live", std::process::id()));
    let other = base.join("sparagmos-driver-uws-notapid-stale");
    for fake in [&stale, &young, &live, &other] {
        std::fs::create_dir_all(fake).unwrap();
        std::fs::write(fake.join("marker"), b"x").unwrap();
    }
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

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-uws-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

fn run_ok(tag: &str, src: &str, expected_stdout: &str) {
    let dir = temp_dir(tag);
    let src_path = fixture(&dir, "case.rs", src);
    let out = run_driver(&src_path);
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

const STATIC_CELL_SRC: &str = r#"
use std::cell::UnsafeCell;
use std::mem::MaybeUninit;
struct Cell(UnsafeCell<MaybeUninit<u32>>);
unsafe impl Sync for Cell {}
static CELL: Cell = Cell(UnsafeCell::new(MaybeUninit::uninit()));
fn main() {
    unsafe {
        (*CELL.0.get()).write(42);
        println!("{}", (*CELL.0.get()).assume_init_ref());
        println!("{}", (*CELL.0.get()).assume_init_ref());
    }
}
"#;

#[test]
fn run_mode_union_whole_store_static_nested() {
    run_ok("static-nested", STATIC_CELL_SRC, "42\n42\n");
}

const LOCAL_CELL_SRC: &str = r#"
use std::cell::UnsafeCell;
use std::mem::MaybeUninit;
fn main() {
    let cell = UnsafeCell::new(MaybeUninit::<u32>::uninit());
    unsafe {
        (*cell.get()).write(42);
        println!("{}", (*cell.get()).assume_init_ref());
    }
}
"#;

#[test]
fn run_mode_union_whole_store_local_nested() {
    run_ok("local-nested", LOCAL_CELL_SRC, "42\n");
}

const NEIGHBOUR_SRC: &str = r#"
use std::cell::UnsafeCell;
use std::mem::MaybeUninit;
struct Pair {
    tag: u32,
    cell: UnsafeCell<MaybeUninit<u32>>,
    tail: u16,
}
unsafe impl Sync for Pair {}
static PAIR: Pair = Pair { tag: 7, cell: UnsafeCell::new(MaybeUninit::uninit()), tail: 9 };
fn main() {
    unsafe {
        (*PAIR.cell.get()).write(42);
        println!("tag={} val={} tail={}", PAIR.tag, (*PAIR.cell.get()).assume_init_ref(), PAIR.tail);
    }
}
"#;

#[test]
fn run_mode_union_whole_store_neighbour_fields() {
    run_ok("neighbour", NEIGHBOUR_SRC, "tag=7 val=42 tail=9\n");
}

const DEREF_READ_SRC: &str = r#"
use std::cell::UnsafeCell;
use std::mem::MaybeUninit;
struct Cell(UnsafeCell<MaybeUninit<u32>>);
unsafe impl Sync for Cell {}
static CELL: Cell = Cell(UnsafeCell::new(MaybeUninit::uninit()));
fn main() {
    unsafe {
        (*CELL.0.get()).write(42);
        let v = *(CELL.0.get() as *const u32);
        println!("{}", v);
    }
}
"#;

#[test]
fn run_mode_union_whole_store_deref_read() {
    run_ok("deref-read", DEREF_READ_SRC, "42\n");
}

const WIDE_SRC: &str = r#"
use std::cell::UnsafeCell;
use std::mem::MaybeUninit;
struct Cell(UnsafeCell<MaybeUninit<u64>>);
unsafe impl Sync for Cell {}
static CELL: Cell = Cell(UnsafeCell::new(MaybeUninit::uninit()));
fn main() {
    unsafe {
        (*CELL.0.get()).write(0x1122_3344_5566_7788u64);
        println!("{:x}", (*CELL.0.get()).assume_init_ref());
    }
}
"#;

#[test]
fn run_mode_union_whole_store_wide_payload() {
    run_ok("wide", WIDE_SRC, "1122334455667788\n");
}

const OVERWRITE_SRC: &str = r#"
use std::cell::UnsafeCell;
use std::mem::MaybeUninit;
struct Cell(UnsafeCell<MaybeUninit<u32>>);
unsafe impl Sync for Cell {}
static CELL: Cell = Cell(UnsafeCell::new(MaybeUninit::uninit()));
fn main() {
    unsafe {
        (*CELL.0.get()).write(42);
        (*CELL.0.get()).write(7);
        println!("{}", (*CELL.0.get()).assume_init_ref());
    }
}
"#;

#[test]
fn run_mode_union_whole_store_overwrite() {
    run_ok("overwrite", OVERWRITE_SRC, "7\n");
}

const DEEP_SRC: &str = r#"
use std::cell::UnsafeCell;
use std::mem::MaybeUninit;
struct Inner { cell: UnsafeCell<MaybeUninit<u32>> }
struct Outer { inner: Inner }
unsafe impl Sync for Outer {}
static OUTER: Outer = Outer { inner: Inner { cell: UnsafeCell::new(MaybeUninit::uninit()) } };
fn main() {
    unsafe {
        (*OUTER.inner.cell.get()).write(42);
        println!("{}", (*OUTER.inner.cell.get()).assume_init_ref());
    }
}
"#;

#[test]
fn run_mode_union_whole_store_deep_nesting() {
    run_ok("deep", DEEP_SRC, "42\n");
}
