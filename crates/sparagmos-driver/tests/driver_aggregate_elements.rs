//! Element reads of a real-form `Vec` whose element type
//! is an aggregate with a pointer-carrying first component
//! (`Vec<U>`, `String`): under the MIR sysroot the elements
//! come back in their aggregate form, not in a degraded
//! scalar-led form read off the element's own fields.
//!
//! Three position-form collisions accounted for that
//! degradation, all in how a position's denomination is
//! judged when two readings of it agree in shape:
//!
//! - A fat pointer formed over a container's buffer (a
//!   `Vec<Vec<T>>` built by `box_assume_init_into_vec_unsafe`,
//!   whose buffer pointer walks the wrapper entries into
//!   element 0) denotes the container's elements from that
//!   position. The value at the position is element 0
//!   itself: a real-form `Vec` there reports its field
//!   count (always two) as its length, and a `String` there
//!   reports its byte length, and either can coincide with
//!   the fat length -- the direct reading then handed out
//!   the element's own contents as the container's
//!   elements. `fat_base_is_the_sequence` now declines the
//!   direct reading for a real-form vector outright (its
//!   fields are bookkeeping, never elements), and for a
//!   byte sequence at an entered element position of a
//!   live allocation (a projection that steps into the
//!   element through wrapper fields after selecting it).
//! - An element block demoted into the handle table holds
//!   its elements as a flat tuple. A projection formed in
//!   the block's byte denomination carries the slot step
//!   in front of the element step; over the flat tuple the
//!   pair double-descends (the slot step takes element 0,
//!   the element step walks into it). The projected read
//!   over a demoted element block collapses the pair to
//!   the element step alone.
//! - A grown vector's buffer pointer is spelled at its
//!   first element (slot step, then element step). The
//!   whole-value element extraction for a real-form vector
//!   read the value at that position -- the first element
//!   -- and handed out its fields as the elements whenever
//!   the element was an aggregate; the base-position retry
//!   never judged it because the read did not fail. For a
//!   raw element block the extraction now reads the
//!   block's element sequence through the sequence
//!   accessor instead.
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
        "sparagmos-driver-aggregate-elements-{}-{tag}",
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
    assert_default_run(&format!("{tag}-default"), src, 0, stdout, "");
    assert_mir_run(&format!("{tag}-mir"), src, 0, stdout, "");
}

/// A `Vec<Vec<u32>>` from `vec!`: consuming iteration
/// (the return crossing of `box_assume_init_into_vec_unsafe`,
/// whose buffer pointer enters element 0 through the
/// `MaybeUninit` / `ManuallyDrop` wrapper fields), indexing,
/// and shared iteration.
const VEC_VEC_GUEST: &str = r#"fn main() {
    let v: Vec<Vec<u32>> = vec![vec![1, 2], vec![3], vec![]];
    let mut it = v.into_iter();
    while let Some(inner) = it.next() {
        println!("inner len={} sum={}", inner.len(), inner.iter().sum::<u32>());
    }
    let w: Vec<Vec<u32>> = vec![vec![10, 20], vec![30]];
    println!("v0 len={} v0[1]={}", w[0].len(), w[0][1]);
    println!("v1 len={}", w[1].len());
    for inner in &w {
        println!("ref inner len={}", inner.len());
    }
    println!("done");
}
"#;

#[test]
fn vec_of_vec_element_reads() {
    assert_both(
        "vecvec",
        VEC_VEC_GUEST,
        "inner len=2 sum=3\ninner len=1 sum=3\ninner len=0 sum=0\nv0 len=2 v0[1]=20\nv1 len=1\nref inner len=2\nref inner len=1\ndone\n",
    );
}

/// A `Vec<String>` from `vec!`: consuming iteration and
/// indexing. The first element's byte length agrees with
/// the outer length, the collision the direct reading
/// claimed.
const VEC_STRING_GUEST: &str = r#"fn main() {
    let v: Vec<String> = vec![String::from("ab"), String::from("cde")];
    for s in v {
        println!("s={} len={}", s, s.len());
    }
    let w: Vec<String> = vec![String::from("ab"), String::from("cde")];
    println!("v0={} len={}", w[0], w[0].len());
    println!("done");
}
"#;

#[test]
fn vec_of_string_element_reads() {
    assert_both(
        "vecstr",
        VEC_STRING_GUEST,
        "s=ab len=2\ns=cde len=3\nv0=ab len=2\ndone\n",
    );
}

/// Aggregate elements of a vector grown by `push`: the
/// buffer is a raw element block (its elements written
/// through raw pointers by the real `push` bodies), the
/// buffer pointer is spelled at its first element, and a
/// demoted block's flat element tuple is read through
/// slot-plus-element projections.
const PUSH_BUILT_GUEST: &str = r#"fn main() {
    let mut v: Vec<Vec<u32>> = Vec::new();
    v.push(vec![1, 2]);
    v.push(vec![3]);
    let mut it = v.into_iter();
    while let Some(inner) = it.next() {
        println!("inner len={} sum={}", inner.len(), inner.iter().sum::<u32>());
    }
    let mut w: Vec<String> = Vec::new();
    w.push(String::from("hello"));
    println!("v0={} len={}", w[0], w[0].len());
    println!("done");
}
"#;

#[test]
fn push_built_aggregate_elements() {
    assert_both(
        "pushbuilt",
        PUSH_BUILT_GUEST,
        "inner len=2 sum=3\ninner len=1 sum=3\nv0=hello len=5\ndone\n",
    );
}

/// A nested collect round-trip and nested consuming
/// loops over `Vec<Vec<u32>>`.
const COLLECT_NESTED_GUEST: &str = r#"fn main() {
    let src: Vec<Vec<u32>> = vec![vec![1], vec![2, 3]];
    let v: Vec<Vec<u32>> = src.into_iter().collect();
    println!("outer len={}", v.len());
    for inner in &v {
        println!("inner len={}", inner.len());
    }
    let w: Vec<Vec<u32>> = vec![vec![7, 8], vec![9]];
    for inner in w {
        let mut s = 0;
        for x in inner {
            s += x;
        }
        println!("sum={}", s);
    }
    println!("done");
}
"#;

#[test]
fn collect_and_nested_iteration() {
    assert_both(
        "collectnested",
        COLLECT_NESTED_GUEST,
        "outer len=2\ninner len=1\ninner len=2\nsum=15\nsum=9\ndone\n",
    );
}
