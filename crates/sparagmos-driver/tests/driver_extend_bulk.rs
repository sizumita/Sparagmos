//! The `Vec::extend` size-hint bulk path executing
//! std's real bodies under the MIR sysroot, and the
//! drop of a callable a modelled consumer takes by value.
//!
//! `extend` over a trusted-length source runs
//! `extend_trusted`: it reserves, writes the items
//! through raw pointers inside a `for_each` closure, and
//! commits the vector's new length only through the
//! `Drop` of the `SetLenOnDrop` guard the closure
//! captures (`*len = local_len`). The modelled `for_each`
//! therefore owes the closure a drop when it finishes
//! with it, on the normal path and on unwinding alike:
//! without it the writes landed but the length never
//! moved, so every bulk extend (array, range, byte,
//! copied / cloned, map sources, and the fill of a
//! whole-tail `String::replace_range`, which extends
//! through the same path) silently appended nothing
//! under the MIR configuration.
//!
//! Two pieces account for that drop:
//!
//! - Conversion attaches the callable type's drop glue
//!   to the modelled-consumer call (`fold`, `for_each`,
//!   `try_fold`, `String::retain`), and the consumer
//!   drops the callable's final state -- read back from
//!   its argument place, where the calls' mutations of
//!   the captures live -- when it is done with it. A
//!   destructor that panics while the consumer is
//!   already unwinding is reported as an abort, the
//!   guest's own double-panic rule.
//! - The driver's drop scan treats a modelled consumer's
//!   by-value callable argument as a drop candidate, the
//!   same treatment the consumed iterator already had:
//!   no collected body drops the closure (it is moved
//!   into the consumer), so the destructor bodies its
//!   capture tree needs -- the foreign `SetLenOnDrop`
//!   above all -- are demanded only through this root.
//!
//! The `VecSpecExtend` and `VecFromIterNested` claims
//! stay: measured for retirement in this lane, the real
//! `SpecExtend` body for a `vec::IntoIter` source reads
//! the iterator's fields from the modelled state form,
//! which does not carry them initialised (the body
//! stops at an uninitialised field read), and the
//! nested collect's drain steps over elements whose
//! stored form is the subject of the aggregate-element
//! remainder recorded on Issue #1163. The extend guests
//! below therefore pin the `vec::IntoIter` source
//! through the claim that still serves it, and every
//! other source through the real bodies.
//!
//! The MIR sysroot is a host artifact, not a repo one:
//! the tests locate it through `SPARAGMOS_MIR_SYSROOT`,
//! falling back to `~/sysroot-mir-1.100.0-rel`, and skip
//! when it is absent (CI has none, and its behaviour
//! must stay the default one). The default-configuration
//! tests need no sysroot and always run.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// Fixture directories this test process created under
/// the system temp directory, removed when the process
/// exits.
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

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-extend-bulk-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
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

fn run_driver(src: &Path, extra: &[&str], stdin_bytes: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .args(extra)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to run sparagmos-driver");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(stdin_bytes)
        .unwrap();
    drop(child.stdin.take());
    child.wait_with_output().expect("failed to run sparagmos-driver")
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

/// Run `src` in the default configuration and require
/// the exact exit code and stream contents.
fn assert_default_run(tag: &str, src: &str, code: i32, stdout: &str, stderr: &str) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_run(tag, &out, code, stdout, stderr);
}

/// Run `src` under the MIR sysroot and require the exact
/// exit code and stream contents. Skips (returns) when
/// the host has no MIR sysroot.
fn assert_mir_run(tag: &str, src: &str, code: i32, stdout: &str, stderr: &str) {
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
        &[],
    );
    assert_run(tag, &out, code, stdout, stderr);
}

/// Extend from every source shape: the trusted-length
/// bulk path (array, range, byte, copied / cloned, map),
/// the per-item path (filter), the claimed
/// `vec::IntoIter` source, and `String`'s char extends.
const EXTEND_SOURCES_GUEST: &str = r#"fn main() {
    let mut a = vec![1];
    a.extend([2, 3]);
    println!("array: {a:?}");
    let mut b = vec![1];
    b.extend(2..5);
    println!("range: {b:?}");
    let mut c = vec![1u8];
    c.extend(b"ab".iter().copied());
    println!("bytes: {c:?}");
    let src = [2, 3];
    let mut d = vec![1];
    d.extend(src.iter().copied());
    println!("copied: {d:?}");
    let mut e = vec![1];
    e.extend(src.iter().cloned());
    println!("cloned: {e:?}");
    let mut f = vec![1];
    f.extend([2, 3].iter().map(|x| x * 10));
    println!("map: {f:?}");
    let mut g = vec![1];
    g.extend([2, 3, 4, 5].iter().filter(|x| *x % 2 == 0));
    println!("filter: {g:?}");
    let mut h = vec![1];
    h.extend(vec![2, 3, 4].into_iter());
    println!("intoiter: {h:?}");
    let mut s = String::from("ab");
    s.extend("cd".chars());
    println!("chars: {s}");
    let mut t = String::from("x");
    t.extend(['y', 'z']);
    println!("char-array: {t}");
}
"#;

const EXTEND_SOURCES_STDOUT: &str = "array: [1, 2, 3]\nrange: [1, 2, 3, 4]\nbytes: [1, 97, 98]\ncopied: [1, 2, 3]\ncloned: [1, 2, 3]\nmap: [1, 20, 30]\nfilter: [1, 2, 4]\nintoiter: [1, 2, 3, 4]\nchars: abcd\nchar-array: xyz\n";

/// The `SetLenOnDrop` shape in miniature: a guard whose
/// destructor alone commits the length a `for_each`
/// closure was built to produce. The length reads 4
/// only when the modelled consumer dropped the closure.
const EXTEND_TRUSTED_GUARD_GUEST: &str = r#"use std::cell::Cell;
use std::rc::Rc;

struct SetLen<'a> {
    len: &'a Cell<usize>,
    local: usize,
}
impl Drop for SetLen<'_> {
    fn drop(&mut self) {
        self.len.set(self.local);
    }
}

fn main() {
    let len = Cell::new(1usize);
    let data = Rc::new(Cell::new(0u64));
    let d2 = data.clone();
    let guard = SetLen { len: &len, local: 4 };
    [10u64, 20, 30].iter().for_each(move |x| {
        let _ = &guard;
        d2.set(d2.get() + x);
    });
    println!("len={} sum={}", len.get(), data.get());
}
"#;

const EXTEND_TRUSTED_GUARD_STDOUT: &str = "len=4 sum=60\n";

/// A guard-capturing callable handed to each modelled
/// consumer: every bit is set only when that consumer
/// dropped the callable it took, including the
/// `try_fold` that exits early.
const CALLABLE_DROPS_GUEST: &str = r#"use std::cell::Cell;
use std::rc::Rc;

struct Guard {
    log: Rc<Cell<u32>>,
    bit: u32,
}
impl Drop for Guard {
    fn drop(&mut self) {
        self.log.set(self.log.get() | self.bit);
    }
}

fn main() {
    let log = Rc::new(Cell::new(0u32));
    let g = Guard { log: log.clone(), bit: 1 };
    [1, 2, 3].iter().for_each(move |_| {
        let _ = &g;
    });
    println!("after for_each: {}", log.get());
    let g = Guard { log: log.clone(), bit: 2 };
    let sum = [1, 2, 3].iter().fold(0, move |acc, x| {
        let _ = &g;
        acc + x
    });
    println!("fold sum={} log={}", sum, log.get());
    let g = Guard { log: log.clone(), bit: 4 };
    let r: Result<i32, ()> = [1, 2, 3].iter().try_fold(0, move |acc, x| {
        let _ = &g;
        Ok(acc + x)
    });
    println!("try_fold r={:?} log={}", r, log.get());
    let g = Guard { log: log.clone(), bit: 8 };
    let r: Result<i32, ()> = [1, 2, 3].iter().try_fold(0, move |acc, x| {
        let _ = &g;
        if *x == 2 { Err(()) } else { Ok(acc + x) }
    });
    println!("try_fold early r={:?} log={}", r, log.get());
}
"#;

const CALLABLE_DROPS_STDOUT: &str = "after for_each: 1\nfold sum=6 log=3\ntry_fold r=Ok(6) log=7\ntry_fold early r=Err(()) log=15\n";

/// The callable drop on the unwinding path: the
/// closure panics mid-iteration, and its guard's
/// destructor still runs as the consumer unwinds.
const CALLABLE_DROP_ON_UNWIND_GUEST: &str = r#"use std::cell::Cell;
use std::rc::Rc;

struct Guard {
    log: Rc<Cell<u32>>,
    bit: u32,
}
impl Drop for Guard {
    fn drop(&mut self) {
        self.log.set(self.log.get() | self.bit);
    }
}

fn main() {
    let log = Rc::new(Cell::new(0u32));
    let g = Guard { log: log.clone(), bit: 1 };
    let log2 = log.clone();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        [1, 2, 3].iter().for_each(move |x| {
            let _ = &g;
            if *x == 2 {
                panic!("boom");
            }
        });
    }));
    println!("caught={} log={}", result.is_err(), log2.get());
}
"#;

const CALLABLE_DROP_ON_UNWIND_STDOUT: &str = "caught=true log=1\n";

/// `String::retain`'s predicate is a by-value callable
/// of the modelled consumer too. This guest pins the
/// default configuration: under the MIR sysroot the
/// retired claim hands the call to std's real `retain`
/// body, whose execution stops on an unrelated
/// assignment mismatch recorded on Issue #1163, so the
/// modelled path has no MIR run to pin here.
const RETAIN_DROP_GUEST: &str = r#"use std::cell::Cell;
use std::rc::Rc;

struct Guard {
    log: Rc<Cell<u32>>,
    bit: u32,
}
impl Drop for Guard {
    fn drop(&mut self) {
        self.log.set(self.log.get() | self.bit);
    }
}

fn main() {
    let log = Rc::new(Cell::new(0u32));
    let g = Guard { log: log.clone(), bit: 16 };
    let mut s = String::from("a1b2c3");
    s.retain(move |c| {
        let _ = &g;
        c.is_alphabetic()
    });
    println!("retain s={} log={}", s, log.get());
}
"#;

const RETAIN_DROP_STDOUT: &str = "retain s=abc log=16\n";

#[test]
fn extend_sources_in_both_configurations() {
    assert_default_run(
        "extend-sources",
        EXTEND_SOURCES_GUEST,
        0,
        EXTEND_SOURCES_STDOUT,
        "",
    );
    assert_mir_run(
        "extend-sources",
        EXTEND_SOURCES_GUEST,
        0,
        EXTEND_SOURCES_STDOUT,
        "",
    );
}

#[test]
fn extend_trusted_guard_in_both_configurations() {
    assert_default_run(
        "extend-trusted-guard",
        EXTEND_TRUSTED_GUARD_GUEST,
        0,
        EXTEND_TRUSTED_GUARD_STDOUT,
        "",
    );
    assert_mir_run(
        "extend-trusted-guard",
        EXTEND_TRUSTED_GUARD_GUEST,
        0,
        EXTEND_TRUSTED_GUARD_STDOUT,
        "",
    );
}

#[test]
fn callable_drops_in_both_configurations() {
    assert_default_run(
        "callable-drops",
        CALLABLE_DROPS_GUEST,
        0,
        CALLABLE_DROPS_STDOUT,
        "",
    );
    assert_mir_run(
        "callable-drops",
        CALLABLE_DROPS_GUEST,
        0,
        CALLABLE_DROPS_STDOUT,
        "",
    );
}

#[test]
fn callable_drop_on_unwind_in_both_configurations() {
    // The panic report names the guest by its full path,
    // so this guest's stderr is built from the fixture
    // path instead of a constant.
    let dir = temp_dir("callable-drop-on-unwind");
    let guest = fixture(&dir, "guest.rs", CALLABLE_DROP_ON_UNWIND_GUEST);
    let stderr = format!(
        "\nthread 'main' (1) panicked at {}:22:17:\nboom\nnote: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n",
        guest.display()
    );
    let out = run_driver(&guest, &[], &[]);
    assert_run(
        "callable-drop-on-unwind",
        &out,
        0,
        CALLABLE_DROP_ON_UNWIND_STDOUT,
        &stderr,
    );
    if let Some(sysroot) = mir_sysroot() {
        let out = run_driver(
            &guest,
            &["--mir-sysroot", sysroot.to_str().unwrap()],
            &[],
        );
        assert_run(
            "callable-drop-on-unwind",
            &out,
            0,
            CALLABLE_DROP_ON_UNWIND_STDOUT,
            &stderr,
        );
    }
}

#[test]
fn retain_callable_drop_in_default_configuration() {
    assert_default_run(
        "retain-drop",
        RETAIN_DROP_GUEST,
        0,
        RETAIN_DROP_STDOUT,
        "",
    );
}
