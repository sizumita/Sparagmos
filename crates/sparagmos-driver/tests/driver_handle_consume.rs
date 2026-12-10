//! The consumption of body-built counted-handle
//! products under the MIR sysroot (phase 2, Issue
//! #1163): with the `From::from` / `Into::into`
//! claims retired, std's own conversion bodies build
//! `Rc` / `Arc` handles to unsized pointees, and the
//! consumers of those products -- the downgrade /
//! upgrade walk, `to_string`, comparisons, `get_mut`,
//! the drop glue -- run on the real aggregate the
//! bodies build.
//!
//! The family's core stop was the counted
//! constructors' own pointer arithmetic: a handle's
//! data pointer is the inner aggregate's value field
//! spelled as its first element, and recovering the
//! allocation from it (`Rc::from_raw`, the weak
//! upgrade walk) rebases by the counts' width (-16
//! bytes), a read the address walk refused --
//! "read through a pointer displaced -16 bytes from
//! a value boundary". Four shared judgements price
//! that walk now, none of them specific to the
//! handles:
//!
//! - The recorded DST descriptors price an unsized
//!   instance's fields (the tail at the sized
//!   prefix's end rounded to its alignment), and the
//!   rebase keeps the allocation's bare recorded
//!   type when its size cannot settle the instance.
//! - A field write through an allocation's slot
//!   step records the caller's root aggregate type
//!   for the block, licensed by the named type's
//!   recorded DST descriptor -- the form the counted
//!   constructors build their inner aggregate in.
//! - An aggregate built by field writes under a
//!   dynamically sized type carries the
//!   descriptor's full field count, and a read of
//!   its still-unwritten tail answers the empty
//!   sequence when the allocation's extent ends at
//!   the tail's offset -- the empty string's and
//!   empty slice's handles, whose constructors
//!   write no data bytes.
//! - A bulk copy out of one element of a sequence
//!   with real later slots is read by the indexed
//!   snapshot rather than unpacked out of the
//!   element's storage word (a negative byte
//!   element's sign extension sprayed over the
//!   copied range), and the conversion records the
//!   `ArcInner` descriptors whose prefix fields'
//!   sizedness only the compiler's layout query
//!   settles.
//!
//! Every expectation below is the native compiler's
//! own output for the same guest, in both
//! configurations (the default configuration's
//! models answer the same outcomes; the one shape
//! they refuse, `String::from(&String)`, is pinned
//! in `driver_bodyform_retire.rs`). One remainder
//! on the family's edge, pristine-identical on the
//! base in the default configuration and exact
//! under the MIR sysroot: an `Arc<str>` equality
//! against a separately built handle reads false
//! in the default configuration once a downgrade /
//! upgrade cycle has run (the model's handle
//! identity, not the body service); the equality
//! pinned below compares the upgraded handle, which
//! both configurations answer exactly. The MIR sysroot
//! is a host artifact, not a repo one: the tests
//! locate it through `SPARAGMOS_MIR_SYSROOT`,
//! falling back to `~/sysroot-mir-1.100.0-rel`, and
//! skip when it is absent (CI has none, and its
//! behaviour must stay the default one). The
//! default-configuration halves need no sysroot and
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
        "sparagmos-driver-handle-consume-{}-{tag}",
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

/// Run `src` in both configurations and require the
/// same exact outcome in each.
fn assert_both(tag: &str, src: &str, stdout: &str) {
    assert_default_run(tag, src, 0, stdout, "");
    assert_mir_run(tag, src, 0, stdout, "");
}



/// A body-built `Rc<str>` consumed end to end: the
/// length and formatting walks, `to_string`, the
/// downgrade / upgrade round trip (the -16 rebase),
/// the counts, equality, and the drop glue.
#[test]
fn rc_str_consumption() {
    assert_both(
        "rc-str-consume",
        r#"use std::rc::Rc;
fn main() {
    let rc: Rc<str> = Rc::from("hello rc");
    println!("len {}", rc.len());
    println!("disp {}", rc);
    println!("ts {}", rc.to_string());
    let weak = Rc::downgrade(&rc);
    println!("counts {} {}", Rc::strong_count(&rc), Rc::weak_count(&rc));
    let up = weak.upgrade().unwrap();
    println!("up {} eq {}", up, up == rc);
    let c = rc.clone();
    println!("counts2 {} {}", Rc::strong_count(&rc), Rc::weak_count(&rc));
    drop(c);
    drop(up);
    println!("after {}", rc);
    println!("done");
}
"#,
        "len 8\n\
         disp hello rc\n\
         ts hello rc\n\
         counts 1 1\n\
         up hello rc eq true\n\
         counts2 3 1\n\
         after hello rc\n\
         done\n",
    );
}

/// A body-built `Arc<str>` consumed the same way,
/// from both a string slice and an owned `String`.
#[test]
fn arc_str_consumption() {
    assert_both(
        "arc-str-consume",
        r#"use std::sync::Arc;
fn main() {
    let a: Arc<str> = Arc::from("arc text");
    println!("len {}", a.len());
    let w = Arc::downgrade(&a);
    println!("counts {} {}", Arc::strong_count(&a), Arc::weak_count(&a));
    let up = w.upgrade().unwrap();
    println!("up {}", up);
    println!("eq {}", up == a);
    let b: Arc<str> = Arc::from(String::from("owned"));
    println!("b {} {}", b, b.len());
    println!("done");
}
"#,
        "len 8\n\
         counts 1 1\n\
         up arc text\n\
         eq true\n\
         b owned 5\n\
         done\n",
    );
}

/// Body-built slice handles: `Rc<[u8]>` from a byte
/// slice, `Arc<[i32]>` from a vector, and the empty
/// slice handle.
#[test]
fn slice_handle_consumption() {
    assert_both(
        "slice-consume",
        r#"use std::rc::Rc;
use std::sync::Arc;
fn main() {
    let r: Rc<[u8]> = Rc::from(&[3u8, 1, 4][..]);
    println!("r {:?} {}", r, r.len());
    let a: Arc<[i32]> = Arc::from(vec![10, 20, 30]);
    println!("a {:?} sum {}", a, a.iter().sum::<i32>());
    let e: Rc<[u8]> = Rc::from(&[][..]);
    println!("e {:?} {} {}", e, e.len(), e.is_empty());
    println!("done");
}
"#,
        "r [3, 1, 4] 3\n\
         a [10, 20, 30] sum 60\n\
         e [] 0 true\n\
         done\n",
    );
}

/// The empty handles: a zero-length tail is never
/// written, so the consumers price the tail from
/// the allocation's extent -- the length and
/// emptiness walks, the debug walk, and `get_mut`
/// on an empty body-built `Rc<str>`.
#[test]
fn empty_handle_consumption() {
    assert_both(
        "empty-consume",
        r#"use std::rc::Rc;
use std::sync::Arc;
fn main() {
    let r: Rc<str> = Rc::from("");
    println!("rc {} {}", r.len(), r.is_empty());
    let a: Arc<str> = Arc::from("");
    println!("arc {} {}", a.len(), a.is_empty());
    let ra: Arc<[u8]> = Arc::from(&[] as &[u8]);
    println!("arc slice {} {:?}", ra.len(), ra);
    let mut m: Rc<str> = Rc::from("");
    match Rc::get_mut(&mut m) {
        Some(s) => {
            s.make_ascii_uppercase();
            println!("mut ok");
        }
        None => println!("mut none"),
    }
    println!("done");
}
"#,
        "rc 0 true\n\
         arc 0 true\n\
         arc slice 0 []\n\
         mut ok\n\
         done\n",
    );
}

/// `Rc::get_mut` over a body-built handle: granted
/// while the handle is unique, and the mutation
/// reads back through the handle's own conversion.
#[test]
fn get_mut_judgement() {
    assert_both(
        "get-mut",
        r#"use std::rc::Rc;
fn main() {
    let mut g: Rc<str> = Rc::from("mutable");
    println!("before");
    if let Some(s) = Rc::get_mut(&mut g) {
        s.make_ascii_uppercase();
    }
    println!("g={}", g.to_string());
}
"#,
        "before\n\
         g=MUTABLE\n",
    );
}

/// The slice conversions of a `repr(i8)` enum into
/// `Box` / `Rc` / `Arc` slice handles: the bulk copy
/// that fills the inner reads each source element
/// at its own position -- a negative element's
/// storage word is not the sequence. (The same
/// guest is pinned in `driver_boxed_enum_cast.rs`.)
#[test]
fn enum_cast_slice_conversions() {
    assert_both(
        "enum-cast",
        r#"#[repr(i8)]
#[derive(Clone, Copy)]
enum S {
    N = -2,
    M = -1,
    Z = 0,
    P = 1,
    Q = 2,
}

fn show(tag: &str, b: &[i8]) {
    println!("{}={}/{}/{}/{}/{}", tag, b[0], b[1], b[2], b[3], b[4]);
}

fn main() {
    let arr = [S::N, S::M, S::Z, S::P, S::Q];
    let bytes: &[i8] = unsafe { &*(&arr[..] as *const [S] as *const [i8]) };
    show("src", bytes);
    let bx: Box<[i8]> = bytes.into();
    show("ibox", &bx);
    let rc: std::rc::Rc<[i8]> = bytes.into();
    show("irc", &rc);
    let arc: std::sync::Arc<[i8]> = bytes.into();
    show("iarc", &arc);
}
"#,
        "src=-2/-1/0/1/2\n\
         ibox=-2/-1/0/1/2\n\
         irc=-2/-1/0/1/2\n\
         iarc=-2/-1/0/1/2\n",
    );
}

/// A plain bulk copy of a byte array whose first
/// element is negative: the copy reads every
/// element at its own position.
#[test]
fn negative_byte_bulk_copy() {
    assert_both(
        "neg-copy",
        r#"fn main() {
    let src = [-2i8, -1, 0, 1, 2];
    let mut dst = [0i8; 5];
    unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), dst.as_mut_ptr(), 5); }
    println!("b: {:?}", dst);
    println!("done");
}
"#,
        "b: [-2, -1, 0, 1, 2]\n\
         done\n",
    );
}

/// The sized control: an `Rc<i32>` `into_raw` /
/// `from_raw` round trip, the sized form of the
/// same rebase.
#[test]
fn sized_handle_roundtrip() {
    assert_both(
        "sized-roundtrip",
        r#"use std::rc::Rc;
fn main() {
    let r = Rc::new(7i32);
    let raw = Rc::into_raw(r);
    let back = unsafe { Rc::from_raw(raw) };
    println!("{}", *back);
    println!("strong={}", Rc::strong_count(&back));
}
"#,
        "7\n\
         strong=1\n",
    );
}
