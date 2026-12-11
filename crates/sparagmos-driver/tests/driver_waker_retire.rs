//! Phase 2, pass 97: the `Waker` wake pair
//! retires under a MIR sysroot -- `Waker::wake` /
//! `wake_by_ref` and the `LocalWaker`
//! counterparts (`WakerWake` / `WakerWakeByRef`,
//! see `mir_std_waker_kind` in
//! `sparagmos-interp`'s builtin lookup).
//!
//! std's bodies read the waker's `RawWaker` --
//! the data pointer and the vtable reference --
//! out of the waker value and call the vtable's
//! wake / wake_by_ref entry with the data
//! pointer. That is exactly the consumption the
//! models performed by hand in
//! `exec_waker_wake`, and over a body-built
//! waker it lands on the same fields: the `From`
//! conversion retired with the counted-handle
//! family (pass 86), so an `Arc<Wake>` waker
//! arrives in the real layout under this
//! configuration. The wake matrix below is
//! pinned native-identical in both
//! configurations: the `Arc<Wake>` conversion
//! (zero-sized and sized targets, the `from` and
//! `into` spellings), the `Rc<LocalWake>`
//! conversion, the `from_raw` vtable surface,
//! the noop waker and `will_wake` over two
//! `From`-built wakers.
//!
//! One remainder stands on this ground, and it
//! is not in the wake bodies. The leaves2
//! tranche recorded its stop against this pair
//! (a read through a pointer displaced -16
//! bytes from a value boundary); bisecting the
//! guest shows `wake` and `wake_by_ref`
//! completing and the stop sitting in the
//! guest's `waker.clone()`. The clone of a
//! `From`-built waker is the `CloneClone`
//! model's vtable composition: it calls the
//! `Arc` vtable's clone entry, whose body is
//! `Arc::clone` over the handle `Arc::from_raw`
//! recovers, and that body's strong-count read
//! goes through the `ArcInner` pointer the
//! recovery computes by a -16 byte displacement
//! from the data pointer. Over a zero-sized
//! pointee the counted handle's storage holds
//! no value at that displacement for the
//! structural projector to land on, so the read
//! stops under a MIR sysroot; over a sized
//! pointee the byte-materialised allocation
//! serves the same read exactly. The minimal
//! shape needs no waker at all -- a bare `Arc`
//! `into_raw` / `from_raw` / `clone` round trip
//! over a zero-sized pointee -- and both shapes
//! are pinned at their splits below as the
//! clone family's remainder. `CloneClone` stays
//! claimed for its own measured blockers; this
//! pass adds the waker composition to its
//! record (see `mir_std_waker_kind`).
//!
//! Each test writes a guest program, runs it
//! under the default configuration and under
//! `--mir-sysroot` and checks the exact stdout
//! both runs produce (or the recorded stop).
//! The MIR sysroot is a host artifact, not a
//! repo one: the tests locate it through
//! `SPARAGMOS_MIR_SYSROOT`, falling back to
//! `~/sysroot-mir-1.100.0-rel`. The default
//! half always runs; the MIR half runs where a
//! sysroot is built (CI has none, and its
//! behaviour must stay the default one).

#![cfg(unix)]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn driver_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_sparagmos-driver"))
}

/// The MIR sysroot to test against: the
/// `SPARAGMOS_MIR_SYSROOT` environment variable,
/// or the conventional build location when it
/// exists. `None` runs only the default half.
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
        "sparagmos-driver-waker-{}-{tag}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Run the driver on the guest at `src`.
/// `bootstrap` enables `RUSTC_BOOTSTRAP=1` for
/// the driver process, which guests using
/// unstable features (the local waker) need at
/// conversion time.
fn run_driver_env(
    src: &Path,
    cwd: &Path,
    extra: &[&str],
    bootstrap: bool,
) -> Output {
    let mut cmd = Command::new(driver_bin());
    cmd.arg("run")
        .arg(src)
        .args(extra)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if bootstrap {
        cmd.env("RUSTC_BOOTSTRAP", "1");
    }
    cmd.output().expect("failed to run sparagmos-driver")
}

/// Write `src` as the guest in a fresh work
/// directory tagged `tag`, run it in one
/// configuration and return the raw output.
fn run_guest(
    tag: &str,
    src: &str,
    mir: Option<&PathBuf>,
    bootstrap: bool,
) -> Output {
    let dir = temp_dir(tag);
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let guest = dir.join("guest.rs");
    std::fs::File::create(&guest)
        .unwrap()
        .write_all(src.as_bytes())
        .unwrap();
    match mir {
        None => run_driver_env(&guest, &work, &[], bootstrap),
        Some(sysroot) => run_driver_env(
            &guest,
            &work,
            &["--mir-sysroot", sysroot.to_str().unwrap()],
            bootstrap,
        ),
    }
}

/// The guest runs to completion with exactly
/// `expected` on stdout and nothing on stderr,
/// under both the default configuration and a
/// MIR sysroot (when one is available).
fn assert_both(tag: &str, src: &str, expected: &str) {
    assert_both_env(tag, src, expected, false);
}

fn assert_both_env(tag: &str, src: &str, expected: &str, bootstrap: bool) {
    let out = run_guest(&format!("{tag}-default"), src, None, bootstrap);
    assert_eq!(
        out.status.code(),
        Some(0),
        "guest {tag}/default exited wrong: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "guest {tag}/default printed the wrong stdout"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "",
        "guest {tag}/default printed the wrong stderr"
    );
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_guest(&format!("{tag}-mir"), src, Some(&sysroot), bootstrap);
    assert_eq!(
        out.status.code(),
        Some(0),
        "guest {tag}/mir exited wrong: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "guest {tag}/mir printed the wrong stdout"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "",
        "guest {tag}/mir printed the wrong stderr"
    );
}

/// What one configuration does with a guest:
/// run it to completion with exact stdout, or
/// stop with a diagnostic containing `needle`.
enum Expect<'a> {
    Exact(&'a str),
    Stop(&'a str),
}

fn assert_expect(tag: &str, out: &Output, expect: &Expect<'_>) {
    match expect {
        Expect::Exact(expected) => {
            assert_eq!(
                out.status.code(),
                Some(0),
                "guest {tag} exited wrong: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                *expected,
                "guest {tag} printed the wrong stdout"
            );
            assert_eq!(
                String::from_utf8_lossy(&out.stderr),
                "",
                "guest {tag} printed the wrong stderr"
            );
        }
        Expect::Stop(needle) => {
            assert_ne!(
                out.status.code(),
                Some(0),
                "guest {tag} unexpectedly succeeded: {}",
                String::from_utf8_lossy(&out.stdout)
            );
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains(needle),
                "guest {tag} stderr lacks {needle:?}: {stderr}"
            );
        }
    }
}

/// The two configurations may do different
/// things with one guest; pin each side.
fn assert_split(
    tag: &str,
    src: &str,
    default: Expect<'_>,
    mir: Expect<'_>,
) {
    let out = run_guest(&format!("{tag}-default"), src, None, false);
    assert_expect(&format!("{tag}/default"), &out, &default);
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_guest(&format!("{tag}-mir"), src, Some(&sysroot), false);
    assert_expect(&format!("{tag}/mir"), &out, &mir);
}

/// A `Waker` built by the `From<Arc<W>>`
/// conversion (and by `.into()`), woken by
/// reference: the by-reference body reads the
/// body-built `RawWaker` and calls the vtable's
/// wake_by_ref entry, exactly as the model did.
#[test]
fn waker_from_arc_wake_by_ref() {
    assert_both("waker_from_arc_wake_by_ref", r##"use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::{Wake, Waker};
static WAKES: AtomicUsize = AtomicUsize::new(0);
static WAKES_REF: AtomicUsize = AtomicUsize::new(0);
struct Counter;
impl Wake for Counter {
    fn wake(self: Arc<Self>) { WAKES.fetch_add(1, Ordering::SeqCst); }
    fn wake_by_ref(self: &Arc<Self>) { WAKES_REF.fetch_add(1, Ordering::SeqCst); }
}
fn main() {
    let w = Waker::from(Arc::new(Counter));
    w.wake_by_ref();
    println!("wakes_ref={}", WAKES_REF.load(Ordering::SeqCst));
    let wi: Waker = Arc::new(Counter).into();
    wi.wake_by_ref();
    println!("wakes_ref after into={}", WAKES_REF.load(Ordering::SeqCst));
}
"##, "wakes_ref=1\nwakes_ref after into=2\n");
}

/// The consuming wake over the same
/// conversion: the body hands the data pointer
/// to the vtable's wake entry, whose `Arc`
/// reconstruction runs the target's `Wake::wake`
/// and drops the recovered handle.
#[test]
fn waker_from_arc_wake() {
    assert_both("waker_from_arc_wake", r##"use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::{Wake, Waker};
static WAKES: AtomicUsize = AtomicUsize::new(0);
static WAKES_REF: AtomicUsize = AtomicUsize::new(0);
struct Counter;
impl Wake for Counter {
    fn wake(self: Arc<Self>) { WAKES.fetch_add(1, Ordering::SeqCst); }
    fn wake_by_ref(self: &Arc<Self>) { WAKES_REF.fetch_add(1, Ordering::SeqCst); }
}
fn main() {
    let w = Waker::from(Arc::new(Counter));
    w.wake();
    println!("wakes={}", WAKES.load(Ordering::SeqCst));
}
"##, "wakes=1\n");
}

/// The sized-target side of the conversion:
/// the wake target carries a field the vtable
/// entries read out of the recovered `Arc`.
#[test]
fn waker_from_arc_sized_target() {
    assert_both("waker_from_arc_sized_target", r##"use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::{Wake, Waker};
static WAKES: AtomicUsize = AtomicUsize::new(0);
static WAKES_REF: AtomicUsize = AtomicUsize::new(0);
struct C(u32);
impl Wake for C {
    fn wake(self: Arc<Self>) { WAKES.fetch_add(self.0 as usize, Ordering::SeqCst); }
    fn wake_by_ref(self: &Arc<Self>) { WAKES_REF.fetch_add(self.0 as usize, Ordering::SeqCst); }
}
fn main() {
    let w = Waker::from(Arc::new(C(3)));
    w.wake_by_ref();
    println!("wakes_ref={}", WAKES_REF.load(Ordering::SeqCst));
    w.wake();
    println!("wakes={}", WAKES.load(Ordering::SeqCst));
}
"##, "wakes_ref=3\nwakes=3\n");
}

/// The `from_raw` vtable surface: wake-by-ref
/// counting, clone, `will_wake`, the consuming
/// wake and the drop accounting, all through
/// guest-written vtable entries.
#[test]
fn waker_from_raw_surface() {
    assert_both("waker_from_raw_surface", r##"use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{RawWaker, RawWakerVTable, Waker};
static CLONES: AtomicUsize = AtomicUsize::new(0);
static WAKES: AtomicUsize = AtomicUsize::new(0);
static WAKES_REF: AtomicUsize = AtomicUsize::new(0);
static DROPS: AtomicUsize = AtomicUsize::new(0);
unsafe fn clone_fn(data: *const ()) -> RawWaker {
    CLONES.fetch_add(1, Ordering::SeqCst);
    RawWaker::new(data, &VTABLE)
}
unsafe fn wake_fn(_data: *const ()) { WAKES.fetch_add(1, Ordering::SeqCst); }
unsafe fn wake_by_ref_fn(_data: *const ()) { WAKES_REF.fetch_add(1, Ordering::SeqCst); }
unsafe fn drop_fn(_data: *const ()) { DROPS.fetch_add(1, Ordering::SeqCst); }
static VTABLE: RawWakerVTable = RawWakerVTable::new(clone_fn, wake_fn, wake_by_ref_fn, drop_fn);
fn main() {
    let waker = unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &VTABLE)) };
    waker.wake_by_ref();
    println!("wakes_ref={}", WAKES_REF.load(Ordering::SeqCst));
    let w2 = waker.clone();
    println!("clones={}", CLONES.load(Ordering::SeqCst));
    println!("will_wake={}", waker.will_wake(&w2));
    w2.wake();
    println!("wakes={} drops={}", WAKES.load(Ordering::SeqCst), DROPS.load(Ordering::SeqCst));
    drop(waker);
    println!("drops after={}", DROPS.load(Ordering::SeqCst));
}
"##, "wakes_ref=1\nclones=1\nwill_wake=true\nwakes=1 drops=0\ndrops after=1\n");
}

/// `Waker::noop`: its constant waker's wake
/// entries are no-ops under the bodies as they
/// were under the models.
#[test]
fn waker_noop_surface() {
    assert_both("waker_noop_surface", r##"use std::task::Waker;
fn main() {
    let noop = Waker::noop();
    noop.wake_by_ref();
    let noop2 = noop.clone();
    println!("noop will_wake: {}", noop.will_wake(&noop2));
    noop2.wake();
    println!("noop done");
}
"##, "noop will_wake: true\nnoop done\n");
}

/// `will_wake` over two `From`-built wakers:
/// the body compares the data and vtable
/// pointers of the body-built values, for the
/// same allocation and for a distinct one.
#[test]
fn waker_will_wake_from_built() {
    assert_both("waker_will_wake_from_built", r##"use std::sync::Arc;
use std::task::{Wake, Waker};
struct Counter;
impl Wake for Counter {
    fn wake(self: Arc<Self>) {}
    fn wake_by_ref(self: &Arc<Self>) {}
}
fn main() {
    let arc = Arc::new(Counter);
    let w1 = Waker::from(arc.clone());
    let w2 = Waker::from(arc);
    println!("will_wake={}", w1.will_wake(&w2));
    let w3 = Waker::from(Arc::new(Counter));
    println!("will_wake other={}", w1.will_wake(&w3));
}
"##, "will_wake=true\nwill_wake other=false\n");
}

/// The `LocalWaker` `from_raw` surface:
/// wake-by-ref counting, clone, `will_wake`
/// and the consuming wake.
#[test]
fn local_waker_from_raw_surface() {
    assert_both_env("local_waker_from_raw_surface", r##"#![feature(local_waker)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{LocalWaker, RawWaker, RawWakerVTable};
static WAKES: AtomicUsize = AtomicUsize::new(0);
static WAKES_REF: AtomicUsize = AtomicUsize::new(0);
unsafe fn clone_fn(data: *const ()) -> RawWaker { RawWaker::new(data, &VTABLE) }
unsafe fn wake_fn(_data: *const ()) { WAKES.fetch_add(1, Ordering::SeqCst); }
unsafe fn wake_by_ref_fn(_data: *const ()) { WAKES_REF.fetch_add(1, Ordering::SeqCst); }
unsafe fn drop_fn(_data: *const ()) {}
static VTABLE: RawWakerVTable = RawWakerVTable::new(clone_fn, wake_fn, wake_by_ref_fn, drop_fn);
fn main() {
    let lw = unsafe { LocalWaker::from_raw(RawWaker::new(std::ptr::null(), &VTABLE)) };
    lw.wake_by_ref();
    println!("wakes_ref={}", WAKES_REF.load(Ordering::SeqCst));
    let lw2 = lw.clone();
    println!("will_wake={}", lw.will_wake(&lw2));
    lw2.wake();
    println!("wakes={}", WAKES.load(Ordering::SeqCst));
}
"##, "wakes_ref=1\nwill_wake=true\nwakes=1\n", true);
}

/// A `LocalWaker` built by the
/// `From<Rc<W: LocalWake>>` conversion: the
/// local counterpart of the `Arc` surface,
/// woken in both forms.
#[test]
fn local_waker_from_rc() {
    assert_both_env("local_waker_from_rc", r##"#![feature(local_waker)]
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{LocalWake, LocalWaker};
static WAKES: AtomicUsize = AtomicUsize::new(0);
static WAKES_REF: AtomicUsize = AtomicUsize::new(0);
struct Counter;
impl LocalWake for Counter {
    fn wake(self: Rc<Self>) { WAKES.fetch_add(1, Ordering::SeqCst); }
    fn wake_by_ref(self: &Rc<Self>) { WAKES_REF.fetch_add(1, Ordering::SeqCst); }
}
fn main() {
    let lw = LocalWaker::from(Rc::new(Counter));
    lw.wake_by_ref();
    println!("wakes_ref={}", WAKES_REF.load(Ordering::SeqCst));
    lw.wake();
    println!("wakes={}", WAKES.load(Ordering::SeqCst));
}
"##, "wakes_ref=1\nwakes=1\n", true);
}

/// Remainder pin (the clone family's, see the
/// module docs): the full `From`-built
/// composition runs through the models in the
/// default configuration; under a MIR sysroot
/// its `clone()` call stops on the strong-count
/// read displaced -16 bytes from the data
/// value's boundary. The wake calls around the
/// clone are body-served in both configurations
/// (pinned separately above); only the clone
/// splits.
#[test]
fn waker_from_arc_clone_remainder() {
    assert_split("waker_from_arc_clone_remainder", r##"use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::{Wake, Waker};
static WAKES: AtomicUsize = AtomicUsize::new(0);
static WAKES_REF: AtomicUsize = AtomicUsize::new(0);
struct Counter;
impl Wake for Counter {
    fn wake(self: Arc<Self>) { WAKES.fetch_add(1, Ordering::SeqCst); }
    fn wake_by_ref(self: &Arc<Self>) { WAKES_REF.fetch_add(1, Ordering::SeqCst); }
}
fn main() {
    let w = Waker::from(Arc::new(Counter));
    w.wake_by_ref();
    println!("wakes_ref={}", WAKES_REF.load(Ordering::SeqCst));
    let w2 = w.clone();
    println!("will_wake={}", w.will_wake(&w2));
    w2.wake();
    println!("wakes={}", WAKES.load(Ordering::SeqCst));
    let wi: Waker = Arc::new(Counter).into();
    wi.wake_by_ref();
    println!("wakes_ref after into={}", WAKES_REF.load(Ordering::SeqCst));
}
"##,
        Expect::Exact("wakes_ref=1\nwill_wake=true\nwakes=1\nwakes_ref after into=2\n"),
        Expect::Stop("displaced -16 bytes"),
    );
}

/// Remainder pin, the minimal shape of the
/// same mechanism with no waker involved: an
/// `Arc` round trip through its raw pointer
/// (`into_raw` / `from_raw`) followed by
/// `clone`, over a zero-sized pointee. The
/// recovered handle's strong-count read is the
/// displaced read of the module docs; the
/// default configuration serves it through the
/// handle models.
#[test]
fn arc_raw_roundtrip_clone_remainder() {
    assert_split("arc_raw_roundtrip_clone_remainder", r##"use std::sync::Arc;
struct Counter;
fn main() {
    let arc = Arc::new(Counter);
    let raw = Arc::into_raw(arc);
    let arc2 = unsafe { Arc::from_raw(raw) };
    let _arc3 = arc2.clone();
    println!("strong={}", Arc::strong_count(&arc2));
}
"##,
        Expect::Exact("strong=2\n"),
        Expect::Stop("displaced -16 bytes"),
    );
}

/// The sized side of the remainder's boundary:
/// the same round trip over a sized pointee is
/// served exactly in both configurations --
/// the byte-materialised allocation answers the
/// strong-count read the zero-sized shape
/// stops on.
#[test]
fn arc_raw_roundtrip_clone_sized() {
    assert_both("arc_raw_roundtrip_clone_sized", r##"use std::sync::Arc;
struct C(u32);
fn main() {
    let arc = Arc::new(C(7));
    let raw = Arc::into_raw(arc);
    let arc2 = unsafe { Arc::from_raw(raw) };
    let _arc3 = arc2.clone();
    println!("strong={} val={}", Arc::strong_count(&arc2), arc2.0);
}
"##, "strong=2 val=7\n");
}
