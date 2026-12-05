//! Bulk element copies and whole-sequence reads of
//! multi-field aggregate elements under the MIR sysroot:
//! the element denomination must cover the whole element
//! (all of its fields), on every path that writes or
//! reads the elements of a fresh buffer.
//!
//! A vector of pairs whose first field owns an allocation
//! is the canonical shape. Its buffer, written by real
//! `push` bodies, is denominated by the element type on
//! some accesses and by nothing but a width on others;
//! the paths that then move or read the elements whole --
//! the modelled `Clone`'s element extraction above all --
//! carry no type of their own. Before this, those paths
//! priced the buffer by its first element alone: the
//! extraction followed the base position into element 0
//! and handed out element 0's fields as the element list,
//! so the clone of a `Vec<(String, i32)>` held the first
//! pair's fields where its two pairs belonged, and the
//! second field of every copied element read back
//! uninitialised. Reads through slice and iterator
//! pointers over a push-built pair buffer failed the
//! same way from the other side: the (slot, element)
//! projection pair over the buffer's held sequence was
//! judged a nested array's two genuine levels whenever
//! the elements were themselves tuples, and the walk
//! descended into element 0 twice.
//!
//! Each case below is pinned in the MIR configuration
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
//! Two neighbouring behaviours stay open and are not
//! pinned here. A vector whose elements are themselves
//! arrays (`Vec<[[i32; 2]; 2]>`) still splices its
//! elements' rows into the buffer's flat sequence on
//! several read paths -- the shaped store that writes a
//! push's array value composes its lanes over the
//! block's sequence, and the byte-denominated fold
//! pricing of the array element record keeps the row
//! denomination alive; tuple-wrapped arrays (the
//! `pair_with_array_field` case below) are exact. And
//! the slice `Debug` of a push-built pair vector whose
//! buffer *grew* (a reallocation between the pushes)
//! stops on a displaced pointer read at the first
//! element the push after the growth wrote: the format
//! machinery walks a snapshot value tree that holds the
//! copied prefix only. The same slice over a
//! macro-built or capacity-reserved buffer is exact
//! (the `pair_slice_debug` case below).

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
        "sparagmos-driver-elemcopy-{}-{tag}",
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
fn clone_pair_string_first_field() {
    assert_both(
        "clone-pair-string-first",
        r#"fn main() {
    let v: Vec<(String, i32)> = vec![("one".to_string(), 1), ("two".to_string(), 2)];
    let w = v.clone();
    println!("{:?}", w);
    println!("idx: {} {} {} {}", w[0].0, w[0].1, w[1].0, w[1].1);
    for p in w.iter() {
        println!("iter: ({}, {})", p.0, p.1);
    }
}
"#,
        "[(\"one\", 1), (\"two\", 2)]\nidx: one 1 two 2\niter: (one, 1)\niter: (two, 2)\n",
    );
}

#[test]
fn clone_pair_alloc_last_and_middle() {
    assert_both(
        "clone-pair-alloc-positions",
        r#"fn main() {
    let a: Vec<(i32, String)> = vec![(1, "x".to_string()), (2, "y".to_string())];
    println!("a: {:?}", a.clone());
    let b: Vec<(i32, String, bool)> =
        vec![(1, "x".to_string(), true), (2, "y".to_string(), false)];
    println!("b: {:?}", b.clone());
    let s: Vec<(String, String)> =
        vec![("one".to_string(), "a".to_string()), ("two".to_string(), "b".to_string())];
    println!("s: {:?}", s.clone());
}
"#,
        "a: [(1, \"x\"), (2, \"y\")]\nb: [(1, \"x\", true), (2, \"y\", false)]\ns: [(\"one\", \"a\"), (\"two\", \"b\")]\n",
    );
}

#[test]
fn clone_triple_with_vec_field() {
    assert_both(
        "clone-triple-vec-field",
        r#"fn main() {
    let c: Vec<(Vec<u8>, u32, bool)> =
        vec![(vec![1, 2, 3], 7, true), (vec![4, 5], 8, false)];
    let c2 = c.clone();
    for (v, n, b) in &c2 {
        println!("c: {:?} {} {}", v, n, b);
    }
}
"#,
        "c: [1, 2, 3] 7 true\nc: [4, 5] 8 false\n",
    );
}

#[test]
fn nested_tuple_elements_clone() {
    assert_both(
        "nested-tuple-clone",
        r#"fn main() {
    let mut v: Vec<((i32, i32), i32)> = Vec::new();
    v.push(((1, 2), 3));
    v.push(((4, 5), 6));
    println!("idx: {} {} {} {} {} {}", v[0].0 .0, v[0].0 .1, v[0].1, v[1].0 .0, v[1].0 .1, v[1].1);
    println!("dbg: {:?}", v);
    let w = v.clone();
    println!("clone: {:?}", w);
    let d: Vec<(i32, (String, i32))> =
        vec![(1, ("x".to_string(), 9)), (2, ("y".to_string(), 10))];
    println!("d: {:?}", d.clone());
}
"#,
        "idx: 1 2 3 4 5 6\ndbg: [((1, 2), 3), ((4, 5), 6)]\nclone: [((1, 2), 3), ((4, 5), 6)]\nd: [(1, (\"x\", 9)), (2, (\"y\", 10))]\n",
    );
}

#[test]
fn pair_with_array_field_clone() {
    assert_both(
        "pair-array-field",
        r#"fn main() {
    let e: Vec<(i32, [i32; 2])> = vec![(1, [10, 20]), (2, [30, 40])];
    println!("e: {:?}", e.clone());
}
"#,
        "e: [(1, [10, 20]), (2, [30, 40])]\n",
    );
}

#[test]
fn pair_slice_bulk_paths() {
    assert_both(
        "pair-slice-bulk",
        r#"fn main() {
    let src: Vec<(String, i32)> = vec![("p".to_string(), 5), ("q".to_string(), 6)];
    let mut f: Vec<(String, i32)> = Vec::new();
    f.extend_from_slice(&src);
    println!("f: {:?}", f);
    let mut g: Vec<(String, i32)> = vec![("z".to_string(), 0)];
    g.clone_from(&src);
    println!("g: {:?}", g);
    let t = src.as_slice().to_vec();
    println!("t: {:?}", t);
}
"#,
        "f: [(\"p\", 5), (\"q\", 6)]\ng: [(\"p\", 5), (\"q\", 6)]\nt: [(\"p\", 5), (\"q\", 6)]\n",
    );
}

#[test]
fn pair_collect_and_extend_paths() {
    assert_both(
        "pair-collect-extend",
        r#"fn main() {
    let h: Vec<(String, i32)> = (0..3).map(|i| (format!("n{i}"), i)).collect();
    println!("h: {:?}", h);
    let keys = vec!["a".to_string(), "b".to_string()];
    let vals = vec![100, 200];
    let z: Vec<(String, i32)> =
        keys.iter().cloned().zip(vals.iter().cloned()).collect();
    println!("z: {:?}", z);
    let src: Vec<(String, i32)> = vec![("p".to_string(), 5), ("q".to_string(), 6)];
    let mut k: Vec<(String, i32)> = Vec::new();
    k.extend(src.iter().cloned());
    println!("k: {:?}", k);
}
"#,
        "h: [(\"n0\", 0), (\"n1\", 1), (\"n2\", 2)]\nz: [(\"a\", 100), (\"b\", 200)]\nk: [(\"p\", 5), (\"q\", 6)]\n",
    );
}

#[test]
fn push_built_pair_reads() {
    assert_both(
        "push-built-pair-reads",
        r#"fn main() {
    let mut v: Vec<(i32, i32)> = Vec::new();
    v.push((1, 10));
    v.push((2, 20));
    v.push((3, 30));
    println!("len={}", v.len());
    for i in 0..v.len() {
        println!("w{}=({}, {})", i, v[i].0, v[i].1);
    }
    for p in v.iter() {
        println!("({}, {})", p.0, p.1);
    }
    println!("elem: {:?}", v[1]);
}
"#,
        "len=3\nw0=(1, 10)\nw1=(2, 20)\nw2=(3, 30)\n(1, 10)\n(2, 20)\n(3, 30)\nelem: (2, 20)\n",
    );
}

#[test]
fn pair_slice_debug() {
    assert_both(
        "pair-slice-debug",
        r#"fn main() {
    let v: Vec<(i32, i32)> = vec![(1, 10), (2, 20), (3, 30)];
    println!("slice: {:?}", &v[..]);
    let mut w: Vec<(i32, i32)> = Vec::with_capacity(4);
    w.push((1, 10));
    w.push((2, 20));
    w.push((3, 30));
    println!("reserved: {:?}", &w[..]);
}
"#,
        "slice: [(1, 10), (2, 20), (3, 30)]\nreserved: [(1, 10), (2, 20), (3, 30)]\n",
    );
}
