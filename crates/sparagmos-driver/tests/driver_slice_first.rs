//! Slice-pattern accessors (`slice::first` and its family)
//! under the MIR sysroot: the pattern steps the standard
//! library's own bodies form over a vector's buffer.
//!
//! `first`, `last`, `split_first`, `split_last` and their
//! `mut` siblings are slice patterns in the real bodies
//! (`[first, ..]`, `[.., last]`, `[first, rest @ ..]`,
//! `[rest @ .., last]`). In the MIR configuration every
//! Vec shape (literal-built, push-built, collect-built)
//! stopped in them, each at a different layer of the same
//! formation:
//!
//! - A constant-index or sub-slice step through the fat
//!   dereference onto a vector in its real aggregate form
//!   was applied to the aggregate itself -- its fields are
//!   the vector's bookkeeping, not its elements -- where a
//!   variable index step already redirected to the buffer
//!   block the vector's pointer denotes. `first` read the
//!   aggregate as an element, `last` indexed past it, and
//!   `first_mut` wrote into it, silently corrupting the
//!   vector. Both pattern steps now take the variable
//!   step's redirection, judged by the held value's real
//!   aggregate form.
//! - A position the buffer pointer spells inside the
//!   block (a grown vector's pointer is spelled at element
//!   0) followed by a step that continues in the block's
//!   flat sequence -- a second index, a window, a nested
//!   window, or a byte displacement priced by pointer
//!   arithmetic -- was descended into the element stored
//!   at the first position instead: a scalar element
//!   reported length 1 and a window past it panicked, an
//!   iterator's advance landed inside an element, and a
//!   write through a split's remainder judged the window
//!   against the element's own shape. The block's readers
//!   and writers now compose such pairs against the flat
//!   sequence, under the same judgement the two-index case
//!   already kept: the pair flattens unless the element
//!   stored at the position is itself a sequence the
//!   second step ranges over, judged by the block's
//!   recorded denomination and the stored value's shape.
//! - A window step at the head of an element write
//!   declined to the handle fiction, whose uninitialised
//!   seed shadowed a memory-resident block behind holes;
//!   the write now composes the window with the step that
//!   follows it and stays in the block's memory.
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
        "sparagmos-driver-slicefirst-{}-{tag}",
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

#[test]
fn first_push_built() {
    assert_both(
        "first-push-built",
        r#"fn main() {
    let mut v: Vec<i32> = Vec::new();
    v.push(10); v.push(20); v.push(30);
    println!("first={:?}", v.first());
}
"#,
        "first=Some(10)\n",
    );
}

#[test]
fn first_literal_built() {
    assert_both(
        "first-literal-built",
        r#"fn main() {
    let v: Vec<i32> = vec![10, 20, 30];
    println!("first={:?}", v.first());
}
"#,
        "first=Some(10)\n",
    );
}

#[test]
fn first_collect_built() {
    assert_both(
        "first-collect-built",
        r#"fn main() {
    let v: Vec<i32> = (0..3).map(|i| (i + 1) * 10).collect();
    println!("first={:?}", v.first());
}
"#,
        "first=Some(10)\n",
    );
}

#[test]
fn last_push_built() {
    assert_both(
        "last-push-built",
        r#"fn main() {
    let mut v: Vec<i32> = Vec::new();
    v.push(10); v.push(20); v.push(30);
    println!("last={:?}", v.last());
}
"#,
        "last=Some(30)\n",
    );
}

#[test]
fn split_first_rest() {
    assert_both(
        "split-first-rest",
        r#"fn main() {
    let mut v: Vec<i32> = Vec::new();
    v.push(10); v.push(20); v.push(30);
    match v.split_first() {
        Some((f, rest)) => println!("f={} rest={:?} restlen={} rsum={}", f, rest, rest.len(), rest.iter().sum::<i32>()),
        None => println!("none"),
    }
}
"#,
        "f=10 rest=[20, 30] restlen=2 rsum=50\n",
    );
}

#[test]
fn split_last_rest() {
    assert_both(
        "split-last-rest",
        r#"fn main() {
    let mut v: Vec<i32> = Vec::new();
    v.push(10); v.push(20); v.push(30);
    match v.split_last() {
        Some((l, rest)) => println!("l={} rest={:?} restlen={}", l, rest, rest.len()),
        None => println!("none"),
    }
}
"#,
        "l=30 rest=[10, 20] restlen=2\n",
    );
}

#[test]
fn first_mut_writes_element() {
    assert_both(
        "first-mut-writes-element",
        r#"fn main() {
    let mut v: Vec<i32> = Vec::new();
    v.push(10); v.push(20); v.push(30);
    if let Some(f) = v.first_mut() { *f = 99; }
    println!("v={:?}", v);
}
"#,
        "v=[99, 20, 30]\n",
    );
}

#[test]
fn last_mut_writes_element() {
    assert_both(
        "last-mut-writes-element",
        r#"fn main() {
    let mut v: Vec<i32> = Vec::new();
    v.push(10); v.push(20); v.push(30);
    if let Some(l) = v.last_mut() { *l = 99; }
    println!("v={:?}", v);
}
"#,
        "v=[10, 20, 99]\n",
    );
}

#[test]
fn split_first_mut_writes() {
    assert_both(
        "split-first-mut-writes",
        r#"fn main() {
    let mut v: Vec<i32> = Vec::new();
    v.push(10); v.push(20); v.push(30);
    if let Some((f, rest)) = v.split_first_mut() {
        *f = 99;
        rest[0] = 88;
    }
    println!("v={:?}", v);
}
"#,
        "v=[99, 88, 30]\n",
    );
}

#[test]
fn split_mut_sequence_push_built() {
    assert_both(
        "split-mut-sequence-push-built",
        r#"fn main() {
    let mut v: Vec<i32> = Vec::new();
    v.push(10); v.push(20); v.push(30);
    if let Some((f, rest)) = v.split_first_mut() { *f = 99; rest[0] = 88; }
    println!("v={:?}", v);
    if let Some((l, rest)) = v.split_last_mut() { *l = 77; rest[1] = 66; }
    println!("v={:?}", v);
}
"#,
        "v=[99, 88, 30]\nv=[99, 66, 77]\n",
    );
}

#[test]
fn first_string_elements() {
    assert_both(
        "first-string-elements",
        r#"fn main() {
    let v: Vec<String> = vec!["one".to_string(), "two".to_string()];
    println!("first={:?} last={:?}", v.first(), v.last());
}
"#,
        "first=Some(\"one\") last=Some(\"two\")\n",
    );
}

#[test]
fn first_pair_elements() {
    assert_both(
        "first-pair-elements",
        r#"fn main() {
    let v: Vec<(i32, i32)> = vec![(1, 2), (3, 4)];
    println!("first={:?} last={:?}", v.first(), v.last());
}
"#,
        "first=Some((1, 2)) last=Some((3, 4))\n",
    );
}

#[test]
fn empty_and_single() {
    assert_both(
        "empty-and-single",
        r#"fn main() {
    let e: Vec<i32> = Vec::new();
    println!("ef={:?} el={:?} esf={:?}", e.first(), e.last(), e.split_first());
    let s: Vec<i32> = vec![7];
    match s.split_first() {
        Some((f, rest)) => println!("f={} restlen={} rest={:?}", f, rest.len(), rest),
        None => println!("none"),
    }
    match s.split_last() {
        Some((l, rest)) => println!("l={} restlen={}", l, rest.len()),
        None => println!("none"),
    }
}
"#,
        "ef=None el=None esf=None\nf=7 restlen=0 rest=[]\nl=7 restlen=0\n",
    );
}

#[test]
fn array_slice_accessors() {
    assert_both(
        "array-slice-accessors",
        r#"fn main() {
    let a: [i32; 3] = [10, 20, 30];
    println!("first={:?} last={:?}", a.first(), a.last());
    match a.split_first() {
        Some((f, rest)) => println!("f={} rest={:?}", f, rest),
        None => println!("none"),
    }
    let s: &[i32] = &a;
    println!("sfirst={:?}", s.first());
}
"#,
        "first=Some(10) last=Some(30)\nf=10 rest=[20, 30]\nsfirst=Some(10)\n",
    );
}

#[test]
fn subslice_accessors() {
    assert_both(
        "subslice-accessors",
        r#"fn main() {
    let v: Vec<i32> = vec![10, 20, 30, 40];
    let sub: &[i32] = &v[1..];
    println!("sub first={:?} last={:?}", sub.first(), sub.last());
    let head: &[i32] = &v[..2];
    println!("head first={:?} last={:?}", head.first(), head.last());
}
"#,
        "sub first=Some(20) last=Some(40)\nhead first=Some(10) last=Some(20)\n",
    );
}

#[test]
fn rest_of_rest() {
    assert_both(
        "rest-of-rest",
        r#"fn main() {
    let mut v: Vec<i32> = Vec::new();
    v.push(10); v.push(20); v.push(30);
    let (_, rest) = v.split_first().unwrap();
    println!("p0={:?} p1={:?}", rest.first(), rest.last());
    let s: &[i32] = &rest[1..];
    println!("s={:?}", s);
    let whole: &[i32] = &rest[..];
    println!("w={:?}", whole);
}
"#,
        "p0=Some(20) p1=Some(30)\ns=[30]\nw=[20, 30]\n",
    );
}

#[test]
fn handwritten_patterns() {
    assert_both(
        "handwritten-patterns",
        r#"fn main() {
    let v: Vec<i32> = vec![10, 20, 30];
    let s: &[i32] = &v;
    if let [f, ..] = s { println!("f={}", f); }
    if let [.., l] = s { println!("l={}", l); }
    if let [f, rest @ ..] = s { println!("f={} restlen={}", f, rest.len()); }
    if let [rest @ .., l] = s { println!("l={} restlen={}", l, rest.len()); }
}
"#,
        "f=10\nl=30\nf=10 restlen=2\nl=30 restlen=2\n",
    );
}

#[test]
fn as_slice_and_get() {
    assert_both(
        "as-slice-and-get",
        r#"fn main() {
    let v: Vec<i32> = vec![10, 20, 30];
    let s: &[i32] = v.as_slice();
    println!("first={:?} get0={:?} get5={:?}", s.first(), s.get(0), s.get(5));
}
"#,
        "first=Some(10) get0=Some(10) get5=None\n",
    );
}

#[test]
fn chunks_and_windows() {
    assert_both(
        "chunks-and-windows",
        r#"fn main() {
    let v: Vec<i32> = vec![10, 20, 30, 40];
    let chunks: Vec<&[i32]> = v.chunks(2).collect();
    println!("chunks={:?}", chunks);
    let windows: Vec<&[i32]> = v.windows(2).collect();
    println!("windows={:?}", windows);
}
"#,
        "chunks=[[10, 20], [30, 40]]\nwindows=[[10, 20], [20, 30], [30, 40]]\n",
    );
}

#[test]
fn str_bytes_first() {
    assert_both(
        "str-bytes-first",
        r#"fn main() {
    let s = String::from("hi");
    println!("b0={:?} bf={:?}", s.as_bytes().get(0), s.as_bytes().first());
}
"#,
        "b0=Some(104) bf=Some(104)\n",
    );
}

#[test]
fn rest_iteration_forms() {
    assert_both(
        "rest-iteration-forms",
        r#"fn main() {
    let mut v: Vec<i32> = Vec::new();
    v.push(10); v.push(20); v.push(30);
    let (_, rest) = v.split_first().unwrap();
    for x in rest.iter() { println!("x={}", x); }
    println!("dbg={:?}", rest);
}
"#,
        "x=20\nx=30\ndbg=[20, 30]\n",
    );
}
