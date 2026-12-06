//! Nested-position assignment under the MIR sysroot: a
//! mutation place that reaches a `String` or a `Vec`
//! through an ADT field step (a guest struct's field, a
//! tuple struct's element, a vector element's field), and
//! an element write into a storage-less buffer.
//!
//! Two remainders shared one assignment mechanism -- a
//! write the place walk denominated as a constant
//! aggregate ("expected mutable place, found constant
//! aggregate"):
//!
//! - `String::retain` (and its sibling real-body
//!   mutations) on a string nested in a guest struct's
//!   field stopped: the buffer-chain preparation was
//!   keyed on the root local's type, so for a root of
//!   struct type neither the chain preparation nor the
//!   buffer-chain completion engaged for the field's
//!   string, and the chain walk stood still on the
//!   abstract form -- the pointer it manufactured denoted
//!   the string value itself. Both preparations now walk
//!   the declared type from the place's root through the
//!   field steps (by the conversion-recorded field-type
//!   table) to the first `String`/`Vec` position and
//!   materialise there. The walk is keyed on declared
//!   types throughout: the table records no type for a
//!   field whose type mentions a generic parameter at its
//!   head, so type tracking ends there and no preparation
//!   fires inside a generic frame -- the boundary the
//!   root keying has always kept (a form-keyed
//!   generalisation over positions rewrote modelled
//!   std-internal state on generic frames and was
//!   withdrawn for it; the RefCell and generic controls
//!   below pin the boundary).
//! - A drained zero-sized vector's element transfer
//!   under the MIR sysroot stopped: the in-place collect
//!   writes each element back through the source buffer's
//!   fat pointer, whose base is the dangling address the
//!   storage-less buffer's construction formed, so the
//!   write's target resolved to the fat pointer value
//!   itself. Such a buffer's elements are elided-store
//!   slots no storage backs (the element reading's own
//!   judgement, in `slice_elements_ref`); a write at an
//!   in-bounds index of such a pointer updates nothing
//!   and now stands, while every other constant-aggregate
//!   write is still refused.
//!
//! Every expectation below is the native compiler's own
//! output for the same guest (exit code, stdout, and
//! stderr), required in the default configuration and
//! under the MIR sysroot alike. The MIR sysroot is a
//! host artifact, not a repo one: the tests locate it
//! through `SPARAGMOS_MIR_SYSROOT`, falling back to
//! `~/sysroot-mir-1.100.0-rel`, and skip when it is
//! absent (CI has none, and its behaviour must stay the
//! default one). The default-configuration tests need
//! no sysroot and always run.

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
        "sparagmos-driver-nested-assign-{}-{tag}",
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

/// Run `src` in both configurations and require the
/// exact exit code and stream contents; `stderr` names
/// the guest file with the placeholder `{path}`.
fn assert_both(
    tag: &str,
    src: &str,
    code: i32,
    stdout: &str,
    stderr: &str,
) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let stderr = stderr.replace("{path}", &guest.display().to_string());
    let out = run_driver(&guest, &[], &[]);
    assert_run(&format!("{tag}/default"), &out, code, stdout, &stderr);
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
        &[],
    );
    assert_run(&format!("{tag}/mir"), &out, code, stdout, &stderr);
}

/// A plain successful guest: exit code 0, the given
/// stdout, empty stderr, in both configurations.
fn assert_ok(tag: &str, src: &str, stdout: &str) {
    assert_both(tag, src, 0, stdout, "");
}

#[test]
fn field_retain() {
    assert_ok(
        "field-retain",
        r#"struct Holder { s: String, n: u32 }
fn main() {
    let mut h = Holder { s: String::from("aXbXcX"), n: 7 };
    h.s.retain(|c| c != 'X');
    println!("{} {}", h.s, h.n);
}
"#,
        "abc 7\n",
    );
}

#[test]
fn field_remove_and_push_str() {
    assert_ok(
        "field-remove-push",
        r#"struct Holder { s: String }
fn main() {
    let mut h = Holder { s: String::from("hello") };
    let first = h.s.remove(0);
    h.s.push_str("!");
    h.s.push('?');
    println!("{} [{}]", h.s, first);
}
"#,
        "ello!? [h]\n",
    );
}

#[test]
fn tuple_struct_field_retain() {
    assert_ok(
        "tuple-struct-retain",
        r#"struct Tup(String, u32);
fn main() {
    let mut t = Tup(String::from("a1b2c3"), 9);
    t.0.retain(|c| c.is_alphabetic());
    println!("{} {}", t.0, t.1);
}
"#,
        "abc 9\n",
    );
}

#[test]
fn nested_two_levels_retain() {
    assert_ok(
        "nested-two-levels",
        r#"struct Inner { s: String }
struct Outer { inner: Inner, tag: u32 }
fn main() {
    let mut o = Outer { inner: Inner { s: String::from("x-y-z") }, tag: 3 };
    o.inner.s.retain(|c| c != '-');
    println!("{} {}", o.inner.s, o.tag);
}
"#,
        "xyz 3\n",
    );
}

#[test]
fn vec_element_field_retain() {
    assert_ok(
        "vec-element-field",
        r#"struct Holder { s: String }
fn main() {
    let mut v = vec![
        Holder { s: String::from("aX") },
        Holder { s: String::from("bXc") },
    ];
    v[0].s.retain(|c| c != 'X');
    v[1].s.retain(|c| c != 'X');
    v[0].s.push_str("!");
    println!("{} {}", v[0].s, v[1].s);
}
"#,
        "a! bc\n",
    );
}

#[test]
fn field_retain_through_mut_ref() {
    assert_ok(
        "field-through-mut-ref",
        r#"struct Holder { s: String }
fn mutate(h: &mut Holder) {
    h.s.retain(|c| c != ' ');
}
fn main() {
    let mut h = Holder { s: String::from("a b c") };
    mutate(&mut h);
    println!("[{}]", h.s);
}
"#,
        "[abc]\n",
    );
}

#[test]
fn field_retain_from_utf8() {
    assert_ok(
        "field-from-utf8",
        r#"struct Holder { s: String }
fn main() {
    let mut h = Holder {
        s: String::from_utf8(vec![104, 101, 108, 108, 111]).unwrap(),
    };
    h.s.retain(|c| c != 'l');
    println!("out=[{}] len={}", h.s, h.s.len());
}
"#,
        "out=[heo] len=3\n",
    );
}

#[test]
fn field_retain_format_born() {
    assert_ok(
        "field-format-born",
        r#"struct Holder { s: String }
fn main() {
    let mut h = Holder { s: format!("a{}b{}c", "X", "X") };
    h.s.retain(|c| c != 'X');
    println!("[{}]", h.s);
}
"#,
        "[abc]\n",
    );
}

#[test]
fn field_vec_retain() {
    assert_ok(
        "field-vec-retain",
        r#"struct Bag { v: Vec<u32> }
fn main() {
    let mut b = Bag { v: vec![1, 2, 3, 4, 5, 6] };
    b.v.retain(|x| x % 2 == 0);
    println!("{:?}", b.v);
}
"#,
        "[2, 4, 6]\n",
    );
}

#[test]
fn zst_drain_collect() {
    assert_ok(
        "zst-drain-collect",
        r#"fn main() {
    let mut v: Vec<()> = vec![(), ()];
    let mut w: Vec<i32> = vec![1, 2, 3, 4];
    println!("len={} wlen={}", v.len(), w.len());
    let d: Vec<()> = v.drain(..).collect();
    println!("dlen={} after={}", d.len(), v.len());
}
"#,
        "len=2 wlen=4\ndlen=2 after=0\n",
    );
}

#[test]
fn zst_drain_partial_drop() {
    assert_ok(
        "zst-drain-partial",
        r#"struct Z;
impl Drop for Z {
    fn drop(&mut self) {
        println!("drop");
    }
}
fn main() {
    let mut v = vec![Z, Z, Z];
    {
        let mut d = v.drain(..1);
        let _x = d.next().unwrap();
        println!("took");
    }
    println!("len {}", v.len());
}
"#,
        "took\ndrop\nlen 2\ndrop\ndrop\n",
    );
}

#[test]
fn zst_drain_full_macro() {
    assert_ok(
        "zst-drain-full-macro",
        r#"use std::sync::atomic::{AtomicUsize, Ordering};
static DROPS: AtomicUsize = AtomicUsize::new(0);
struct Z;
impl Drop for Z {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::SeqCst);
    }
}
fn main() {
    let mut v = vec![Z, Z];
    let mut n = 0;
    for _ in v.drain(..) {
        n += 1;
    }
    println!("n={} drops={} len={}", n, DROPS.load(Ordering::SeqCst), v.len());
}
"#,
        "n=2 drops=2 len=0\n",
    );
}

#[test]
fn refcell_field_read_control() {
    // Control (verified identical on the parent base):
    // a `RefCell` field's modelled state is read through
    // its borrow; the nested preparation must not rewrite
    // it (its walk stops at the deref step, and the
    // field-type table gives it no `String` position).
    assert_ok(
        "refcell-read-control",
        r#"use std::cell::RefCell;
struct Cell { r: RefCell<String> }
fn main() {
    let c = Cell { r: RefCell::new(String::from("hello")) };
    let b = c.r.borrow();
    println!("[{}] {}", b, b.len());
}
"#,
        "[hello] 5\n",
    );
}

#[test]
fn refcell_guard_format_control() {
    // The plain-cell sibling of the field control above:
    // formatting the guard itself (not a read through it)
    // runs the converted `Ref` fmt bodies, whose deref of
    // the guard's value pointer meets the value still in
    // its wrapper-aggregate form at the `UnsafeCell` place
    // with the `String` payload in data form.
    assert_ok(
        "refcell-guard-format",
        r#"use std::cell::RefCell;
fn main() {
    let c = RefCell::new(String::from("hello"));
    let b = c.borrow();
    println!("[{}] {}", b, b.len());
}
"#,
        "[hello] 5\n",
    );
}

#[test]
fn refcell_scalar_mutation_control() {
    // Control (verified identical on the parent base):
    // a modelled read-modify-write through a `RefCell`
    // borrow on a scalar field.
    assert_ok(
        "refcell-scalar-control",
        r#"use std::cell::RefCell;
struct Cell { r: RefCell<u32> }
fn main() {
    let c = Cell { r: RefCell::new(41) };
    *c.r.borrow_mut() += 1;
    println!("{}", c.r.borrow());
}
"#,
        "42\n",
    );
}

#[test]
fn generic_wrap_read_control() {
    // Control (verified identical on the parent base):
    // a generic struct's field mentions the parameter at
    // its head, so the field-type table records no type
    // for it and type tracking ends there -- reads over
    // the field behave exactly as they did.
    assert_ok(
        "generic-wrap-control",
        r#"struct Wrap<T> { v: T }
fn main() {
    let w = Wrap { v: String::from("hey") };
    let s = w.v.clone();
    println!("[{}] {}", s, w.v.len());
}
"#,
        "[hey] 3\n",
    );
}
