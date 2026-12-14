//! By-value `Vec` iteration under the MIR sysroot: the
//! `IntoIterator` construction for `Vec` and the
//! `SpecExtend` specialization are retired from the claim
//! registry in that configuration, so the iterator state
//! is the real field layout a converted std body builds
//! -- buffer pointer, phantom marker, capacity, allocator,
//! current pointer, end pointer -- and the consumers of
//! the state (the front and back steps, `as_slice`, the
//! real `spec_extend` body, the drop glue) all read that
//! layout. In the default configuration both entries keep
//! their models and the state keeps its modelled form.
//!
//! Four mechanism fixes carry the retirement:
//!
//! - The front step declined a state whose current
//!   pointer is the bare buffer base (an empty projection
//!   -- the form a real construction leaves the pointer
//!   in): a pointer position with no steps and no byte
//!   offset is element position zero, and the step's item
//!   is read at the pointer re-spelled with the current
//!   index (a read at the unstepped base resolves to the
//!   whole buffer value). The back step gained the mirror
//!   arm on the end pointer, which the generic fallback
//!   could not serve for the same reason.
//! - The bulk copy inside the real `append_elements`
//!   denominates its destination block by the block's
//!   recorded type; a copy that knows its element type
//!   into an element block with no type on record now
//!   supplies that denomination (as the copy's byte path
//!   already did), instead of leaving aggregate elements
//!   to decline every denomination the block carries and
//!   fall to per-position demote stores its other readers
//!   cannot see.
//! - The state's drop glue is dispatched on the state's
//!   own shape at run time (`DropPlan::VecIntoIter`): the
//!   modelled state's unyielded elements are its tuple's,
//!   the real layout's are the buffer elements between
//!   the current and end pointers, read out when the glue
//!   runs. The owned-state plan alone ran the element
//!   glue against the real layout's buffer pointer field.
//!
//! Named remainders: a zero-sized element's `Vec` stops
//! in its construction under the MIR sysroot on a
//! `Transmute` cast the conversion does not serve, in
//! every configuration of this state form -- the failure
//! predates the retirement and sits outside it. The
//! `as_slice` view in the default configuration likewise
//! predates it: the modelled state has no buffer fields
//! for the view's real body to project.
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
        "sparagmos-driver-collect-nested-{}-{tag}",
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

/// The headline guest: `extend` from a by-value iterator.
/// Under the MIR sysroot the source's construction and the
/// destination's `spec_extend` both run std's real bodies,
/// so the iterator state the body projects is the real
/// field layout (buffer pointer, capacity, allocator,
/// current pointer, end pointer).
const EXTEND_GUEST: &str = r#"fn main() {
    let src = vec![10, 20, 30, 40];
    let mut dst = vec![1, 2];
    dst.extend(src.into_iter());
    println!("{:?}", dst);
}
"#;

#[test]
fn extend_from_into_iter() {
    assert_both("extend", EXTEND_GUEST, "[1, 2, 10, 20, 30, 40]\n");
}

/// Extend of string elements into an empty destination:
/// the bulk copy inside the real `append_elements` moves
/// aggregate elements into a just-grown buffer, which the
/// copy's element-type denomination now prices (see the
/// module comment).
const EXTEND_STRINGS_GUEST: &str = r#"fn main() {
    let src: Vec<String> = vec!["aa".to_string(), "bb".to_string()];
    let mut dst: Vec<String> = Vec::new();
    dst.extend(src.into_iter());
    println!("{:?} {}", dst, dst[1].len());
}
"#;

#[test]
fn extend_string_elements() {
    assert_both("extendstr", EXTEND_STRINGS_GUEST, "[\"aa\", \"bb\"] 2\n");
}

/// Extend of drop-bearing aggregate elements, then the
/// destination's drop: every moved element is dropped
/// exactly once, in order.
const EXTEND_DROP_GUEST: &str = r#"struct D(u32);
impl Drop for D { fn drop(&mut self) { println!("drop {}", self.0); } }
fn main() {
    let src: Vec<D> = (0..3).map(D).collect();
    let mut dst: Vec<D> = Vec::new();
    dst.extend(src.into_iter());
    println!("-- dropping dst");
    drop(dst);
    println!("-- done");
}
"#;

#[test]
fn extend_aggregate_elements_drop() {
    assert_both(
        "extenddrop",
        EXTEND_DROP_GUEST,
        "-- dropping dst\ndrop 0\ndrop 1\ndrop 2\n-- done\n",
    );
}

/// Front and back steps over the real layout: the current
/// pointer starts as the bare buffer base (an empty
/// projection), which the step now prices as element
/// position zero, and the back step mirrors it on the end
/// pointer.
const STEPS_GUEST: &str = r#"fn main() {
    let mut it = vec![10, 20, 30].into_iter();
    println!("{:?} {:?} {:?}", it.next(), it.next_back(), it.next());
    println!("{:?} {:?}", it.next(), it.next_back());
    let mut it2 = vec![1, 2, 3, 4].into_iter();
    println!("{:?}", it2.size_hint());
    println!("len {}", it2.len());
    println!("count {}", it2.count());
}
"#;

#[test]
fn next_and_next_back_steps() {
    assert_both(
        "steps",
        STEPS_GUEST,
        "Some(10) Some(30) Some(20)\nNone None\n(4, Some(4))\nlen 4\ncount 4\n",
    );
}

/// The loop forms over an owned vector: `for` (which is
/// `next` until `None`) and an explicit `while let`.
const LOOPS_GUEST: &str = r#"fn main() {
    let mut total = 0;
    for x in vec![10, 20, 30, 40].into_iter() { total += x; }
    println!("for {}", total);
    let mut it = vec![5, 6, 7].into_iter();
    let mut seen = Vec::new();
    while let Some(x) = it.next() { seen.push(x); }
    println!("while {:?}", seen);
}
"#;

#[test]
fn loops_over_owned_vec() {
    assert_both("loops", LOOPS_GUEST, "for 100\nwhile [5, 6, 7]\n");
}

/// Collect and consumers over the real-layout state.
const COLLECT_GUEST: &str = r#"fn main() {
    let v: Vec<u32> = vec![10, 20, 30].into_iter().collect();
    println!("{:?}", v);
    let s: u32 = vec![10, 20, 30].into_iter().sum();
    println!("sum {}", s);
    let m: Vec<u32> = vec![1, 2, 3].into_iter().map(|x| x + 10).collect();
    println!("{:?}", m);
}
"#;

#[test]
fn collect_from_into_iter() {
    assert_both("collect", COLLECT_GUEST, "[10, 20, 30]\nsum 60\n[11, 12, 13]\n");
}

/// A partially consumed iterator handed to `extend`: the
/// real `spec_extend` appends the *remaining* elements,
/// read through the iterator's own `as_slice`.
const PARTIAL_EXTEND_GUEST: &str = r#"fn main() {
    let v = vec![10, 20, 30, 40];
    let mut it = v.into_iter();
    println!("{:?}", it.next());
    let mut dst = vec![1];
    dst.extend(it);
    println!("{:?}", dst);
}
"#;

#[test]
fn partially_consumed_extend() {
    assert_both("partialextend", PARTIAL_EXTEND_GUEST, "Some(10)\n[1, 20, 30, 40]\n");
}

/// Dropping a partially consumed iterator drops exactly
/// the elements it still holds -- from both ends -- and
/// none of the ones it yielded (see `DropPlan::VecIntoIter`).
const ITER_DROP_GUEST: &str = r#"struct D(u32);
impl Drop for D { fn drop(&mut self) { println!("drop {}", self.0); } }
fn main() {
    let v: Vec<D> = (0..5).map(D).collect();
    let mut it = v.into_iter();
    let a = it.next().unwrap();
    let b = it.next_back().unwrap();
    println!("got {} {}", a.0, b.0);
    drop(a); drop(b);
    println!("-- dropping iterator");
    drop(it);
    println!("-- done");
}
"#;

/// A collect-built vector of one-field structs read back
/// through the raw element pointer (`ptr::read` over
/// `as_ptr`): with four or more elements the buffer is an
/// element block with no denomination record, and the
/// shaped load the pointer read lowers to must be served
/// by the typed read over the stored elements -- the byte
/// view's byte-like birth heuristic once priced the block
/// as a byte array from the small payload values alone
/// and composed the load from unrelated storage.
const PTR_READ_GUEST: &str = r#"struct D(u32);
fn main() {
    let v: Vec<D> = (0..4).map(|i| D(100 + i)).collect();
    let p = v.as_ptr();
    unsafe {
        let a = std::ptr::read(p);
        println!("a {}", a.0);
        let b = std::ptr::read(p.add(2));
        println!("b {}", b.0);
        std::mem::forget(a);
        std::mem::forget(b);
    }
    println!("idx {}", v[1].0);
}
"#;

#[test]
fn collect_built_struct_ptr_reads() {
    assert_mir_run(
        "ptrread",
        PTR_READ_GUEST,
        0,
        "a 100\nb 102\nidx 101\n",
        "",
    );
}

#[test]
fn iterator_drop_accounting() {
    assert_both(
        "iterdrop",
        ITER_DROP_GUEST,
        "got 0 4\ndrop 0\ndrop 4\n-- dropping iterator\ndrop 1\ndrop 2\ndrop 3\n-- done\n",
    );
}

/// The standard adapters over an owned vector's iterator.
const ADAPTERS_GUEST: &str = r#"fn main() {
    let a: Vec<u32> = vec![1, 2, 3, 4].into_iter().rev().collect();
    println!("{:?}", a);
    let b: Vec<u32> = vec![1, 2, 3, 4].into_iter().take(2).collect();
    println!("{:?}", b);
    let c: Vec<(u32, u32)> = vec![1, 2].into_iter().zip(vec![3, 4].into_iter()).collect();
    println!("{:?}", c);
    let d: Vec<u32> = vec![1, 2].into_iter().chain(vec![3, 4].into_iter()).collect();
    println!("{:?}", d);
}
"#;

#[test]
fn adapters_over_owned_vec() {
    assert_both(
        "adapters",
        ADAPTERS_GUEST,
        "[4, 3, 2, 1]\n[1, 2]\n[(1, 3), (2, 4)]\n[1, 2, 3, 4]\n",
    );
}

/// Nested vectors: iterating the outer vector yields the
/// inner ones as elements, each itself iterable by value.
const NESTED_GUEST: &str = r#"fn main() {
    let v: Vec<Vec<u32>> = vec![vec![1, 2], vec![3], vec![4, 5, 6]];
    let mut total = 0;
    for inner in v.into_iter() { for x in inner.into_iter() { total += x; } }
    println!("{}", total);
    let w: Vec<Vec<u32>> = vec![vec![1, 2], vec![3]];
    let mut dst: Vec<Vec<u32>> = Vec::new();
    dst.extend(w.into_iter());
    println!("{:?}", dst);
}
"#;

#[test]
fn nested_vec_into_iter() {
    assert_both("nested", NESTED_GUEST, "21\n[[1, 2], [3]]\n");
}

/// Empty and single-element sources through `extend`, and
/// an empty iterator's count.
const EMPTY_GUEST: &str = r#"fn main() {
    let mut dst: Vec<u32> = Vec::new();
    dst.extend(Vec::<u32>::new().into_iter());
    dst.extend(vec![7].into_iter());
    println!("{:?}", dst);
    let e: Vec<u32> = Vec::new();
    println!("{}", e.into_iter().count());
}
"#;

#[test]
fn empty_and_single_extend() {
    assert_both("empty", EMPTY_GUEST, "[7]\n0\n");
}

/// The `as_slice` view of the real-layout state (the read
/// `spec_extend` itself performs). MIR configuration only:
/// in the default configuration the modelled state has no
/// buffer fields for the view's real body to project, a
/// pre-existing stop that predates this retirement.
const AS_SLICE_GUEST: &str = r#"fn main() {
    let mut it = vec![10, 20, 30].into_iter();
    let _ = it.next();
    println!("slice {:?}", it.as_slice());
    it.as_mut_slice()[0] = 99;
    println!("{:?}", it.next());
}
"#;

#[test]
fn as_slice_view_mir() {
    assert_mir_run("asslice-mir", AS_SLICE_GUEST, 0, "slice [20, 30]\nSome(99)\n", "");
}
