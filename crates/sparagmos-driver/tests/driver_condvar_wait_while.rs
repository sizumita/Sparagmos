//! The `Condvar::wait_while` guard round trip under
//! the MIR sysroot (phase 2, Issue #1163), and the
//! frame-basing defect that stopped it (Issue
//! #1240).
//!
//! `Barrier::wait`'s body is built on the same
//! round trip: the guard goes into `wait_while` by
//! value, the futex wait suspends the thread, and
//! the returned guard is read back on the other
//! side. Served by their bodies, the rendezvous
//! shapes below stopped with `read of uninitialized
//! place` at the place receiving `wait_while`'s
//! return -- in the guest's own wait function, in
//! the wait machinery, varying by shape and by
//! sample -- whenever a second guest thread was
//! inside the sync machinery while the first was
//! suspended in the futex wait. The plain
//! `Condvar::wait` loop was exact throughout: the
//! futex machinery itself was never the defect.
//!
//! Two shared judgements composed into it. A
//! frame's stack base is derived by descending from
//! the nearest registered caller in the shared
//! frame stack; the scan did not stop at the
//! current thread's segment boundary, so a spawned
//! thread driven while its spawner's frames were
//! resident could be based in the spawner's stack
//! region, interleaved with the spawner's live
//! frames, and either thread's later descent could
//! be based over the other's live slot area --
//! whose fresh-frame `mark_uninit` then destroyed
//! the resident frame's initialisation state. And
//! the scheduler's suspend path parked a blocked
//! thread without restoring the segment base it had
//! installed for the activation, so the thread that
//! resumed afterwards based its frames as if its
//! own stack began above its live frames. The
//! first is fixed by restricting the caller scan to
//! the current thread's segment (a frame with no
//! registered caller in its segment is based at its
//! own thread's region top), the second by
//! restoring the segment base on the suspend path,
//! symmetric with the yield and finish paths.
//!
//! The battery pins the rendezvous shapes
//! native-identically under the MIR sysroot. The
//! default configuration serves none of the
//! multi-party shapes: its conversion stops on the
//! sys futex wait body, as it does for every
//! body-served condvar shape. The single-party
//! shape whose condition is false on entry never
//! waits and is exact in both configurations.
//!
//! Every expectation below is the native compiler's
//! own output for the same guest (exit code,
//! stdout, stderr), except the default-configuration
//! stop the paragraph above names. The MIR sysroot
//! is a host artifact, not a repo one: the tests
//! locate it through `SPARAGMOS_MIR_SYSROOT`,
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
        "sparagmos-driver-condvar-wait-while-{}-{tag}",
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

/// The shared rendezvous body of the multi-party
/// shapes: a hand-rolled barrier over
/// `Condvar::wait_while`, the public twin of the
/// path `Barrier::wait`'s body is built on. The
/// shapes differ only in party count, generation
/// count, and where the leader count is kept.
const RENDEZVOUS_STATE: &str = r#"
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
"#;

#[test]
fn wait_while_rendezvous_three_parties_two_generations() {
    // The Issue #1240 shape: three parties, two
    // generations, the leader count shared through
    // an atomic. On the base commit the MIR run
    // stopped in every sample at the place receiving
    // `wait_while`'s by-value return in the guest's
    // own wait function.
    let src = format!(
        r#"use std::sync::atomic::{{AtomicUsize, Ordering}};
use std::sync::{{Arc, Condvar, Mutex}};
{RENDEZVOUS_STATE}
fn main() {{
    let shared = Arc::new((
        Mutex::new(State {{
            count: 0,
            generation_id: 0,
        }}),
        Condvar::new(),
        3usize,
    ));
    let leaders = Arc::new(AtomicUsize::new(0));
    let s1 = shared.clone();
    let l1 = leaders.clone();
    let h1 = std::thread::spawn(move || {{
        for _ in 0..2 {{
            if wait(&s1) {{
                l1.fetch_add(1, Ordering::SeqCst);
            }}
        }}
    }});
    let s2 = shared.clone();
    let l2 = leaders.clone();
    let h2 = std::thread::spawn(move || {{
        for _ in 0..2 {{
            if wait(&s2) {{
                l2.fetch_add(1, Ordering::SeqCst);
            }}
        }}
    }});
    for _ in 0..2 {{
        if wait(&shared) {{
            leaders.fetch_add(1, Ordering::SeqCst);
        }}
    }}
    h1.join().unwrap();
    h2.join().unwrap();
    println!("leaders={{}}", leaders.load(Ordering::SeqCst));
}}
"#
    );
    assert_split(
        "three-party-two-gen",
        &src,
        &Expect::Stop("std::sys::sync::condvar::futex::Condvar::wait"),
        &Expect::Exact(0, "leaders=2\n", ""),
    );
}

#[test]
fn wait_while_rendezvous_two_parties_two_generations() {
    // Two parties over two generations, the second
    // thread's leader count returned through its
    // join: on the base commit this shape stopped in
    // most samples, the victim place moving between
    // the guest's wait function and the futex wait's
    // own return place.
    let src = format!(
        r#"use std::sync::{{Arc, Condvar, Mutex}};
{RENDEZVOUS_STATE}
fn main() {{
    let shared = Arc::new((
        Mutex::new(State {{
            count: 0,
            generation_id: 0,
        }}),
        Condvar::new(),
        2usize,
    ));
    let s1 = shared.clone();
    let h1 = std::thread::spawn(move || {{
        let mut c = 0usize;
        for _ in 0..2 {{
            if wait(&s1) {{
                c += 1;
            }}
        }}
        c
    }});
    let mut leaders = 0usize;
    for _ in 0..2 {{
        if wait(&shared) {{
            leaders += 1;
        }}
    }}
    leaders += h1.join().unwrap();
    println!("leaders={{}}", leaders);
}}
"#
    );
    assert_split(
        "two-party-two-gen",
        &src,
        &Expect::Stop("std::sys::sync::condvar::futex::Condvar::wait"),
        &Expect::Exact(0, "leaders=2\n", ""),
    );
}

#[test]
fn wait_while_rendezvous_three_parties_one_generation() {
    // Three parties, a single generation: on the
    // base commit the MIR run stopped at the guest
    // wait function's generation local, read back
    // after the suspension it was captured across.
    let src = format!(
        r#"use std::sync::atomic::{{AtomicUsize, Ordering}};
use std::sync::{{Arc, Condvar, Mutex}};
{RENDEZVOUS_STATE}
fn main() {{
    let shared = Arc::new((
        Mutex::new(State {{
            count: 0,
            generation_id: 0,
        }}),
        Condvar::new(),
        3usize,
    ));
    let leaders = Arc::new(AtomicUsize::new(0));
    let s1 = shared.clone();
    let l1 = leaders.clone();
    let h1 = std::thread::spawn(move || {{
        if wait(&s1) {{
            l1.fetch_add(1, Ordering::SeqCst);
        }}
    }});
    let s2 = shared.clone();
    let l2 = leaders.clone();
    let h2 = std::thread::spawn(move || {{
        if wait(&s2) {{
            l2.fetch_add(1, Ordering::SeqCst);
        }}
    }});
    if wait(&shared) {{
        leaders.fetch_add(1, Ordering::SeqCst);
    }}
    h1.join().unwrap();
    h2.join().unwrap();
    println!("leaders={{}}", leaders.load(Ordering::SeqCst));
}}
"#
    );
    assert_split(
        "three-party-one-gen",
        &src,
        &Expect::Stop("std::sys::sync::condvar::futex::Condvar::wait"),
        &Expect::Exact(0, "leaders=1\n", ""),
    );
}

#[test]
fn wait_while_condition_false_on_entry_never_waits() {
    // The control: one party, the condition already
    // false on entry, so `wait_while` returns its
    // guard without ever suspending. Exact in both
    // configurations, before and after the fix --
    // the defect needed a second thread inside the
    // sync machinery across a suspension.
    assert_both(
        "false-on-entry",
        r#"use std::sync::{Arc, Condvar, Mutex};

fn main() {
    let pair = Arc::new((Mutex::new(0usize), Condvar::new()));
    let (lock, cvar) = &*pair;
    let guard = lock.lock().unwrap();
    let target = 0usize;
    let g = cvar
        .wait_while(guard, |count: &mut usize| *count != target)
        .unwrap();
    println!("done {}", *g);
}
"#,
        0,
        "done 0\n",
        "",
    );
}
