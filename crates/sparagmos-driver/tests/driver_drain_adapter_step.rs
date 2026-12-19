//! A `vec::Drain` stepped by value through the modelled
//! adapter machine: the front step of the functional
//! state entry (`next_on_state`) for the drain tag.
//!
//! The modelled iterator machine has two front-step
//! entries over an iterator state value: the place-based
//! entry (`iterator_next_state`, behind a reference) and
//! the functional entry (`next_on_state`), which the
//! adapter arms compose with -- a `Take`, `Zip`, `Chain`
//! or sibling adapter steps its inner iterator through
//! the functional entry alone. The drain step itself
//! lives in `drain_next_state`: it reads the element at
//! the inner slice iterator's current pointer in the
//! source vector's storage, marks the slot moved out,
//! and leaves the source length and the tail move to the
//! drain value's own destructor body. The place-based
//! entry and the back-step entry (`next_back_on_state`)
//! both performed that step for the drain tag, but the
//! functional entry had no arm for it, so any adapter
//! composition over a drain stopped with
//! `Iterator::next for std::vec::Drain<..> is not
//! runtime-supported` while the plain shapes (a direct
//! `next`, a `for` loop, `by_ref().for_each(..)`) passed.
//! The functional entry now performs the same
//! `drain_next_state` step, so the guests below -- a
//! drain under a counting adapter, a drain paired with
//! another drain, and a partially consumed drain whose
//! remainder drop is counted -- run end to end, with the
//! remainder dropped exactly once and the tail moved
//! over the hole by the drain's destructor, exactly as
//! natively.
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
        "sparagmos-driver-drain-adapter-step-{}-{tag}",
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

/// A drain consumed through a `Take` adapter: the
/// adapter steps the drain by value through the
/// functional entry, and dropping the exhausted adapter
/// drops the drain, whose destructor removes the whole
/// drained range.
const DRAIN_TAKE_COLLECT_GUEST: &str = r#"fn main() {
    let mut v = vec![1, 2, 3, 4, 5];
    let out: Vec<i32> = v.drain(..).take(2).collect();
    println!("out={out:?} v={v:?}");
}
"#;

const DRAIN_TAKE_COLLECT_STDOUT: &str = "out=[1, 2] v=[]\n";

/// A `Take` over a subrange drain, stopped early: the
/// unyielded remainder of the range is removed and the
/// tail moves over the hole when the drain is dropped.
const DRAIN_TAKE_SUBRANGE_GUEST: &str = r#"fn main() {
    let mut v = vec![1, 2, 3, 4, 5];
    let out: Vec<i32> = v.drain(1..4).take(1).collect();
    println!("out={out:?} v={v:?}");
}
"#;

const DRAIN_TAKE_SUBRANGE_STDOUT: &str = "out=[2] v=[1, 5]\n";

/// Two drains paired by a `Zip`: both sides step by
/// value through the functional entry, and the shorter
/// side ends the pairing.
const DRAIN_ZIP_GUEST: &str = r#"fn main() {
    let mut v = vec![1, 2, 3, 4];
    let mut w = vec![10, 20];
    let mut s = 0;
    for (a, b) in v.drain(..).zip(w.drain(..)) {
        s += a * b;
    }
    println!("s={s} v={v:?} w={w:?}");
}
"#;

const DRAIN_ZIP_STDOUT: &str = "s=50 v=[] w=[]\n";

/// A partially consumed drain over drop-counted
/// elements, stepped through a `Take` by hand and then
/// dropped: the yielded element, the unyielded remainder
/// and the surviving vector elements are each dropped
/// exactly once, and the vector keeps exactly the
/// elements outside the drained range.
const DRAIN_TAKE_DROP_COUNT_GUEST: &str = r#"use std::sync::atomic::{AtomicUsize, Ordering};
static DROPS: AtomicUsize = AtomicUsize::new(0);
struct C(i32);
impl Drop for C {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::SeqCst);
    }
}
fn main() {
    let mut v: Vec<C> = (0..6).map(C).collect();
    {
        let mut d = v.drain(1..5).take(2);
        let a = d.next().map(|c| c.0);
        println!("a={a:?}");
        drop(d);
    }
    println!("after drain drops={} vlen={}", DROPS.load(Ordering::SeqCst), v.len());
    drop(v);
    println!("final drops={}", DROPS.load(Ordering::SeqCst));
}
"#;

const DRAIN_TAKE_DROP_COUNT_STDOUT: &str =
    "a=Some(1)\nafter drain drops=4 vlen=2\nfinal drops=6\n";

/// The control shape that already passed before the
/// functional entry gained the drain arm: a drain under
/// a `Map`, whose steps the place-based machinery serves.
const DRAIN_MAP_COLLECT_GUEST: &str = r#"fn main() {
    let mut v = vec![1, 2, 3, 4, 5];
    let out: Vec<i32> = v.drain(1..4).map(|x| x * 10).collect();
    println!("out={out:?} v={v:?}");
}
"#;

const DRAIN_MAP_COLLECT_STDOUT: &str = "out=[20, 30, 40] v=[1, 5]\n";

#[test]
fn drain_take_collect_in_both_configurations() {
    assert_default_run(
        "drain-take-collect",
        DRAIN_TAKE_COLLECT_GUEST,
        0,
        DRAIN_TAKE_COLLECT_STDOUT,
        "",
    );
    assert_mir_run(
        "drain-take-collect",
        DRAIN_TAKE_COLLECT_GUEST,
        0,
        DRAIN_TAKE_COLLECT_STDOUT,
        "",
    );
}

#[test]
fn drain_take_subrange_in_both_configurations() {
    assert_default_run(
        "drain-take-subrange",
        DRAIN_TAKE_SUBRANGE_GUEST,
        0,
        DRAIN_TAKE_SUBRANGE_STDOUT,
        "",
    );
    assert_mir_run(
        "drain-take-subrange",
        DRAIN_TAKE_SUBRANGE_GUEST,
        0,
        DRAIN_TAKE_SUBRANGE_STDOUT,
        "",
    );
}

#[test]
fn drain_zip_in_both_configurations() {
    assert_default_run("drain-zip", DRAIN_ZIP_GUEST, 0, DRAIN_ZIP_STDOUT, "");
    assert_mir_run("drain-zip", DRAIN_ZIP_GUEST, 0, DRAIN_ZIP_STDOUT, "");
}

#[test]
fn drain_take_drop_count_in_both_configurations() {
    assert_default_run(
        "drain-take-drop-count",
        DRAIN_TAKE_DROP_COUNT_GUEST,
        0,
        DRAIN_TAKE_DROP_COUNT_STDOUT,
        "",
    );
    assert_mir_run(
        "drain-take-drop-count",
        DRAIN_TAKE_DROP_COUNT_GUEST,
        0,
        DRAIN_TAKE_DROP_COUNT_STDOUT,
        "",
    );
}

#[test]
fn drain_map_collect_control_in_both_configurations() {
    assert_default_run(
        "drain-map-collect",
        DRAIN_MAP_COLLECT_GUEST,
        0,
        DRAIN_MAP_COLLECT_STDOUT,
        "",
    );
    assert_mir_run(
        "drain-map-collect",
        DRAIN_MAP_COLLECT_GUEST,
        0,
        DRAIN_MAP_COLLECT_STDOUT,
        "",
    );
}
