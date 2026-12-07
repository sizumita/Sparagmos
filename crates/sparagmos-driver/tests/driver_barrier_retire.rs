//! The `Barrier` surface under the MIR sysroot
//! (phase 2, Issue #1163): the claims the
//! remaining-claims census counted as family (b)-11,
//! `BarrierNew` and `BarrierWait`. Both kinds stay
//! claimed in every configuration, for the measured
//! reasons recorded below; the battery pins the
//! shapes the models serve exactly, the shapes they
//! stop on, and the read-back stop that still
//! blocks the retirement, in a Barrier-free form.
//!
//! The census expected the pair's bodies to run over
//! the sync machinery, and the bottoming-out leaves
//! are indeed the kept ones (the futex wait / wake
//! claims and the contended sys-lock paths). Served
//! by their bodies, construction and the shallow
//! rendezvous shapes are exact: a one-party barrier
//! reused across generations, the zero-party
//! barrier, a two-party rendezvous, a scoped
//! rendezvous of one generation, and a scoped
//! two-party rendezvous over two generations all
//! ran native-identically in every sample taken,
//! Debug rendering included.
//! The rendezvous itself does not survive the
//! deeper `spawn` shapes. Measured with both kinds
//! experimentally retired: the four-party
//! single-generation rendezvous whose handles are
//! held individually, the three-party two-generation
//! rendezvous, and two barriers alternated between
//! two threads are native-identical in every sample
//! (four each); the same four-party shape joining
//! its handles out of a `Vec` stops in every sample
//! at the independent `JoinHandle` read-back stop
//! recorded below. A retirement has to be
//! native-identical on every run, not on most runs,
//! and the `Vec`-join shapes are part of this
//! family's surface, so the pair stays claimed.
//!
//! One of the two stops that used to bound those
//! shapes is not the barrier family's and no longer
//! stops anything: the condvar wait's guard round
//! trip itself. It reproduced with no `Barrier`
//! anywhere in the guest, on the public `Mutex` /
//! `Condvar` surface alone -- a hand-rolled
//! rendezvous over `Condvar::wait_while`, the
//! public twin of the path `Barrier::wait`'s body
//! is built on, stopped under the MIR sysroot with
//! `read of uninitialized place` at the place
//! receiving `wait_while`'s by-value return after a
//! futex suspension, while the same guest's plain
//! `Condvar::wait` loop was exact. That was a
//! frame-basing defect (Issue #1240): a spawned
//! thread's frames could be based inside its
//! spawner's live stack region, and the suspend
//! path left the segment base stale for the thread
//! that resumed next; both judgements are fixed,
//! and the battery in `driver_condvar_wait_while`
//! pins the rendezvous shapes. The battery below
//! pins the `wait_while` guest native-identical
//! under the MIR sysroot (its default-configuration
//! stop is unchanged), and the plain-wait guest as
//! the control.
//!
//! The pair also cannot split. Retiring
//! `BarrierNew` alone was measured: the body builds
//! the real layout (the nonpoison `Mutex` over the
//! state record, the futex `Condvar`, the party
//! count), which carries no barrier-table entry,
//! and the modelled `wait` rejects it on every
//! shape (`type mismatch in builtin
//! std::sync::Barrier::wait: expected a barrier
//! handle, found ADT value`). The constructor
//! retires only together with the rendezvous.
//!
//! The `spawn` shapes were masked a second way,
//! independently of this family: under the MIR
//! sysroot a `JoinHandle` read back out of a
//! `Vec` reached the join model as an ADT value
//! and the run stopped (`type mismatch in
//! JoinHandle::join`), with no `Barrier` anywhere
//! in the guest. That read-back defect (Issue
//! #1241) is fixed -- the demote that seeds a
//! handle fiction for a memory-resident element
//! block now pads the fiction to the block's
//! element count, so the elements past the first
//! written one keep their positions -- and the
//! battery's control below pins the round trip
//! as exact in both configurations (the
//! `driver_join_handle_vec` battery carries the
//! mechanism's own shapes). The multi-party
//! `spawn` shapes stay blocked by the guard
//! defect above, not by the read-back.
//!
//! What the models serve today, pinned below as
//! controls (all measured on the base commit; the
//! guard-round-trip fix recorded above moves none
//! of them):
//!
//! - Solo and zero-party waits, the leader flag,
//!   and the scoped rendezvous are native-identical
//!   in both configurations.
//! - The wait result's Debug rendering splits: the
//!   default configuration renders the modelled
//!   value structurally (`BarrierWaitResult(true)`),
//!   the MIR configuration runs the collected Debug
//!   body over it and prints the native form. The
//!   `Barrier` Debug rendering splits the other
//!   way: the default configuration stops on the
//!   handle value's shape, the MIR configuration
//!   prints `Barrier { .. }` (the body reads no
//!   field).
//! - The modelled wait's own drain serves a
//!   `spawn` rendezvous in the default
//!   configuration, but under the MIR sysroot the
//!   spawned parties are not brought to the barrier
//!   and the same guests stop there (`the other
//!   parties never arrived`); a multi-generation
//!   `spawn` rendezvous stops on that report in
//!   both configurations.
//!
//! Every expectation below is the native compiler's
//! own output for the same guest (exit code,
//! stdout, stderr), except the pins the paragraphs
//! above name as measured model behaviour. The MIR
//! sysroot is a host artifact, not a repo one: the
//! tests locate it through `SPARAGMOS_MIR_SYSROOT`,
//! falling back to `~/sysroot-mir-1.100.0-rel`, and
//! skip when it is absent (CI has none, and its
//! behaviour must stay the default one). The
//! default-configuration tests need no sysroot and
//! always run.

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
        "sparagmos-driver-barrier-{}-{tag}",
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

/// Run `src` in both configurations and require the
/// exact exit code and stream contents; `stderr` names
/// the guest file with the placeholder `{path}`.
fn assert_both(
    tag: &str,
    src: &str,
    code: i32,
    stdout: &str,
    stderr: &str,
) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let stderr = stderr.replace("{path}", &guest.display().to_string());
    let out = run_driver(&guest, &[], &[]);
    assert_run(&format!("{tag}/default"), &out, code, stdout, &stderr);
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
        &[],
    );
    assert_run(&format!("{tag}/mir"), &out, code, stdout, &stderr);
}

/// One configuration's expected outcome for a guest
/// whose behaviour splits by configuration.
enum Expect {
    /// Exit code, exact stdout, exact stderr.
    Exact(i32, &'static str, &'static str),
    /// A conversion stop: exit code 2, empty stdout,
    /// and a stderr naming `needle`.
    Stop(&'static str),
}

fn assert_expect(tag: &str, out: &Output, expect: &Expect) {
    match expect {
        Expect::Exact(code, stdout, stderr) => {
            assert_run(tag, out, *code, stdout, stderr)
        }
        Expect::Stop(needle) => {
            assert_eq!(
                out.status.code(),
                Some(2),
                "guest {tag} exited wrong: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                "",
                "guest {tag} printed on stdout"
            );
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains(needle),
                "guest {tag} stderr lacks {needle:?}: {stderr}"
            );
        }
    }
}

/// Run `src` in both configurations and require a
/// per-configuration outcome.
fn assert_split(
    tag: &str,
    src: &str,
    default: &Expect,
    mir: &Expect,
) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_expect(&format!("{tag}/default"), &out, default);
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
        &[],
    );
    assert_expect(&format!("{tag}/mir"), &out, mir);
}

/// A guest the conversion stops in both
/// configurations: exit code 2, empty stdout, and a
/// stderr whose first line names `needle`.
fn assert_stop_both(tag: &str, src: &str, needle: &'static str) {
    assert_split(tag, src, &Expect::Stop(needle), &Expect::Stop(needle));
}

#[test]
fn solo_barrier_reuse_across_generations() {
    assert_both(
        "solo-reuse",
        r#"use std::sync::Barrier;
fn main() {
    let b = Barrier::new(1);
    for i in 0..3 {
        let r = b.wait();
        println!("gen{i} leader={}", r.is_leader());
    }
}
"#,
        0,
        "gen0 leader=true\ngen1 leader=true\ngen2 leader=true\n",
        "",
    );
}

#[test]
fn zero_party_barrier_trips_immediately() {
    // The body's own arithmetic: the first arrival's
    // count (1) is not below the party count (0), so
    // the barrier trips at once and reports a leader,
    // natively and in both configurations here.
    assert_both(
        "zero-party",
        r#"use std::sync::Barrier;
fn main() {
    let b = Barrier::new(0);
    let r = b.wait();
    println!("leader={}", r.is_leader());
    let r2 = b.wait();
    println!("leader2={}", r2.is_leader());
}
"#,
        0,
        "leader=true\nleader2=true\n",
        "",
    );
}

#[test]
fn scoped_threads_rendezvous() {
    assert_both(
        "scoped-rendezvous",
        r#"use std::sync::Barrier;
use std::sync::atomic::{AtomicUsize, Ordering};
fn main() {
    let n = 3;
    let barrier = Barrier::new(n);
    let before = AtomicUsize::new(0);
    let after = AtomicUsize::new(0);
    let bad = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..n {
            s.spawn(|| {
                before.fetch_add(1, Ordering::SeqCst);
                barrier.wait();
                if before.load(Ordering::SeqCst) != n {
                    bad.fetch_add(1, Ordering::SeqCst);
                }
                after.fetch_add(1, Ordering::SeqCst);
            });
        }
    });
    println!(
        "before={} after={} bad={}",
        before.load(Ordering::SeqCst),
        after.load(Ordering::SeqCst),
        bad.load(Ordering::SeqCst)
    );
}
"#,
        0,
        "before=3 after=3 bad=0\n",
        "",
    );
}

#[test]
fn wait_result_leader_flag() {
    assert_both(
        "leader-flag",
        r#"use std::sync::Barrier;
fn main() {
    let b = Barrier::new(1);
    let r = b.wait();
    println!("{}", r.is_leader());
}
"#,
        0,
        "true\n",
        "",
    );
}

#[test]
fn wait_result_debug_rendering_splits() {
    // The modelled wait result renders structurally
    // in the default configuration; under the MIR
    // sysroot the collected Debug body runs over the
    // same value and prints the native form.
    assert_split(
        "wait-result-debug",
        r#"use std::sync::Barrier;
fn main() {
    let b = Barrier::new(1);
    let r = b.wait();
    println!("{r:?}");
    println!("{}", r.is_leader());
}
"#,
        &Expect::Exact(0, "BarrierWaitResult(true)\ntrue\n", ""),
        &Expect::Exact(0, "BarrierWaitResult { is_leader: true }\ntrue\n", ""),
    );
}

#[test]
fn barrier_debug_rendering_splits() {
    // The handle value's shape stops the modelled
    // Debug formatting in the default configuration;
    // under the MIR sysroot the collected body (which
    // reads no field) prints the native form.
    assert_split(
        "barrier-debug",
        r#"use std::sync::Barrier;
fn main() {
    let b = Barrier::new(2);
    println!("{b:?}");
}
"#,
        &Expect::Stop("type mismatch in Debug formatting"),
        &Expect::Exact(0, "Barrier { .. }\n", ""),
    );
}

#[test]
fn arc_single_rendezvous_default_only() {
    // The modelled wait's drain serves this
    // rendezvous in the default configuration; under
    // the MIR sysroot the spawned party is not
    // brought to the barrier and the model reports
    // the parties never arrived (measured on the
    // base commit in both configurations).
    assert_split(
        "arc-single",
        r#"use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
fn main() {
    let barrier = Arc::new(Barrier::new(2));
    let leaders = Arc::new(AtomicUsize::new(0));
    let b2 = barrier.clone();
    let l2 = leaders.clone();
    let h = std::thread::spawn(move || {
        if b2.wait().is_leader() {
            l2.fetch_add(1, Ordering::SeqCst);
        }
    });
    if barrier.wait().is_leader() {
        leaders.fetch_add(1, Ordering::SeqCst);
    }
    h.join().unwrap();
    println!("leaders={}", leaders.load(Ordering::SeqCst));
}
"#,
        &Expect::Exact(0, "leaders=1\n", ""),
        &Expect::Stop("the other parties never arrived"),
    );
}

#[test]
fn arc_four_party_single_generation_default_only() {
    assert_split(
        "arc-four-party",
        r#"use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
fn main() {
    let barrier = Arc::new(Barrier::new(4));
    let leaders = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();
    for _ in 0..3 {
        let b = barrier.clone();
        let l = leaders.clone();
        handles.push(std::thread::spawn(move || {
            if b.wait().is_leader() {
                l.fetch_add(1, Ordering::SeqCst);
            }
        }));
    }
    if barrier.wait().is_leader() {
        leaders.fetch_add(1, Ordering::SeqCst);
    }
    for h in handles {
        h.join().unwrap();
    }
    println!("leaders={}", leaders.load(Ordering::SeqCst));
}
"#,
        &Expect::Exact(0, "leaders=1\n", ""),
        &Expect::Stop("the other parties never arrived"),
    );
}

#[test]
fn arc_multi_generation_rendezvous_stops() {
    // The modelled drain cannot carry a
    // multi-generation spawn rendezvous: the parties
    // released from one generation arrive at the
    // next while the remaining party is still
    // unwinding the earlier wait, in both
    // configurations.
    assert_stop_both(
        "arc-multi-gen",
        r#"use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
fn main() {
    let barrier = Arc::new(Barrier::new(2));
    let leaders = Arc::new(AtomicUsize::new(0));
    let b2 = barrier.clone();
    let l2 = leaders.clone();
    let h = std::thread::spawn(move || {
        for _ in 0..3 {
            if b2.wait().is_leader() {
                l2.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    for _ in 0..3 {
        if barrier.wait().is_leader() {
            leaders.fetch_add(1, Ordering::SeqCst);
        }
    }
    h.join().unwrap();
    println!("leaders={}", leaders.load(Ordering::SeqCst));
}
"#,
        "the other parties never arrived",
    );
}

#[test]
fn condvar_wait_while_rendezvous() {
    // The shared guard round trip that used to
    // block this family's retirement, in Barrier-free
    // form: a hand-rolled rendezvous over the public
    // `Condvar::wait_while` (the public twin of the
    // path `Barrier::wait`'s body is built on). The
    // default configuration stops on the unconverted
    // sys condvar wait; under the MIR sysroot the
    // bodies run and the rendezvous is exact -- the
    // frame-basing defect behind the stop here
    // (Issue #1240) is fixed, and
    // `driver_condvar_wait_while` pins the shape
    // family. The barrier pair's retirement now
    // waits on the `JoinHandle` read-back stop
    // pinned below alone.
    assert_split(
        "condvar-wait-while",
        r#"use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

struct State {
    count: usize,
    generation_id: usize,
}

fn wait(shared: &(Mutex<State>, Condvar, usize)) -> bool {
    let (lock, cvar, n) = shared;
    let mut guard = lock.lock().unwrap();
    let local_gen = guard.generation_id;
    guard.count += 1;
    if guard.count < *n {
        let g = cvar
            .wait_while(guard, |state: &mut State| {
                local_gen == state.generation_id
            })
            .unwrap();
        drop(g);
        false
    } else {
        guard.count = 0;
        guard.generation_id = guard.generation_id.wrapping_add(1);
        cvar.notify_all();
        true
    }
}

fn main() {
    let shared = Arc::new((
        Mutex::new(State {
            count: 0,
            generation_id: 0,
        }),
        Condvar::new(),
        3usize,
    ));
    let leaders = Arc::new(AtomicUsize::new(0));
    let s1 = shared.clone();
    let l1 = leaders.clone();
    let h1 = std::thread::spawn(move || {
        for _ in 0..2 {
            if wait(&s1) {
                l1.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    let s2 = shared.clone();
    let l2 = leaders.clone();
    let h2 = std::thread::spawn(move || {
        for _ in 0..2 {
            if wait(&s2) {
                l2.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    for _ in 0..2 {
        if wait(&shared) {
            leaders.fetch_add(1, Ordering::SeqCst);
        }
    }
    h1.join().unwrap();
    h2.join().unwrap();
    println!("leaders={}", leaders.load(Ordering::SeqCst));
}
"#,
        &Expect::Stop("std::sys::sync::condvar::futex::Condvar::wait"),
        &Expect::Exact(0, "leaders=2\n", ""),
    );
}

#[test]
fn condvar_plain_wait_control() {
    // The control for the blocker pin: the same
    // rendezvous with the wait loop in the guest, on
    // the plain `Condvar::wait` guard round trip, is
    // exact under the MIR sysroot -- the futex
    // machinery itself serves two suspended waiters
    // and a notify. The default configuration stops
    // earlier, on the unconverted condvar surface.
    assert_split(
        "condvar-plain-wait",
        r#"use std::sync::{Arc, Condvar, Mutex};
fn main() {
    let pair = Arc::new((Mutex::new(0usize), Condvar::new()));
    let p1 = pair.clone();
    let h1 = std::thread::spawn(move || {
        let (lock, cvar) = &*p1;
        let mut count = lock.lock().unwrap();
        while *count < 2 {
            count = cvar.wait(count).unwrap();
        }
        *count += 10;
    });
    let p2 = pair.clone();
    let h2 = std::thread::spawn(move || {
        let (lock, cvar) = &*p2;
        let mut count = lock.lock().unwrap();
        while *count < 2 {
            count = cvar.wait(count).unwrap();
        }
        *count += 10;
    });
    {
        let (lock, cvar) = &*pair;
        let mut count = lock.lock().unwrap();
        *count = 2;
        cvar.notify_all();
    }
    h1.join().unwrap();
    h2.join().unwrap();
    println!("count={}", *pair.0.lock().unwrap());
}
"#,
        &Expect::Stop("no converted body"),
        &Expect::Exact(0, "count=22\n", ""),
    );
}

#[test]
fn spawn_vec_join_handle_readback_control() {
    // The control for the second masking defect:
    // no Barrier anywhere -- three spawned threads
    // joined out of a Vec. Both configurations are
    // exact since the read-back fix (Issue #1241);
    // on the base commit the MIR sysroot stopped
    // here, the handles read back as ADT values
    // (five samples each way).
    assert_split(
        "spawn-vec-join",
        r#"use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
fn main() {
    let count = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();
    for _ in 0..3 {
        let c = count.clone();
        handles.push(std::thread::spawn(move || {
            c.fetch_add(1, Ordering::SeqCst);
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    println!("count={}", count.load(Ordering::SeqCst));
}
"#,
        &Expect::Exact(0, "count=3\n", ""),
        &Expect::Exact(0, "count=3\n", ""),
    );
}
