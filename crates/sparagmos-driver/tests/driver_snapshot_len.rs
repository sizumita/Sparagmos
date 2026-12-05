//! Slices, drop glue, clones and iterators over a
//! storage-less vector buffer under the MIR sysroot: the
//! consumers of the buffer's value-tree snapshot read the
//! vector's current length, not the snapshot's stored
//! count.
//!
//! A macro-built `Vec` of zero-sized elements never
//! allocates: under the MIR sysroot its construction
//! leaves the buffer pointer denoting a fat pointer
//! *value* -- the snapshot of the boxed array the unsize
//! coercion formed, whose own base is the dangling address
//! the element layout denotes and whose carried length is
//! the construction count. The vector aggregate itself
//! (the `RawVec` plus the length slot) records the live
//! length, which a real-body `pop`, `truncate` or
//! `set_len` then moves. Consumers that read the buffer's
//! elements through the snapshot must therefore take the
//! count from the aggregate's length slot and the elements
//! from the snapshot's own element reading, whose slots
//! are the elided-store slots of a buffer that was never
//! stored anywhere.
//!
//! Before this, the slice readings handed the aggregate's
//! two bookkeeping fields out as its elements (a slice
//! over such a buffer reported length 2 for any length
//! above 2), the drop glue enumerated the same fields
//! after a `pop` (running the element destructor once per
//! field instead of once per remaining element), the
//! modelled `Clone` cloned the fields as elements, a
//! sub-slice projection in a slice pattern (the shape
//! `slice::split_first` and its siblings take) windowed
//! the fields, and the drop glue of a boxed slice over
//! such a buffer could not project through the snapshot
//! at all. Each is pinned below, in the MIR configuration
//! against the exact native output, with the default
//! configuration held to the same output.
//!
//! The MIR sysroot is a host artifact, not a repo one:
//! the tests locate it through `SPARAGMOS_MIR_SYSROOT`,
//! falling back to `~/sysroot-mir-1.100.0-rel`, and skip
//! when it is absent (CI has none, and its behaviour
//! must stay the default one). The default-configuration
//! tests need no sysroot and always run.
//!
//! One neighbouring behaviour stays open and is not
//! pinned here: truncating a *push-built* zero-sized
//! vector under the MIR sysroot stops on a projection
//! past the end of the buffer's stored value (the buffer
//! there is a real allocation, not a snapshot; the
//! failure is the base's own and predates this family).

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
        "sparagmos-driver-snapshotlen-{}-{tag}",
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

/// The drop-counter prelude the drop tests share.
const DROP_PRELUDE: &str = r#"use std::sync::atomic::{AtomicUsize, Ordering};
static DROPS: AtomicUsize = AtomicUsize::new(0);
#[derive(Clone)]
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
fn macro_zst_slice_lengths_zero_to_six() {
    assert_both(
        "snaplen-lengths",
        r#"fn main() {
    let v0: Vec<()> = vec![];
    println!("n=0 index={} iter={}", (&v0[..]).len(), v0.iter().count());
    let v1: Vec<()> = vec![()];
    println!("n=1 index={} iter={}", (&v1[..]).len(), v1.iter().count());
    let v2: Vec<()> = vec![(), ()];
    println!("n=2 index={} iter={}", (&v2[..]).len(), v2.iter().count());
    let v3: Vec<()> = vec![(), (), ()];
    println!("n=3 index={} iter={}", (&v3[..]).len(), v3.iter().count());
    let v4: Vec<()> = vec![(), (), (), ()];
    println!("n=4 index={} iter={}", (&v4[..]).len(), v4.iter().count());
    let v5: Vec<()> = vec![(), (), (), (), ()];
    println!("n=5 index={} iter={}", (&v5[..]).len(), v5.iter().count());
    let v6: Vec<()> = vec![(), (), (), (), (), ()];
    println!("n=6 index={} iter={}", (&v6[..]).len(), v6.iter().count());
}
"#,
        "n=0 index=0 iter=0\nn=1 index=1 iter=1\nn=2 index=2 iter=2\nn=3 index=3 iter=3\nn=4 index=4 iter=4\nn=5 index=5 iter=5\nn=6 index=6 iter=6\n",
    );
}

#[test]
fn macro_zst_repeat_and_list_forms() {
    assert_both(
        "snaplen-forms",
        r#"struct Z;
fn main() {
    let v: Vec<()> = vec![(); 4];
    println!("repeat index={} iter={}", (&v[..]).len(), v.iter().count());
    let w: Vec<Z> = vec![Z, Z, Z, Z];
    println!("list index={} iter={}", (&w[..]).len(), w.iter().count());
    let u: Vec<()> = Vec::from([(), (), ()]);
    println!("from-array index={} iter={}", (&u[..]).len(), u.iter().count());
}
"#,
        "repeat index=4 iter=4\nlist index=4 iter=4\nfrom-array index=3 iter=3\n",
    );
}

#[test]
fn macro_zst_ranges_and_slice_views() {
    assert_both(
        "snaplen-ranges",
        r#"fn main() {
    let v: Vec<()> = vec![(), (), (), ()];
    println!("range 1.. len={}", (&v[1..]).len());
    println!("range ..3 len={}", (&v[..3]).len());
    println!("get len={}", v.get(..).map(|s| s.len()).unwrap_or(999));
    println!("first={:?} last={:?}", v.first(), v.last());
    println!("split_first={:?}", v.split_first().map(|(_, rest)| rest.len()));
    println!("split_last={:?}", v.split_last().map(|(_, rest)| rest.len()));
    println!("chunks={} windows={}", v.chunks(2).count(), v.windows(2).count());
}
"#,
        "range 1.. len=3\nrange ..3 len=3\nget len=4\nfirst=Some(()) last=Some(())\nsplit_first=Some(3)\nsplit_last=Some(3)\nchunks=2 windows=3\n",
    );
}

#[test]
fn macro_zst_slice_through_fn_args() {
    assert_both(
        "snaplen-fnargs",
        r#"fn flen(s: &[()]) -> usize {
    s.len()
}
fn fcount(s: &[()]) -> usize {
    s.iter().count()
}
fn main() {
    let v: Vec<()> = vec![(), (), (), ()];
    println!(
        "flen index={} flen deref={} fcount={}",
        flen(&v[..]),
        flen(&*v),
        fcount(&*v)
    );
}
"#,
        "flen index=4 flen deref=4 fcount=4\n",
    );
}

#[test]
fn macro_zst_drop_after_pop() {
    assert_both(
        "snaplen-drop-pop",
        &format!(
            r#"{DROP_PRELUDE}fn main() {{
    {{
        let mut v: Vec<Z> = vec![Z, Z, Z, Z];
        println!("index={{}} iter={{}}", (&v[..]).len(), v.iter().count());
        let p = v.pop();
        println!("after pop len={{}} index={{}}", v.len(), (&v[..]).len());
        drop(p);
        println!("drops={{}}", drops());
    }}
    println!("final drops={{}}", drops());
}}
"#
        ),
        "index=4 iter=4\nafter pop len=3 index=3\ndrops=1\nfinal drops=4\n",
    );
}

#[test]
fn macro_zst_drop_after_truncate() {
    assert_both(
        "snaplen-drop-truncate",
        &format!(
            r#"{DROP_PRELUDE}fn main() {{
    let mut v: Vec<Z> = vec![Z, Z, Z, Z, Z];
    v.truncate(2);
    println!("after truncate drops={{}} len={{}}", drops(), v.len());
    drop(v);
    println!("final drops={{}}", drops());
    let mut w: Vec<Z> = vec![Z, Z, Z];
    w.truncate(0);
    println!("truncate0 drops={{}} len={{}}", drops(), w.len());
    drop(w);
    println!("all drops={{}}", drops());
}}
"#
        ),
        "after truncate drops=3 len=2\nfinal drops=5\ntruncate0 drops=8 len=0\nall drops=8\n",
    );
}

#[test]
fn macro_zst_slice_and_drop_after_churn() {
    assert_both(
        "snaplen-churn",
        &format!(
            r#"{DROP_PRELUDE}fn main() {{
    let mut v: Vec<Z> = vec![Z, Z, Z, Z];
    let p = v.pop();
    drop(p);
    let p = v.pop();
    drop(p);
    println!("len={{}} drops={{}}", v.len(), drops());
    println!("index len={{}} iter={{}}", (&v[..]).len(), v.iter().count());
    v.push(Z);
    println!("after push len={{}} index len={{}}", v.len(), (&v[..]).len());
    drop(v);
    println!("final drops={{}}", drops());
}}
"#
        ),
        "len=2 drops=2\nindex len=2 iter=2\nafter push len=3 index len=3\nfinal drops=5\n",
    );
}

#[test]
fn clone_of_popped_macro_vec() {
    assert_both(
        "snaplen-clone",
        &format!(
            r#"{DROP_PRELUDE}fn main() {{
    let mut v: Vec<Z> = vec![Z, Z, Z, Z];
    let p = v.pop();
    drop(p);
    let c = v.clone();
    println!(
        "clone len={{}} index={{}} iter={{}}",
        c.len(),
        (&c[..]).len(),
        c.iter().count()
    );
    drop(c);
    println!("drops={{}}", drops());
    drop(v);
    println!("final drops={{}}", drops());
    let w: Vec<Z> = vec![Z, Z, Z, Z];
    let c2 = w.clone();
    println!("unpopped clone len={{}} index={{}}", c2.len(), (&c2[..]).len());
    drop(c2);
    drop(w);
    println!("all drops={{}}", drops());
}}
"#
        ),
        "clone len=3 index=3 iter=3\ndrops=4\nfinal drops=7\nunpopped clone len=4 index=4\nall drops=15\n",
    );
}

#[test]
fn into_iter_partial_consumption_drops() {
    assert_both(
        "snaplen-intoiter",
        &format!(
            r#"{DROP_PRELUDE}fn main() {{
    let v: Vec<Z> = vec![Z, Z, Z, Z, Z];
    let mut it = v.into_iter();
    println!("len0={{}}", it.len());
    let a = it.next();
    println!("after1 len={{}} drops={{}}", it.len(), drops());
    drop(a);
    let b = it.next();
    drop(b);
    println!("after2 len={{}} drops={{}}", it.len(), drops());
    println!("count rest={{}}", it.count());
    println!("drops={{}}", drops());
}}
"#
        ),
        "len0=5\nafter1 len=4 drops=0\nafter2 len=3 drops=2\ncount rest=3\ndrops=5\n",
    );
}

#[test]
fn boxed_slice_of_macro_vec_drop() {
    assert_both(
        "snaplen-boxed",
        &format!(
            r#"{DROP_PRELUDE}fn main() {{
    let b: Box<[Z]> = vec![Z, Z, Z, Z, Z].into_boxed_slice();
    println!("boxed len={{}}", b.len());
    drop(b);
    println!("drops={{}}", drops());
}}
"#
        ),
        "boxed len=5\ndrops=5\n",
    );
}

#[test]
fn sized_macro_vec_pop_truncate_drop() {
    assert_both(
        "snaplen-sized",
        r#"use std::sync::atomic::{AtomicUsize, Ordering};
static DROPS: AtomicUsize = AtomicUsize::new(0);
struct S(u32);
impl Drop for S {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::SeqCst);
    }
}
fn drops() -> usize {
    DROPS.load(Ordering::SeqCst)
}
fn main() {
    let mut v: Vec<S> = vec![S(1), S(2), S(3), S(4)];
    println!("sum={}", v.iter().map(|s| s.0).sum::<u32>());
    let p = v.pop();
    println!("popped={:?} len={}", p.as_ref().map(|s| s.0), v.len());
    drop(p);
    v.truncate(1);
    println!("after truncate drops={} len={}", drops(), v.len());
    println!("index len={} first={}", (&v[..]).len(), v[0].0);
    drop(v);
    println!("final drops={}", drops());
}
"#,
        "sum=10\npopped=Some(4) len=3\nafter truncate drops=3 len=1\nindex len=1 first=1\nfinal drops=4\n",
    );
}

#[test]
fn macro_zst_split_views_after_pop() {
    assert_both(
        "snaplen-splits",
        &format!(
            r#"{DROP_PRELUDE}fn main() {{
    let mut v: Vec<Z> = vec![Z, Z, Z, Z, Z];
    let p = v.pop();
    drop(p);
    println!(
        "split_first rest={{}}",
        v.split_first().map(|(_, r)| r.len()).unwrap_or(999)
    );
    println!(
        "split_last rest={{}}",
        v.split_last().map(|(_, r)| r.len()).unwrap_or(999)
    );
    println!("chunks={{}}", v.chunks(2).count());
    println!("windows={{}}", v.windows(2).count());
    drop(v);
    println!("drops={{}}", drops());
}}
"#
        ),
        "split_first rest=3\nsplit_last rest=3\nchunks=2\nwindows=3\ndrops=5\n",
    );
}
