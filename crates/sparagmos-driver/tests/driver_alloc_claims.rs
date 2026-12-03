//! The alloc container surfaces (`Vec`, `String`, `Box`)
//! executing std's real bodies under the MIR sysroot.
//!
//! The claim retirement (46 `Builtin` kinds: the `Vec`
//! operations, the `String` operations and the `Box`
//! constructors) lets the converted std bodies for these
//! containers run over the model's storage. The bodies
//! read and write the containers' fields structurally --
//! the `RawVec` buffer pointer and capacity, the length
//! beside it -- and the shapes the abstract model held the
//! containers in (a vector as the aggregate of its
//! elements, a sparse element list, a string as bare text)
//! do not survive those walks unchanged. The guests below
//! pin the mechanisms the retirement needed:
//!
//! - A modelled vector value stored into a `Vec`-typed
//!   local under the MIR configuration takes the real
//!   aggregate form (a fresh element block behind a
//!   `RawVec`, the length beside it): a structural walk
//!   over the modelled form mistakes element 0 for the
//!   buffer pointer, and a box formed from it pointed
//!   into the finished frame of the conversion that built
//!   it. The aggregate keeps its allocation spelling, so
//!   the allocator boundary still recognises the block
//!   base when a growth reallocates it.
//! - An element block's denomination is the recorded
//!   sequence's element type, and a shaped access records
//!   its lane width -- not the whole shape's width, which
//!   spans every lane the access touches and poisoned the
//!   record for the element accesses that followed (a
//!   boxed array's elements were written as single bytes).
//! - A sub-slice window read that continues into an index
//!   step folds into the flat index, so the denomination
//!   hierarchy judges it as it judges the direct index.
//! - Unsizing a box over an array into a box over a slice
//!   forms the fat pointer from the length conversion
//!   recorded: the pointee lives in the allocation store
//!   as an element sequence with no aggregate to derive
//!   the length from. A fat pointer also stores into a
//!   pointer-shaped ADT place (`Unique`, `NonNull`) as it
//!   stands, as the thin pointer already did.
//! - A string's real growth bodies run over the string
//!   storage the read/write funnels materialise, so a
//!   capacity the abstract string model never tracked is
//!   read back from the real `RawVec` fields. (In the
//!   default configuration `String::capacity` keeps the
//!   abstract model's answer -- an error -- exactly as
//!   before the retirement; the capacity guests are
//!   therefore MIR-configuration only.)
//!
//! The reference-counted handles' constructors and
//! raw-pointer conversions retire in the same family:
//! their round trip rebuilds the handle from the data
//! pointer by stepping back over the counted allocation's
//! prefix, a reconstruction the address model's
//! negative-offset rebase carries (the rebuilt aggregate
//! is the handle form the claimed `Deref` serves). The
//! `box_rc_arc` guest pins the round trips in both
//! configurations -- through the claimed models by
//! default, through the real bodies under the sysroot;
//! `driver_rc_raw_roundtrip` pins the wider counted
//! surface the retirement runs (downgrade / upgrade,
//! clone, `get_mut`, the drop glue).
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
        "sparagmos-driver-alloc-claims-{}-{tag}",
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

/// The vector surface end to end: construction, growth,
/// reserve, shrink, the boxed-slice conversion and the
/// byte vector.
const VEC_OPS_GUEST: &str = r#"fn main() {
    let mut v: Vec<i32> = Vec::new();
    println!("new len={} cap={} empty={}", v.len(), v.capacity(), v.is_empty());
    for i in 0..20 { v.push(i * 3); }
    println!("pushed len={} sum={}", v.len(), v.iter().sum::<i32>());
    let mut w = Vec::with_capacity(4);
    w.push(10); w.push(20);
    println!("withcap len={} cap={} first={}", w.len(), w.capacity(), w[0]);
    w.reserve(100);
    println!("reserved cap>=101: {}", w.capacity() >= 101);
    let mut e = vec![1i32, 2, 3];
    e.extend_from_slice(&[4, 5, 6]);
    println!("extended len={} sum={}", e.len(), e.iter().sum::<i32>());
    let f = vec![7i32; 5];
    println!("from_elem len={} sum={}", f.len(), f.iter().sum::<i32>());
    let mut g = vec![1i32, 2, 3, 4, 5, 6, 7, 8];
    g.shrink_to_fit();
    println!("shrunk cap={} len={}", g.capacity(), g.len());
    let boxed = g.into_boxed_slice();
    println!("boxed len={} sum={}", boxed.len(), boxed.iter().sum::<i32>());
    let s: &[i32] = &[9, 8, 7];
    let sv = s.to_vec();
    println!("to_vec len={} sum={}", sv.len(), sv.iter().sum::<i32>());
    let mut t: Vec<i32> = Vec::new();
    t.try_reserve(10).unwrap();
    println!("try_reserve cap>=10: {}", t.capacity() >= 10);
    let mut u: Vec<u8> = Vec::new();
    unsafe { u.set_len(0); }
    u.extend_from_slice(b"abc");
    println!("bytes len={} sum={}", u.len(), u.iter().map(|x| *x as u32).sum::<u32>());
}
"#;

const VEC_OPS_STDOUT: &str = "new len=0 cap=0 empty=true\npushed len=20 sum=570\nwithcap len=2 cap=4 first=10\nreserved cap>=101: true\nextended len=6 sum=21\nfrom_elem len=5 sum=35\nshrunk cap=8 len=8\nboxed len=8 sum=36\nto_vec len=3 sum=24\ntry_reserve cap>=10: true\nbytes len=3 sum=294\n";

/// A vector built by pushes (its local holds the sparse
/// form while it grows) converted to a boxed slice: the
/// conversion's frame used to inherit a data pointer
/// into its own finished frame.
const PUSHED_BOXED_GUEST: &str = r#"fn main() {
    let mut g = Vec::new();
    for i in 1..=8 { g.push(i); }
    let boxed = g.into_boxed_slice();
    println!("boxed len={} sum={}", boxed.len(), boxed.iter().sum::<i32>());
}
"#;

const PUSHED_BOXED_STDOUT: &str = "boxed len=8 sum=36\n";

/// A boxed array read back element by element: the
/// elements were written through the shaped store whose
/// total width poisoned the block's denomination record.
const BOX_ARRAY_GUEST: &str = r#"fn main() {
    let b = Box::new([1i32, 2, 3]);
    println!("sum={}", b[0] + b[1] + b[2]);
}
"#;

const BOX_ARRAY_STDOUT: &str = "sum=6\n";

/// The unsized coercion of a boxed array into a boxed
/// slice: the fat pointer's length comes from the
/// conversion record, not from the pointee store.
const BOX_SLICE_GUEST: &str = r#"fn main() {
    let bs: Box<[i32]> = Box::new([3, 4, 5]);
    println!("box_slice sum={}", bs.iter().sum::<i32>());
}
"#;

const BOX_SLICE_STDOUT: &str = "box_slice sum=12\n";

/// The boxes and the reference-counted handles,
/// including the raw-pointer round trips the claimed
/// handle models serve.
const BOX_RC_ARC_GUEST: &str = r#"use std::rc::Rc;
use std::sync::Arc;
fn main() {
    let b = Box::new(42i32);
    println!("box={}", *b);
    let mut bu: Box<std::mem::MaybeUninit<i32>> = Box::new_uninit();
    unsafe { bu.as_mut_ptr().write(7); }
    let bi = unsafe { bu.assume_init() };
    println!("box_uninit={}", *bi);
    let bv = Box::new(vec![1i32, 2, 3]);
    println!("box_vec sum={}", bv.iter().sum::<i32>());
    let r = Rc::new(String::from("rc-text"));
    let r2 = Rc::clone(&r);
    println!("rc={} strong={}", r, Rc::strong_count(&r));
    drop(r2);
    println!("after drop strong={}", Rc::strong_count(&r));
    let a = Arc::new(vec![5i32, 6]);
    let a2 = Arc::clone(&a);
    println!("arc sum={} strong={}", a.iter().sum::<i32>(), Arc::strong_count(&a));
    drop(a2);
    let bs: Box<[i32]> = Box::new([3, 4, 5]);
    println!("box_slice sum={}", bs.iter().sum::<i32>());
    let raw = Rc::into_raw(Rc::new(99i32));
    let back = unsafe { Rc::from_raw(raw) };
    println!("rc_raw={}", *back);
    let araw = Arc::into_raw(Arc::new(11i32));
    let aback = unsafe { Arc::from_raw(araw) };
    println!("arc_raw={}", *aback);
}
"#;

const BOX_RC_ARC_STDOUT: &str = "box=42\nbox_uninit=7\nbox_vec sum=6\nrc=rc-text strong=2\nafter drop strong=1\narc sum=11 strong=2\nbox_slice sum=12\nrc_raw=99\narc_raw=11\n";

/// The string capacity the abstract model never tracked,
/// read back from the real `RawVec` fields after growth
/// through the real bodies. MIR configuration only (see
/// the module comment).
const STRING_CAPACITY_GUEST: &str = r#"fn main() {
    let s = String::with_capacity(64);
    println!("cap={}", s.capacity());
    let mut t = String::from("ab");
    t.push_str("cd");
    println!("{} cap={}", t, t.capacity());
    println!("len={} cap={}", t.len(), t.capacity());
}
"#;

const STRING_CAPACITY_STDOUT: &str = "cap=64\nabcd cap=8\nlen=4 cap=8\n";

/// A byte vector read back from a file (its buffer is a
/// bare byte block), then grown by push, reserve and
/// extension.
const FS_READ_GUEST: &str = r#"fn main() {
    std::fs::write("/tmp/sparagmos-alloc-claims-fr.bin", b"hello world").unwrap();
    let mut v = std::fs::read("/tmp/sparagmos-alloc-claims-fr.bin").unwrap();
    println!("read len={} sum={}", v.len(), v.iter().map(|b| *b as u32).sum::<u32>());
    v.push(b'!');
    v.reserve(100);
    v.extend_from_slice(b"??");
    println!("grown len={} last={} cap_ok={}", v.len(), v[v.len() - 1], v.capacity() >= 103);
    let s = String::from_utf8(v).unwrap();
    println!("text={s}");
}
"#;

const FS_READ_STDOUT: &str =
    "read len=11 sum=1116\ngrown len=14 last=63 cap_ok=true\ntext=hello world!??\n";

#[test]
fn vec_ops_run_in_both_configurations() {
    assert_default_run("vec-ops", VEC_OPS_GUEST, 0, VEC_OPS_STDOUT, "");
    assert_mir_run("vec-ops", VEC_OPS_GUEST, 0, VEC_OPS_STDOUT, "");
}

#[test]
fn pushed_vec_boxes_in_both_configurations() {
    assert_default_run(
        "pushed-boxed",
        PUSHED_BOXED_GUEST,
        0,
        PUSHED_BOXED_STDOUT,
        "",
    );
    assert_mir_run(
        "pushed-boxed",
        PUSHED_BOXED_GUEST,
        0,
        PUSHED_BOXED_STDOUT,
        "",
    );
}

#[test]
fn box_array_reads_in_both_configurations() {
    assert_default_run("box-array", BOX_ARRAY_GUEST, 0, BOX_ARRAY_STDOUT, "");
    assert_mir_run("box-array", BOX_ARRAY_GUEST, 0, BOX_ARRAY_STDOUT, "");
}

#[test]
fn box_slice_coercion_in_both_configurations() {
    assert_default_run("box-slice", BOX_SLICE_GUEST, 0, BOX_SLICE_STDOUT, "");
    assert_mir_run("box-slice", BOX_SLICE_GUEST, 0, BOX_SLICE_STDOUT, "");
}

#[test]
fn box_rc_arc_run_in_both_configurations() {
    assert_default_run(
        "box-rc-arc",
        BOX_RC_ARC_GUEST,
        0,
        BOX_RC_ARC_STDOUT,
        "",
    );
    assert_mir_run("box-rc-arc", BOX_RC_ARC_GUEST, 0, BOX_RC_ARC_STDOUT, "");
}

#[test]
fn fs_read_vec_grows_in_both_configurations() {
    assert_default_run("fs-read", FS_READ_GUEST, 0, FS_READ_STDOUT, "");
    assert_mir_run("fs-read", FS_READ_GUEST, 0, FS_READ_STDOUT, "");
}

#[test]
fn string_capacity_reads_under_mir() {
    assert_mir_run(
        "string-capacity",
        STRING_CAPACITY_GUEST,
        0,
        STRING_CAPACITY_STDOUT,
        "",
    );
}
