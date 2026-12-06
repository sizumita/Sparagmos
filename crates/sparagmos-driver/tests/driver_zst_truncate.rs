//! Push-built zero-sized vectors under the MIR sysroot:
//! `truncate`, `clear`, `split_off`, `retain` and the
//! drains -- the operations that drop a push-built
//! buffer's tail elements one by one.
//!
//! A push-built `Vec<Z>` (Z zero-sized) stopped under the
//! MIR sysroot on `truncate` with "index N past the end
//! of the stored value (length 0)", and a partial drain
//! of the same shape stopped the same way, where a
//! macro-built `vec![...]` vector of the same type
//! worked (its construction snapshot carries the
//! elements). The discriminator was the construction
//! route, and the mechanism was the buffer block's
//! stored-value accounting:
//!
//! - A zero-sized element write carries no bytes, so the
//!   typed write path returns before recording anything
//!   -- the no-op a `ThinBox`'s unit header needs. But a
//!   push of a zero-sized element is exactly that write,
//!   at an element position of the vector's element
//!   block, and the block's held tuple is the element
//!   sequence every consumer of the block reads: left
//!   unrecorded, the sequence stood at length 0 however
//!   many pushes had run, and std's `drop_in_place` shim
//!   body -- which issues one Drop terminator per tail
//!   element, at a place projecting an index step into
//!   the block -- projected that index into the empty
//!   tuple and stopped. The write now accounts its
//!   element position in the held tuple (grown with
//!   uninitialised slots, the written slot taking the
//!   written value) while staying a byte-level no-op.
//! - The same per-element sessions over a SIZED element
//!   block whose whole value stands declined -- a
//!   push-built buffer's spare capacity is unwritten, so
//!   the block has no whole value -- silently dropped
//!   nothing: the glue read answered "uninitialised" for
//!   the block and every element session skipped its
//!   destructor (`Vec<W>` truncate dropped zero elements
//!   where the native run drops the tail). The glue read
//!   now falls back to the one element position the
//!   session is rooted at, read through the block's
//!   per-element reading; an unwritten position still
//!   answers nothing, as the decline did.
//!
//! Two neighbouring behaviours stay open and are not
//! pinned here:
//!
//! - A zero-sized drain over a nonzero-start range
//!   yields fewer items than the range holds (short by
//!   the range start) in BOTH configurations and for
//!   every construction route: the modelled drain step's
//!   zero-sized bounds read the end field's terminal
//!   index (range-relative) against the front pointer's
//!   index (absolute). Under the MIR sysroot the real
//!   drain destructor still drops the un-yielded
//!   remainder, so drop totals stay exact (pinned
//!   below); the default configuration's modelled drain
//!   destructor shares the shortfall and drops one
//!   fewer element for a partial drain of a
//!   drop-carrying zero-sized vector. Slice iterators
//!   over the same ranges count exactly.
//! - The default configuration's modelled operations
//!   were already exact for every shape pinned here
//!   except that drain-destructor shortfall.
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
        "sparagmos-driver-zsttrunc-{}-{tag}",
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

fn assert_both(tag: &str, src: &str, stdout: &str) {
    assert_default_run(tag, src, 0, stdout, "");
    assert_mir_run(tag, src, 0, stdout, "");
}

/// A drop-counting zero-sized element type: every drop
/// bumps a static counter the guest prints.
const Z_DEF: &str = r#"use std::sync::atomic::{AtomicUsize, Ordering};
static DROPS: AtomicUsize = AtomicUsize::new(0);
struct Z;
impl Drop for Z {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::SeqCst);
    }
}
fn drops() -> usize {
    DROPS.load(Ordering::SeqCst)
}
"#;

#[test]
fn push_built_zst_truncate_drops_tail() {
    assert_both(
        "push-truncate",
        &format!(
            r#"{Z_DEF}fn main() {{
    let mut v: Vec<Z> = Vec::new();
    v.push(Z);
    v.push(Z);
    v.push(Z);
    println!("len={{}} drops={{}}", v.len(), drops());
    v.truncate(1);
    println!("after truncate len={{}} drops={{}}", v.len(), drops());
    drop(v);
    println!("after drop drops={{}}", drops());
}}
"#
        ),
        "len=3 drops=0\nafter truncate len=1 drops=2\nafter drop drops=3\n",
    );
}

#[test]
fn push_built_zst_truncate_zero_and_repush() {
    assert_both(
        "push-truncate-repush",
        &format!(
            r#"{Z_DEF}fn main() {{
    let mut v: Vec<Z> = Vec::new();
    v.push(Z);
    v.push(Z);
    v.push(Z);
    v.truncate(0);
    println!("after truncate0 len={{}} drops={{}}", v.len(), drops());
    v.push(Z);
    v.push(Z);
    println!("repushed len={{}} drops={{}}", v.len(), drops());
    v.truncate(1);
    println!("after truncate1 len={{}} drops={{}}", v.len(), drops());
    drop(v);
    println!("final drops={{}}", drops());
}}
"#
        ),
        "after truncate0 len=0 drops=3\nrepushed len=2 drops=3\nafter truncate1 len=1 drops=4\nfinal drops=5\n",
    );
}

#[test]
fn push_built_zst_clear_drops_all() {
    assert_both(
        "push-clear",
        &format!(
            r#"{Z_DEF}fn main() {{
    let mut v: Vec<Z> = Vec::new();
    v.push(Z);
    v.push(Z);
    v.push(Z);
    v.clear();
    println!("after clear len={{}} drops={{}}", v.len(), drops());
    drop(v);
    println!("final drops={{}}", drops());
}}
"#
        ),
        "after clear len=0 drops=3\nfinal drops=3\n",
    );
}

#[test]
fn push_built_zst_partial_drain_drops_exact_mir() {
    // The MIR configuration's drop totals are exact: the
    // yielded elements drop in the loop and the real
    // drain destructor drops the un-yielded remainder.
    // (The default configuration's modelled drain
    // destructor drops one fewer -- the remainder named
    // in the module comment -- so only the MIR run is
    // pinned here.)
    assert_mir_run(
        "push-partial-drain",
        &format!(
            r#"{Z_DEF}fn main() {{
    let mut v: Vec<Z> = Vec::new();
    v.push(Z);
    v.push(Z);
    v.push(Z);
    v.push(Z);
    {{
        let d = v.drain(1..3);
        for x in d {{
            drop(x);
        }}
    }}
    println!("after partial drain len={{}} drops={{}}", v.len(), drops());
    drop(v);
    println!("final drops={{}}", drops());
}}
"#
        ),
        0,
        "after partial drain len=2 drops=2\nfinal drops=4\n",
        "",
    );
}

#[test]
fn push_built_zst_partial_drain_completes_default() {
    // The default configuration completes the drain and
    // leaves the vector at the range start; its drop
    // total for this shape is the remainder named in the
    // module comment and is not pinned.
    assert_default_run(
        "push-partial-drain-default",
        &format!(
            r#"{Z_DEF}fn main() {{
    let mut v: Vec<Z> = Vec::new();
    v.push(Z);
    v.push(Z);
    v.push(Z);
    v.push(Z);
    {{
        let d = v.drain(1..3);
        for x in d {{
            drop(x);
        }}
    }}
    println!("after partial drain len={{}}", v.len());
}}
"#
        ),
        0,
        "after partial drain len=2\n",
        "",
    );
}

#[test]
fn push_built_zst_full_drain_drops_all() {
    assert_both(
        "push-full-drain",
        &format!(
            r#"{Z_DEF}fn main() {{
    let mut v: Vec<Z> = Vec::new();
    v.push(Z);
    v.push(Z);
    v.push(Z);
    let n = v.drain(..).count();
    println!("full drain count={{}} len={{}} drops={{}}", n, v.len(), drops());
    drop(v);
    println!("final drops={{}}", drops());
}}
"#
        ),
        "full drain count=3 len=0 drops=3\nfinal drops=3\n",
    );
}

#[test]
fn push_built_zst_split_off_drops_nothing_yet() {
    assert_both(
        "push-split-off",
        &format!(
            r#"{Z_DEF}fn main() {{
    let mut v: Vec<Z> = Vec::new();
    v.push(Z);
    v.push(Z);
    v.push(Z);
    let w = v.split_off(2);
    println!("split: v={{}} w={{}} drops={{}}", v.len(), w.len(), drops());
    drop(v);
    drop(w);
    println!("final drops={{}}", drops());
}}
"#
        ),
        "split: v=2 w=1 drops=0\nfinal drops=3\n",
    );
}

#[test]
fn push_built_zst_retain_drops_removed() {
    assert_both(
        "push-retain",
        &format!(
            r#"{Z_DEF}fn main() {{
    let mut v: Vec<Z> = Vec::new();
    v.push(Z);
    v.push(Z);
    v.push(Z);
    let mut n = 0;
    v.retain(|_| {{
        n += 1;
        n < 2
    }});
    println!("retain len={{}} drops={{}}", v.len(), drops());
    drop(v);
    println!("final drops={{}}", drops());
}}
"#
        ),
        "retain len=1 drops=2\nfinal drops=3\n",
    );
}

#[test]
fn macro_built_zst_truncate_control() {
    assert_both(
        "macro-truncate",
        &format!(
            r#"{Z_DEF}fn main() {{
    let mut v = vec![Z, Z, Z];
    println!("len={{}}", v.len());
    v.truncate(1);
    println!("after truncate len={{}} drops={{}}", v.len(), drops());
    drop(v);
    println!("final drops={{}}", drops());
}}
"#
        ),
        "len=3\nafter truncate len=1 drops=2\nfinal drops=3\n",
    );
}

#[test]
fn push_built_unit_truncate_and_full_drain() {
    assert_both(
        "unit-truncate-drain",
        r#"fn main() {
    let mut v: Vec<()> = Vec::new();
    v.push(());
    v.push(());
    v.push(());
    println!("len={}", v.len());
    v.truncate(1);
    println!("after truncate len={}", v.len());
    v.push(());
    v.push(());
    println!("full drain count={} len={}", v.drain(..).count(), v.len());
    v.push(());
    v.push(());
    v.clear();
    println!("after clear len={}", v.len());
}
"#,
        "len=3\nafter truncate len=1\nfull drain count=3 len=0\nafter clear len=0\n",
    );
}

#[test]
fn push_built_unit_partial_drain_completes() {
    // Completion and the resulting length are pinned in
    // both configurations; the yielded count of a
    // nonzero-start zero-sized drain is the remainder
    // named in the module comment and is not pinned.
    assert_both(
        "unit-partial-drain",
        r#"fn main() {
    let mut v: Vec<()> = Vec::new();
    v.push(());
    v.push(());
    v.push(());
    v.push(());
    {
        let d = v.drain(1..3);
        for _ in d {}
    }
    println!("after partial drain len={}", v.len());
}
"#,
        "after partial drain len=2\n",
    );
}

#[test]
fn push_built_zst_extend_then_truncate() {
    assert_both(
        "extend-truncate",
        &format!(
            r#"{Z_DEF}fn main() {{
    let mut u: Vec<Z> = Vec::new();
    u.extend([Z, Z, Z]);
    u.truncate(2);
    println!("extend+trunc len={{}} drops={{}}", u.len(), drops());
    drop(u);
    println!("final drops={{}}", drops());
}}
"#
        ),
        "extend+trunc len=2 drops=1\nfinal drops=3\n",
    );
}

#[test]
fn push_built_zst_resize_with_then_truncate() {
    assert_both(
        "resize-truncate",
        &format!(
            r#"{Z_DEF}fn main() {{
    let mut w: Vec<Z> = Vec::new();
    w.push(Z);
    w.push(Z);
    w.resize_with(4, || Z);
    println!("resize len={{}}", w.len());
    w.truncate(1);
    println!("after trunc drops={{}}", drops());
    drop(w);
    println!("final drops={{}}", drops());
}}
"#
        ),
        "resize len=4\nafter trunc drops=3\nfinal drops=4\n",
    );
}

#[test]
fn sized_drop_vec_truncate_with_spare_capacity() {
    // The sized sibling at the same seam: a push-built
    // buffer has spare capacity, so the block has no
    // whole value, and the per-element glue sessions the
    // truncate shim issues read their one element through
    // the block's per-element reading.
    assert_both(
        "sized-truncate",
        r#"use std::sync::atomic::{AtomicUsize, Ordering};
static DROPS: AtomicUsize = AtomicUsize::new(0);
struct W(u8);
impl Drop for W {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::SeqCst);
    }
}
fn main() {
    let mut v: Vec<W> = Vec::new();
    v.push(W(1));
    v.push(W(2));
    v.push(W(3));
    println!("len={} drops={}", v.len(), DROPS.load(Ordering::SeqCst));
    v.truncate(1);
    println!("after truncate len={} drops={}", v.len(), DROPS.load(Ordering::SeqCst));
    drop(v);
    println!("final drops={}", DROPS.load(Ordering::SeqCst));
}
"#,
        "len=3 drops=0\nafter truncate len=1 drops=2\nfinal drops=3\n",
    );
}
