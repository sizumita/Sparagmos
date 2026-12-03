//! The reference-counted handles (`Rc`, `Arc`, `Weak`)
//! executing std's real bodies under the MIR sysroot,
//! raw-pointer round trips included.
//!
//! The claim retirement (the five counted kinds: the
//! `Rc` / `Arc` constructors and the `from_raw`
//! conversions of `Rc`, `Arc` and `Weak`) lets the
//! converted std bodies for the counted handles run. The
//! round trip those bodies perform rebuilds the handle
//! from the data pointer by stepping back over the
//! counted allocation's prefix (the strong / weak
//! counters ahead of the value): the pointer the body
//! forms carries the data field's projection with a
//! negative byte displacement, a position no structural
//! walk can enter, because the walk meets the
//! displacement only after it has descended past the
//! position the composition denotes. The guests below
//! pin the mechanisms the retirement needed:
//!
//! - A negative pointer offset over an allocation is
//!   rebased onto the structural position it lands on
//!   when that position prices from the allocation's
//!   root and lands inside the allocation: the offset
//!   composition folds onto the longest projection
//!   prefix denoting the same position (or the longest
//!   prefix before it, with the rest carried as a
//!   non-negative displacement). The rebase judges only
//!   allocations whose stored root is an aggregate; a
//!   byte block's and an element sequence's positions
//!   keep the denomination their own disciplines record.
//! - Pricing a projection from an allocation's root
//!   walks the recorded type and the stored value in
//!   parallel, and retries from the value the leading
//!   zero steps descend to when the stored form is the
//!   raw block's one-element slot tuple. A recorded type
//!   is a bare ADT name, and a name the instance
//!   resolution leaves ambiguous (several instances of
//!   the one ADT in the program) is settled by the
//!   allocation's own recorded size: the instance whose
//!   layout spans exactly the allocation is the type the
//!   storage was created for.
//! - A typed write through an allocation's slot step
//!   alone records the allocation's root type when the
//!   aggregate it carries spans the whole allocation:
//!   the counted constructors store their inner aggregate
//!   exactly so, and no plainer root write need ever
//!   reach the block (an `ArcInner` store is the standing
//!   case -- its `RcInner` sibling happens to be stored
//!   again at the root later, an `ArcInner` never is).
//!
//! Through the rebased handle the rest of the counted
//! surface runs as the bodies write it: the claimed
//! `Deref` accepts the rebuilt handle, the counters the
//! real bodies maintain agree with the counts the
//! claims read, `clone` / `get_mut` / `make_mut` judge
//! uniqueness from the real counter fields, `upgrade`
//! succeeds while the strong count lives and fails
//! after it reaches zero, and the drop glue releases
//! the pointee exactly once.
//!
//! In the default configuration the same guests run
//! through the claimed models, which answer identically.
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
        "sparagmos-driver-rc-raw-{}-{tag}",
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

/// Run `src` in both configurations and require the
/// same exact outcome in each.
fn assert_both(tag: &str, src: &str, stdout: &str) {
    assert_default_run(tag, src, 0, stdout, "");
    assert_mir_run(tag, src, 0, stdout, "");
}

const RC_RAW_GUEST: &str = r#"use std::rc::Rc;
fn main() {
    let raw = Rc::into_raw(Rc::new(99i32));
    let back = unsafe { Rc::from_raw(raw) };
    println!("rc_raw={} strong={}", *back, Rc::strong_count(&back));
}
"#;

const ARC_RAW_GUEST: &str = r#"use std::sync::Arc;
fn main() {
    let raw = Arc::into_raw(Arc::new(11i32));
    let back = unsafe { Arc::from_raw(raw) };
    println!("arc_raw={} strong={}", *back, Arc::strong_count(&back));
}
"#;

const RC_WEAK_GUEST: &str = r#"use std::rc::Rc;
fn main() {
    let r = Rc::new(7i32);
    let w = Rc::downgrade(&r);
    println!("weak_count={}", Rc::weak_count(&r));
    let up = w.upgrade().unwrap();
    println!("up={} strong={}", *up, Rc::strong_count(&r));
    let wraw = Rc::downgrade(&r);
    let raw = Rc::into_raw(r);
    let back = unsafe { Rc::from_raw(raw) };
    let up2 = wraw.upgrade().unwrap();
    println!("back={} up2={}", *back, *up2);
}
"#;

const WEAK_RAW_GUEST: &str = r#"use std::rc::{Rc, Weak};
fn main() {
    let r = Rc::new(5i32);
    let w = Rc::downgrade(&r);
    let raw = Weak::into_raw(w);
    let wback = unsafe { Weak::from_raw(raw) };
    let up = wback.upgrade().unwrap();
    println!("weak_raw up={}", *up);
}
"#;

const RC_STR_RAW_GUEST: &str = r#"use std::rc::Rc;
fn main() {
    let r = Rc::new(String::from("hello-rc"));
    let r2 = Rc::clone(&r);
    let raw = Rc::into_raw(r2);
    let back = unsafe { Rc::from_raw(raw) };
    println!("s={} strong={}", back, Rc::strong_count(&r));
    drop(back);
    println!("after strong={}", Rc::strong_count(&r));
}
"#;

const RC_DROP_GUEST: &str = r#"use std::rc::Rc;
struct Guard(u32);
impl Drop for Guard {
    fn drop(&mut self) {
        println!("dropped {}", self.0);
    }
}
fn main() {
    let raw = Rc::into_raw(Rc::new(Guard(7)));
    let rc = unsafe { Rc::from_raw(raw) };
    println!("strong={}", Rc::strong_count(&rc));
    drop(rc);
    println!("after");
}
"#;

const RC_CLONE_GUEST: &str = r#"use std::rc::Rc;
fn main() {
    let raw = Rc::into_raw(Rc::new(5));
    let rc = unsafe { Rc::from_raw(raw) };
    let rc2 = Rc::clone(&rc);
    println!("both strong={}", Rc::strong_count(&rc));
    println!("val={} {}", *rc, *rc2);
    drop(rc2);
    println!("after strong={}", Rc::strong_count(&rc));
}
"#;

const RC_GET_MUT_GUEST: &str = r#"use std::rc::Rc;
fn main() {
    let raw = Rc::into_raw(Rc::new(10));
    let mut rc = unsafe { Rc::from_raw(raw) };
    if let Some(m) = Rc::get_mut(&mut rc) {
        *m += 5;
    }
    println!("after get_mut={}", *rc);
    let rc2 = Rc::clone(&rc);
    println!("get_mut shared={}", Rc::get_mut(&mut rc).is_none());
    drop(rc2);
    *Rc::make_mut(&mut rc) += 1;
    println!("make_mut val={} strong={}", *rc, Rc::strong_count(&rc));
}
"#;

const ARC_DROP_GUEST: &str = r#"use std::sync::Arc;
struct Guard(u32);
impl Drop for Guard {
    fn drop(&mut self) {
        println!("arc dropped {}", self.0);
    }
}
fn main() {
    let raw = Arc::into_raw(Arc::new(Guard(3)));
    let arc = unsafe { Arc::from_raw(raw) };
    let weak = Arc::downgrade(&arc);
    println!("strong={} weak={}", Arc::strong_count(&arc), Arc::weak_count(&arc));
    drop(arc);
    println!("upgrade after drop={}", weak.upgrade().is_none());
}
"#;

const WEAK_UP_GUEST: &str = r#"use std::rc::{Rc, Weak};
fn main() {
    let rc = Rc::new(42);
    let weak = Rc::downgrade(&rc);
    let wraw = weak.into_raw();
    let weak2: Weak<i32> = unsafe { Weak::from_raw(wraw) };
    let up = weak2.upgrade().unwrap();
    println!("up={} strong={}", *up, Rc::strong_count(&up));
    drop(rc);
    drop(up);
    println!("upgrade dead={}", weak2.upgrade().is_none());
}
"#;

#[test]
fn rc_raw_round_trip_in_both_configurations() {
    assert_both("rc-raw", RC_RAW_GUEST, "rc_raw=99 strong=1\n");
}

#[test]
fn arc_raw_round_trip_in_both_configurations() {
    assert_both("arc-raw", ARC_RAW_GUEST, "arc_raw=11 strong=1\n");
}

#[test]
fn rc_weak_upgrade_across_raw_round_trip_in_both_configurations() {
    assert_both(
        "rc-weak",
        RC_WEAK_GUEST,
        "weak_count=1\nup=7 strong=2\nback=7 up2=7\n",
    );
}

#[test]
fn weak_raw_round_trip_in_both_configurations() {
    assert_both("weak-raw", WEAK_RAW_GUEST, "weak_raw up=5\n");
}

#[test]
fn rc_str_raw_round_trip_in_both_configurations() {
    assert_both(
        "rc-str-raw",
        RC_STR_RAW_GUEST,
        "s=hello-rc strong=2\nafter strong=1\n",
    );
}

#[test]
fn rc_from_raw_drop_glue_in_both_configurations() {
    assert_both("rc-drop", RC_DROP_GUEST, "strong=1\ndropped 7\nafter\n");
}

#[test]
fn rc_from_raw_clone_in_both_configurations() {
    assert_both(
        "rc-clone",
        RC_CLONE_GUEST,
        "both strong=2\nval=5 5\nafter strong=1\n",
    );
}

#[test]
fn rc_from_raw_get_mut_in_both_configurations() {
    assert_both(
        "rc-get-mut",
        RC_GET_MUT_GUEST,
        "after get_mut=15\nget_mut shared=true\nmake_mut val=16 strong=1\n",
    );
}

#[test]
fn arc_from_raw_drop_and_upgrade_in_both_configurations() {
    assert_both(
        "arc-drop",
        ARC_DROP_GUEST,
        "strong=1 weak=1\narc dropped 3\nupgrade after drop=true\n",
    );
}

#[test]
fn weak_from_raw_upgrade_lifecycle_in_both_configurations() {
    assert_both(
        "weak-up",
        WEAK_UP_GUEST,
        "up=42 strong=2\nupgrade dead=true\n",
    );
}
