//! `vec![...]` literals read back directly under the MIR
//! sysroot: the boxed array the macro builds, and the
//! denominations its buffer's reads are priced in.
//!
//! The macro stores the whole array value into the boxed
//! array's `MaybeUninit` union storage, and the vector the
//! real `box_assume_init_into_vec_unsafe` body returns is
//! translated to the modelled form at the return crossing
//! by reading the buffer's elements. Three denomination
//! gaps made that read-back hand out the wrong elements in
//! this configuration (the default configuration was
//! unaffected):
//!
//! - The union-field write that fills the box recorded the
//!   block's type only when the field's shape converted to
//!   a type through the scalar shapes alone: an array of
//!   tuples recorded nothing, so the buffer's reads fell
//!   back to the byte denomination and the translation
//!   handed out the elements' first bytes as elements
//!   (`vec![(11, 22), (33, 44)]` came back as the vector
//!   `[11, 0]`). Aggregate shapes now denominate as the
//!   tuple of their fields' denominations, the conversion
//!   the projection machinery already applied to the same
//!   shapes, so the write records the array type.
//! - A block that recorded a sequence type was denominated
//!   by the sequence's element type only for scalar
//!   elements; an aggregate element kept the whole-sequence
//!   denomination (one element, the whole stored array), so
//!   a by-value read of an array element and its Debug
//!   formatting stopped on the whole array where one
//!   element belonged. An element type the codec loads
//!   whole -- a scalar leaf, a tuple of such leaves, an
//!   array of such an element type -- now denominates the
//!   block's elements; any other aggregate keeps the
//!   stored-form denomination its consumers judge.
//! - The buffer pointer the vector's real form carries is
//!   spelled through the storage's wrapper layers (the
//!   box's slot step, the union's field, the wrapper's
//!   field, then the element step). The value at that
//!   position is element 0, an aggregate whose field count
//!   can agree with the fat length by coincidence; the
//!   direct reading took the element for the sequence
//!   itself and handed out its fields as the vector's
//!   elements (a `(String, i32)` element read back as the
//!   string and its capacity). An aggregate value at an
//!   element position entered that way, whose container's
//!   span covers the fat length, is now judged an element
//!   of that container, and the sibling reading prices the
//!   elements; a value that merely sits at a field of an
//!   element keeps the direct reading.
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
        "sparagmos-driver-veclit-{}-{tag}",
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
fn scalar_literal_readback() {
    assert_both(
        "scalar-literal-readback",
        r#"fn main() {
    let v: Vec<i32> = vec![10, 20, 30];
    println!("len={} cap={} v0={} v1={} v2={}", v.len(), v.capacity(), v[0], v[1], v[2]);
}
"#,
        "len=3 cap=3 v0=10 v1=20 v2=30\n",
    );
}

#[test]
fn string_literal_readback() {
    assert_both(
        "string-literal-readback",
        r#"fn main() {
    let v: Vec<String> = vec!["one".to_string(), "two".to_string()];
    println!("len={} v0={} v1={}", v.len(), v[0], v[1]);
}
"#,
        "len=2 v0=one v1=two\n",
    );
}

#[test]
fn pair_literal_debug() {
    assert_both(
        "pair-literal-debug",
        r#"fn main() {
    let v: Vec<(String, i32)> = vec![("one".to_string(), 1), ("two".to_string(), 2)];
    println!("{:?}", v);
}
"#,
        "[(\"one\", 1), (\"two\", 2)]\n",
    );
}

#[test]
fn pair_literal_fields() {
    assert_both(
        "pair-literal-fields",
        r#"fn main() {
    let v: Vec<(String, i32)> = vec![("one".to_string(), 1), ("two".to_string(), 2)];
    println!("e0.0={} e0.1={} e1.0={} e1.1={}", v[0].0, v[0].1, v[1].0, v[1].1);
}
"#,
        "e0.0=one e0.1=1 e1.0=two e1.1=2\n",
    );
}

#[test]
fn pair_literal_iteration() {
    assert_both(
        "pair-literal-iteration",
        r#"fn main() {
    let v: Vec<(String, i32)> = vec![("one".to_string(), 1), ("two".to_string(), 2)];
    for (s, n) in &v {
        println!("{}:{}", s, n);
    }
}
"#,
        "one:1\ntwo:2\n",
    );
}

#[test]
fn pair_literal_as_slice() {
    assert_both(
        "pair-literal-as-slice",
        r#"fn main() {
    let v: Vec<(String, i32)> = vec![("one".to_string(), 1), ("two".to_string(), 2)];
    let s = v.as_slice();
    println!("slice1={} {}", s[1].0, s[1].1);
}
"#,
        "slice1=two 2\n",
    );
}

#[test]
fn pair_literal_single_element() {
    assert_both(
        "pair-literal-single-element",
        r#"fn main() {
    let v: Vec<(String, i32)> = vec![("one".to_string(), 42)];
    println!("f1={}", v[0].1);
}
"#,
        "f1=42\n",
    );
}

#[test]
fn pair_literal_second_field() {
    assert_both(
        "pair-literal-second-field",
        r#"fn main() {
    let v: Vec<(String, i32)> = vec![("one".to_string(), 42), ("two".to_string(), 43)];
    println!("f1={}", v[1].1);
}
"#,
        "f1=43\n",
    );
}

/// MIR configuration only: the guest reads the string's
/// capacity to tell it apart from the pair's second field,
/// and the default configuration's abstract string model
/// does not track capacity (a pre-existing defect of that
/// configuration, recorded on the phase-2 issue).
#[test]
fn pair_literal_capacity_distinct() {
    assert_mir_run(
        "pair-literal-capacity-distinct",
        r#"fn main() {
    let mut s = String::with_capacity(16);
    s.push_str("one");
    let v: Vec<(String, i32)> = vec![(s, 42), ("two".to_string(), 43)];
    println!("e0: cap={} f1={}", v[0].0.capacity(), v[0].1);
    println!("e1: s={} f1={}", v[1].0, v[1].1);
}
"#,
        0,
        "e0: cap=16 f1=42\ne1: s=two f1=43\n",
        "",
    );
}

#[test]
fn revpair_literal_debug() {
    assert_both(
        "revpair-literal-debug",
        r#"fn main() {
    let v: Vec<(i32, String)> = vec![(1, "one".to_string()), (2, "two".to_string())];
    println!("{:?}", v);
}
"#,
        "[(1, \"one\"), (2, \"two\")]\n",
    );
}

#[test]
fn struct_literal_fields() {
    assert_both(
        "struct-literal-fields",
        r#"struct P { s: String, n: i32 }
fn main() {
    let v: Vec<P> = vec![P { s: "one".to_string(), n: 1 }, P { s: "two".to_string(), n: 2 }];
    println!("{} {} {} {}", v[0].s, v[0].n, v[1].s, v[1].n);
}
"#,
        "one 1 two 2\n",
    );
}

#[test]
fn tuple_literal_fields() {
    assert_both(
        "tuple-literal-fields",
        r#"fn main() {
    let v: Vec<(i32, i32)> = vec![(11, 22), (33, 44)];
    println!("a={} b={} c={} d={}", v[0].0, v[0].1, v[1].0, v[1].1);
}
"#,
        "a=11 b=22 c=33 d=44\n",
    );
}

#[test]
fn tuple_literal_wide_first_field() {
    assert_both(
        "tuple-literal-wide-first-field",
        r#"fn main() {
    let v: Vec<(i64, i32)> = vec![(111, 22), (333, 44)];
    println!("a={} b={} c={} d={}", v[0].0, v[0].1, v[1].0, v[1].1);
}
"#,
        "a=111 b=22 c=333 d=44\n",
    );
}

#[test]
fn tuple_literal_wide_second_field() {
    assert_both(
        "tuple-literal-wide-second-field",
        r#"fn main() {
    let v: Vec<(i32, i64)> = vec![(11, 222), (33, 444)];
    println!("a={} b={} c={} d={}", v[0].0, v[0].1, v[1].0, v[1].1);
}
"#,
        "a=11 b=222 c=33 d=444\n",
    );
}

#[test]
fn triple_literal_debug() {
    assert_both(
        "triple-literal-debug",
        r#"fn main() {
    let v: Vec<(i32, i32, i32)> = vec![(1, 2, 3), (4, 5, 6)];
    println!("{:?}", v);
}
"#,
        "[(1, 2, 3), (4, 5, 6)]\n",
    );
}

#[test]
fn array_literal_fields() {
    assert_both(
        "array-literal-fields",
        r#"fn main() {
    let v: Vec<[i32; 2]> = vec![[11, 22], [33, 44]];
    println!("a={} b={} c={} d={}", v[0][0], v[0][1], v[1][0], v[1][1]);
}
"#,
        "a=11 b=22 c=33 d=44\n",
    );
}

#[test]
fn array_literal_debug() {
    assert_both(
        "array-literal-debug",
        r#"fn main() {
    let v: Vec<[i32; 2]> = vec![[1, 2], [3, 4]];
    println!("len={}", v.len());
    println!("dbg={:?}", v);
}
"#,
        "len=2\ndbg=[[1, 2], [3, 4]]\n",
    );
}

#[test]
fn array_literal_copy_out() {
    assert_both(
        "array-literal-copy-out",
        r#"fn main() {
    let v: Vec<[i32; 2]> = vec![[1, 2], [3, 4]];
    let a = v[0];
    println!("a={} {}", a[0], a[1]);
}
"#,
        "a=1 2\n",
    );
}

#[test]
fn repeat_scalar_literal() {
    assert_both(
        "repeat-scalar-literal",
        r#"fn main() {
    let v: Vec<i32> = vec![7; 4];
    println!("len={} sum={}", v.len(), v.iter().sum::<i32>());
}
"#,
        "len=4 sum=28\n",
    );
}

#[test]
fn repeat_string_literal() {
    assert_both(
        "repeat-string-literal",
        r#"fn main() {
    let v: Vec<String> = vec!["ab".to_string(); 3];
    println!("len={} v2={}", v.len(), v[2]);
}
"#,
        "len=3 v2=ab\n",
    );
}

#[test]
fn nested_literal_readback() {
    assert_both(
        "nested-literal-readback",
        r#"fn main() {
    let v: Vec<Vec<i32>> = vec![vec![1, 2], vec![3]];
    println!("outer={} inner0={} inner1={}", v.len(), v[0][1], v[1][0]);
}
"#,
        "outer=2 inner0=2 inner1=3\n",
    );
}

#[test]
fn empty_literal_readback() {
    assert_both(
        "empty-literal-readback",
        r#"fn main() {
    let v: Vec<i32> = vec![];
    println!("len={} empty={}", v.len(), v.is_empty());
}
"#,
        "len=0 empty=true\n",
    );
}

#[test]
fn scalar_literal_iter_slice_debug() {
    assert_both(
        "scalar-literal-iter-slice-debug",
        r#"fn main() {
    let v: Vec<i32> = vec![1, 2, 3];
    let mut s = 0;
    for x in &v { s += x; }
    println!("sum={} dbg={:?} slice={:?}", s, v, &v[1..]);
}
"#,
        "sum=6 dbg=[1, 2, 3] slice=[2, 3]\n",
    );
}
