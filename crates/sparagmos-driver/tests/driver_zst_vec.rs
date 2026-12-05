//! Zero-sized element vectors under the MIR sysroot:
//! construction, popping, iteration and the dangling
//! pointer idioms a zero-sized buffer runs on.
//!
//! A `Vec` of zero-sized elements never allocates: its
//! buffer pointer is the dangling pointer the layout's
//! alignment denotes, its capacity is `usize::MAX`, and
//! every element is its type's single value. Under the
//! MIR sysroot the real std bodies build that state, and
//! four mechanism gaps stopped or misread it (the default
//! configuration, which models the vector, was unaffected
//! except where noted):
//!
//! - The allocator's zero-size path produces the dangling
//!   pointer by transmuting `core::mem::Alignment` -- a
//!   transparent wrapper over a fieldless enum whose
//!   discriminants are the powers of two -- straight to a
//!   bare thin pointer, the composition of the enum-to-int
//!   and int-to-pointer casts folded into one by MIR
//!   inlining. Conversion now carries that composition as
//!   its own rvalue (fieldless enum, or a one-field wrapper
//!   over one, to a thin pointer), so `Layout::dangling_ptr`
//!   and every idiom built on it converts and executes.
//! - The unsize cast that turns a boxed array into a boxed
//!   slice dropped the conversion-recorded array length
//!   when it recursed through a one-field enum wrapper, and
//!   the pointer arm then re-derived the length by
//!   dereferencing the pointee -- a read a dangling pointer
//!   cannot serve. The recorded length now travels with the
//!   recursion.
//! - A zero-sized store is elided by conversion, so the
//!   slot an element sequence or an allocation holds for a
//!   zero-sized element stays the uninitialised marker. A
//!   typed read that finds only the marker at a place whose
//!   declared type is a provably single-valued zero-sized
//!   type now reads it as that value -- the judgement the
//!   return-place read already made for an unwritten
//!   zero-sized `_0` -- which is what `Vec::pop`'s element
//!   read through the buffer pointer needed.
//! - The real-layout `vec::IntoIter` step declined a
//!   zero-sized element outright: std's encoding keeps the
//!   current pointer at the buffer base and walks the end
//!   pointer one byte per element, a byte-denominated pair
//!   the position reader now reads with a zero element
//!   size, and the step yields the element through the
//!   readings every consumer of such a buffer performs
//!   (the projection read, the fat pointer's element
//!   sequence, the element type's single value). The
//!   drain step reads the same encoding for a zero-sized
//!   source in the default configuration.
//!
//! Two neighbouring behaviours stay open and are not
//! pinned here: under the MIR sysroot a drained zero-sized
//! vector's destructor writes the source vector back
//! through a constant aggregate and stops (the assignment
//! mechanism another family owns; the drain step itself
//! and the whole default-configuration drain are pinned
//! below); a slice formed over a storage-less zero-sized
//! buffer through the index/deref path reports a shortened
//! length in the MIR configuration, and the drop glue of a
//! macro-built zero-sized vector walks the construction
//! snapshot's elements where a real-body `pop` shortened
//! the vector after construction -- both are the value-tree
//! snapshot formation of the buffer, whose consumers read
//! the snapshot's stored count where the current length
//! belongs (slices over storage-backed zero-sized vectors
//! iterate in full, and push-built drop counts are exact,
//! as pinned below).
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
        "sparagmos-driver-zstvec-{}-{tag}",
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
fn unit_vec_push_pop_len_capacity() {
    assert_both(
        "unit-push-pop",
        r#"fn main() {
    let mut v: Vec<()> = Vec::new();
    v.push(());
    v.push(());
    println!("len={} cap={}", v.len(), v.capacity());
    println!("pop={:?} len={}", v.pop(), v.len());
    println!("pop={:?} pop={:?}", v.pop(), v.pop());
}
"#,
        "len=2 cap=18446744073709551615\npop=Some(()) len=1\npop=Some(()) pop=None\n",
    );
}

#[test]
fn unit_vec_repeat_form() {
    assert_both(
        "unit-repeat",
        r#"fn main() {
    let v: Vec<()> = vec![(); 3];
    println!("len={} cap={}", v.len(), v.capacity());
}
"#,
        "len=3 cap=18446744073709551615\n",
    );
}

#[test]
fn fieldless_struct_vec_pop_and_index() {
    assert_both(
        "struct-pop",
        r#"#[derive(Debug)]
struct Z;
fn main() {
    let mut v: Vec<Z> = vec![Z, Z];
    println!("len={} pop={:?}", v.len(), v.pop());
    println!("elem={:?}", v[0]);
}
"#,
        "len=2 pop=Some(Z)\nelem=Z\n",
    );
}

#[test]
fn zst_enum_vec() {
    assert_both(
        "zst-enum",
        r#"#[derive(Debug, Clone, Copy)]
enum Single { Only }
fn main() {
    let mut v: Vec<Single> = vec![Single::Only, Single::Only];
    v.push(Single::Only);
    println!("len={} e0={:?}", v.len(), v[0]);
    println!("pop={:?}", v.pop());
}
"#,
        "len=3 e0=Only\npop=Some(Only)\n",
    );
}

#[test]
fn nested_zst_struct_vec() {
    assert_both(
        "nested-zst",
        r#"#[derive(Debug)]
struct Pair((), [u8; 0]);
fn main() {
    let mut v: Vec<Pair> = Vec::new();
    v.push(Pair((), []));
    v.push(Pair((), []));
    println!("len={} pop={:?}", v.len(), v.pop());
}
"#,
        "len=2 pop=Some(Pair((), []))\n",
    );
}

#[test]
fn zero_sized_array_elements() {
    assert_both(
        "zst-array-elem",
        r#"fn main() {
    let mut v: Vec<[u8; 0]> = Vec::new();
    v.push([]);
    v.push([]);
    println!("len={} cap={} pop={:?}", v.len(), v.capacity(), v.pop());
}
"#,
        "len=2 cap=18446744073709551615 pop=Some([])\n",
    );
}

#[test]
fn into_iter_next_sequence() {
    assert_both(
        "into-iter-next",
        r#"fn main() {
    let v: Vec<()> = vec![(), (), ()];
    let mut it = v.into_iter();
    println!("n1={:?}", it.next());
    println!("n2={:?}", it.next());
    println!("n3={:?}", it.next());
    println!("n4={:?}", it.next());
}
"#,
        "n1=Some(())\nn2=Some(())\nn3=Some(())\nn4=None\n",
    );
}

#[test]
fn into_iter_next_back_and_front() {
    assert_both(
        "into-iter-ends",
        r#"#[derive(Debug)]
struct Z;
fn main() {
    let v: Vec<Z> = vec![Z, Z];
    let mut it = v.into_iter();
    let mut n = 0;
    if it.next_back().is_some() { n += 1; }
    if it.next().is_some() { n += 1; }
    if it.next().is_some() { n += 1; }
    println!("n={}", n);
}
"#,
        "n=2\n",
    );
}

#[test]
fn into_iter_count_and_collect() {
    assert_both(
        "into-iter-count",
        r#"fn main() {
    let v: Vec<()> = vec![(), (), ()];
    println!("cnt={}", v.into_iter().count());
    let w: Vec<()> = vec![(), ()];
    let got: Vec<()> = w.into_iter().collect();
    println!("got={}", got.len());
}
"#,
        "cnt=3\ngot=2\n",
    );
}

#[test]
fn slice_first_last_on_vec() {
    assert_both(
        "first-last",
        r#"#[derive(Debug)]
struct Z;
fn main() {
    let v: Vec<Z> = vec![Z, Z];
    println!("first={:?} last={:?}", v.first(), v.last());
    let s: &[Z] = &v;
    println!("sfirst={:?}", s.first());
    let e: Vec<Z> = Vec::new();
    println!("efirst={:?}", e.first());
}
"#,
        "first=Some(Z) last=Some(Z)\nsfirst=Some(Z)\nefirst=None\n",
    );
}

#[test]
fn into_boxed_slice_lengths() {
    assert_both(
        "boxed-slice",
        r#"#[derive(Debug)]
struct Z;
fn main() {
    let b: Box<[()]> = vec![(), ()].into_boxed_slice();
    println!("blen={}", b.len());
    let b2: Box<[Z]> = vec![Z, Z, Z].into_boxed_slice();
    println!("b2len={}", b2.len());
}
"#,
        "blen=2\nb2len=3\n",
    );
}

#[test]
fn box_new_zst() {
    assert_both(
        "box-new",
        r#"#[derive(Debug)]
struct Z;
fn main() {
    let b = Box::new(Z);
    println!("box={:?}", b);
    let b2 = Box::new(());
    println!("box2={:?}", b2);
}
"#,
        "box=Z\nbox2=()\n",
    );
}

#[test]
fn nonnull_dangling_round_trip() {
    assert_both(
        "dangling",
        r#"use std::ptr::NonNull;
#[repr(align(8))]
#[derive(Debug)]
struct A;
fn main() {
    let p: NonNull<()> = NonNull::dangling();
    println!("unit_addr={}", p.as_ptr() as usize);
    let q: NonNull<A> = NonNull::dangling();
    println!("a_addr={}", q.as_ptr() as usize);
    let r: *mut u8 = p.as_ptr() as *mut u8;
    println!("nonnull={}", !r.is_null());
}
"#,
        "unit_addr=1\na_addr=8\nnonnull=true\n",
    );
}

#[test]
fn rawvec_zst_capacity_is_max() {
    assert_both(
        "rawvec-cap",
        r#"fn main() {
    let v: Vec<()> = Vec::new();
    println!("new={}", v.capacity() == usize::MAX);
    let w: Vec<()> = Vec::with_capacity(5);
    println!("withcap={} len={}", w.capacity() == usize::MAX, w.len());
}
"#,
        "new=true\nwithcap=true len=0\n",
    );
}

#[test]
fn clone_and_extend() {
    assert_both(
        "clone-extend",
        r#"fn main() {
    let mut v: Vec<()> = vec![(); 2];
    let w = v.clone();
    v.extend([(), ()]);
    v.extend_from_slice(&[(), ()]);
    println!("len={} wlen={}", v.len(), w.len());
}
"#,
        "len=6 wlen=2\n",
    );
}

#[test]
fn zst_with_drop_counts() {
    assert_both(
        "zst-drop",
        r#"use std::sync::atomic::{AtomicUsize, Ordering};
static DROPS: AtomicUsize = AtomicUsize::new(0);
struct D;
impl Drop for D {
    fn drop(&mut self) { DROPS.fetch_add(1, Ordering::SeqCst); }
}
fn main() {
    let mut v: Vec<D> = Vec::new();
    v.push(D);
    v.push(D);
    v.push(D);
    let _ = v.pop();
    drop(v);
    println!("drops={}", DROPS.load(Ordering::SeqCst));
}
"#,
        "drops=3\n",
    );
}

#[test]
fn push_built_slice_iteration() {
    assert_both(
        "push-iter",
        r#"fn main() {
    let mut v: Vec<()> = Vec::new();
    v.push(());
    v.push(());
    v.push(());
    println!("cnt={}", v.iter().count());
    let mut n = 0;
    for _ in &v { n += 1; }
    println!("refn={}", n);
}
"#,
        "cnt=3\nrefn=3\n",
    );
}

#[test]
fn drain_zst_default_config() {
    // The MIR configuration's drain step serves this too;
    // its destructor's write-back stops on the constant
    // aggregate mechanism recorded in the header, so the
    // MIR run is not pinned yet.
    assert_default_run(
        "drain-zst",
        r#"fn main() {
    let mut v: Vec<()> = vec![(), ()];
    let mut w: Vec<i32> = vec![1, 2, 3, 4];
    println!("len={} wlen={}", v.len(), w.len());
    let d: Vec<()> = v.drain(..).collect();
    println!("dlen={} after={}", d.len(), v.len());
}
"#,
        0,
        "len=2 wlen=4\ndlen=2 after=0\n",
        "",
    );
}
