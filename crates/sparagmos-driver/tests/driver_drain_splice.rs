//! The `Drain` / `Splice` family executing std's real
//! bodies under the MIR sysroot, and the `vec::IntoIter`
//! snapshot over vectors in their real aggregate form.
//!
//! A `Splice`'s destructor is std's own body: it drains
//! the remainder through a `by_ref().for_each(drop)`,
//! then moves the tail back over the hole, filling from
//! the replacement iterator (or extending the vector
//! with it when no tail remains). Running that body end
//! to end needed four mechanisms this file's guests pin:
//!
//! - The body's closure constants convert: the
//!   `for_each` combinator's constant nests a closure
//!   whose capture is a second closure whose capture is
//!   the `FnDef` for `std::mem::drop`. A closure capture
//!   that is itself a closure or a function definition
//!   now converts to the same constant the standalone
//!   form gets, instead of failing the whole constant.
//! - The reach walk demands that `FnDef`'s body: a
//!   function definition nested inside closure captures
//!   is invisible to a walk that only recognises direct
//!   `FnDef` operands, so the walk descends into closure
//!   capture tuples. Without the body, the glue plan's
//!   destructor lookup for the `Splice` failed with an
//!   unknown function in both configurations.
//! - A `Splice` steps as its drain: `next` / `next_back`
//!   on the two-field `[drain, replace_with]` state
//!   delegate to the drain step on the first field, and
//!   `into_iter` on a `Splice` is the identity, as it is
//!   for `Drain`.
//! - The drain inside a `String`'s `replace_range`
//!   carries byte-offset pointers into the string's
//!   buffer allocation (the shape the real `Vec::drain`
//!   body builds over real storage), with no element
//!   step to read an index from: the drain step reads
//!   exhaustion as pointer equality and advances by the
//!   byte step at the element size its tag names. The
//!   `size_hint` the destructor's extend path asks for
//!   forwards through a `&mut` receiver whose stored
//!   value is the reference itself, as the step machines
//!   already forwarded.
//!
//! The `vec::IntoIter` guests pin the snapshot the
//! `into_iter` conversion builds over a vector in its
//! real aggregate form: the form's fields are its
//! bookkeeping (the `RawVec` buffer and the length), so
//! the snapshot reads the elements from the buffer the
//! pointer denotes -- including the grown vector, whose
//! buffer pointer spells the base as its first element
//! (a trailing index-0 step) and whose element reading
//! retries at the base position.
//!
//! A `replace_range` that consumes the whole tail
//! (`tail_len == 0`) fills through the vector's extend
//! path: that path's bulk loop once appended nothing
//! under the MIR configuration, because the length its
//! writes produce is committed only by a guard's drop
//! inside the consumer's closure. The consumed-callable
//! drop is now accounted (see `driver_extend_bulk`), so
//! the full-range guest below pins both configurations,
//! as the fill-path guests pin the destructor.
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
        "sparagmos-driver-drain-splice-{}-{tag}",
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

/// A splice consumed by `collect`: the removed range
/// comes out of the iterator steps, and dropping the
/// exhausted splice moves the tail over the hole.
const SPLICE_COLLECT_GUEST: &str = r#"fn main() {
    let mut v = vec![1, 2, 3, 4, 5];
    let removed: Vec<i32> = v.splice(1..3, [9, 9, 9]).collect();
    println!("removed={removed:?} v={v:?}");
}
"#;

const SPLICE_COLLECT_STDOUT: &str = "removed=[2, 3] v=[1, 9, 9, 9, 4, 5]\n";

/// A splice through its own `into_iter`: the identity
/// conversion hands the splice value to the iterator
/// machinery unchanged.
const SPLICE_INTO_ITER_GUEST: &str = r#"fn main() {
    let mut v = vec![1, 2, 3, 4, 5];
    let mut it = v.splice(1..3, [9]).into_iter();
    println!("first={:?}", it.next());
    let rest: Vec<i32> = it.collect();
    println!("rest={rest:?} v={v:?}");
}
"#;

const SPLICE_INTO_ITER_STDOUT: &str = "first=Some(2)\nrest=[3] v=[1, 9, 4, 5]\n";

/// A splice dropped without any step: the destructor
/// alone drains the range and fills the replacement.
/// This is the shape whose glue lookup failed with an
/// unknown function in both configurations.
const SPLICE_DROP_ONLY_GUEST: &str = r#"fn main() {
    let mut v = vec![1, 2, 3, 4];
    {
        let _sp = v.splice(1..3, [9, 9, 9]);
    }
    println!("v={v:?}");
}
"#;

const SPLICE_DROP_ONLY_STDOUT: &str = "v=[1, 9, 9, 9, 4]\n";

/// Front and back steps composing on a splice and on a
/// drain, with the drops closing both.
const SPLICE_NEXT_BACK_GUEST: &str = r#"fn main() {
    let mut v = vec![1, 2, 3, 4, 5];
    let mut sp = v.splice(1..4, [9]);
    println!("b1={:?}", sp.next_back());
    println!("b2={:?}", sp.next_back());
    println!("f1={:?}", sp.next());
    println!("b3={:?}", sp.next_back());
    drop(sp);
    println!("v={v:?}");
    let mut w = vec![1, 2, 3, 4, 5];
    let mut d = w.drain(1..4);
    println!("d1={:?}", d.next_back());
    println!("d2={:?}", d.next());
    drop(d);
    println!("w={w:?}");
}
"#;

const SPLICE_NEXT_BACK_STDOUT: &str = "b1=Some(4)\nb2=Some(3)\nf1=Some(2)\nb3=None\nv=[1, 9, 5]\nd1=Some(4)\nd2=Some(2)\nw=[1, 5]\n";

/// A splice whose replacement is an empty vector's
/// iterator: the destructor's fill reads from the
/// real-layout `vec::IntoIter` replacement and stops at
/// its end.
const SPLICE_EMPTY_REPLACEMENT_GUEST: &str = r#"fn main() {
    let mut v = vec![1, 2, 3, 4, 5];
    let sp = v.splice(1..3, Vec::<i32>::new());
    drop(sp);
    println!("v={v:?}");
}
"#;

const SPLICE_EMPTY_REPLACEMENT_STDOUT: &str = "v=[1, 4, 5]\n";

/// A drain consumed through `by_ref().for_each(..)`
/// with a closure accumulating the items: the same
/// combinator shape the splice destructor uses, over a
/// plain closure capture.
const DRAIN_BYREF_FOREACH_GUEST: &str = r#"fn main() {
    let mut v = vec![1, 2, 3, 4, 5];
    let mut d = v.drain(1..3);
    let mut sum = 0;
    d.by_ref().for_each(|x| sum += x);
    println!("sum={sum}");
    drop(d);
    println!("v={v:?}");
}
"#;

const DRAIN_BYREF_FOREACH_STDOUT: &str = "sum=5\nv=[1, 4, 5]\n";

/// `String::replace_range` over a surviving tail: the
/// destructor drains the removed bytes through the
/// byte-offset drain pointers and fills the replacement
/// from the byte iterator.
const REPLACE_RANGE_FILL_GUEST: &str = r#"fn main() {
    let mut s = String::from("hello world");
    s.replace_range(6..8, "XYZ");
    println!("{s}");
    let mut t = String::from("abcdef");
    t.replace_range(2..4, "XYZ");
    println!("{t}");
}
"#;

const REPLACE_RANGE_FILL_STDOUT: &str = "hello XYZrld\nabXYZef\n";

/// `String::replace_range` consuming the whole tail:
/// the fill goes through the vector extend path (see
/// the module comment).
const REPLACE_RANGE_FULL_GUEST: &str = r#"fn main() {
    let mut u = String::from("hello world");
    u.replace_range(6..11, "there");
    println!("{u}");
    let mut w = String::from("hello");
    w.replace_range(5..5, "!");
    println!("{w}");
}
"#;

const REPLACE_RANGE_FULL_STDOUT: &str = "hello there\nhello!\n";

/// `vec::IntoIter` over vectors in their real aggregate
/// form, built by pushes, by conversion and by collect:
/// the length, the steps and the sum all read the
/// buffer's elements, not the form's bookkeeping.
const VEC_INTO_ITER_FORMS_GUEST: &str = r#"fn main() {
    let mut v: Vec<i32> = Vec::new();
    v.push(10); v.push(20); v.push(30);
    println!("push sum={} len={}", v.clone().into_iter().sum::<i32>(), v.into_iter().len());
    let w: Vec<i32> = Vec::from([1, 2, 3, 4]);
    let mut it = w.into_iter();
    println!("from first={:?} rest_sum={}", it.next(), it.sum::<i32>());
    let c: Vec<i32> = (0..5).collect();
    println!("collect sum={}", c.into_iter().sum::<i32>());
}
"#;

const VEC_INTO_ITER_FORMS_STDOUT: &str =
    "push sum=60 len=3\nfrom first=Some(1) rest_sum=9\ncollect sum=10\n";

#[test]
fn splice_collects_in_both_configurations() {
    assert_default_run(
        "splice-collect",
        SPLICE_COLLECT_GUEST,
        0,
        SPLICE_COLLECT_STDOUT,
        "",
    );
    assert_mir_run(
        "splice-collect",
        SPLICE_COLLECT_GUEST,
        0,
        SPLICE_COLLECT_STDOUT,
        "",
    );
}

#[test]
fn splice_into_iter_in_both_configurations() {
    assert_default_run(
        "splice-into-iter",
        SPLICE_INTO_ITER_GUEST,
        0,
        SPLICE_INTO_ITER_STDOUT,
        "",
    );
    assert_mir_run(
        "splice-into-iter",
        SPLICE_INTO_ITER_GUEST,
        0,
        SPLICE_INTO_ITER_STDOUT,
        "",
    );
}

#[test]
fn splice_drop_only_in_both_configurations() {
    assert_default_run(
        "splice-drop-only",
        SPLICE_DROP_ONLY_GUEST,
        0,
        SPLICE_DROP_ONLY_STDOUT,
        "",
    );
    assert_mir_run(
        "splice-drop-only",
        SPLICE_DROP_ONLY_GUEST,
        0,
        SPLICE_DROP_ONLY_STDOUT,
        "",
    );
}

#[test]
fn splice_next_back_in_both_configurations() {
    assert_default_run(
        "splice-next-back",
        SPLICE_NEXT_BACK_GUEST,
        0,
        SPLICE_NEXT_BACK_STDOUT,
        "",
    );
    assert_mir_run(
        "splice-next-back",
        SPLICE_NEXT_BACK_GUEST,
        0,
        SPLICE_NEXT_BACK_STDOUT,
        "",
    );
}

#[test]
fn splice_empty_replacement_in_both_configurations() {
    assert_default_run(
        "splice-empty-replacement",
        SPLICE_EMPTY_REPLACEMENT_GUEST,
        0,
        SPLICE_EMPTY_REPLACEMENT_STDOUT,
        "",
    );
    assert_mir_run(
        "splice-empty-replacement",
        SPLICE_EMPTY_REPLACEMENT_GUEST,
        0,
        SPLICE_EMPTY_REPLACEMENT_STDOUT,
        "",
    );
}

#[test]
fn drain_byref_foreach_in_both_configurations() {
    assert_default_run(
        "drain-byref-foreach",
        DRAIN_BYREF_FOREACH_GUEST,
        0,
        DRAIN_BYREF_FOREACH_STDOUT,
        "",
    );
    assert_mir_run(
        "drain-byref-foreach",
        DRAIN_BYREF_FOREACH_GUEST,
        0,
        DRAIN_BYREF_FOREACH_STDOUT,
        "",
    );
}

#[test]
fn replace_range_fill_in_both_configurations() {
    assert_default_run(
        "replace-range-fill",
        REPLACE_RANGE_FILL_GUEST,
        0,
        REPLACE_RANGE_FILL_STDOUT,
        "",
    );
    assert_mir_run(
        "replace-range-fill",
        REPLACE_RANGE_FILL_GUEST,
        0,
        REPLACE_RANGE_FILL_STDOUT,
        "",
    );
}

#[test]
fn replace_range_full_tail_in_both_configurations() {
    assert_default_run(
        "replace-range-full",
        REPLACE_RANGE_FULL_GUEST,
        0,
        REPLACE_RANGE_FULL_STDOUT,
        "",
    );
    assert_mir_run(
        "replace-range-full",
        REPLACE_RANGE_FULL_GUEST,
        0,
        REPLACE_RANGE_FULL_STDOUT,
        "",
    );
}

#[test]
fn vec_into_iter_forms_in_both_configurations() {
    assert_default_run(
        "vec-into-iter-forms",
        VEC_INTO_ITER_FORMS_GUEST,
        0,
        VEC_INTO_ITER_FORMS_STDOUT,
        "",
    );
    assert_mir_run(
        "vec-into-iter-forms",
        VEC_INTO_ITER_FORMS_GUEST,
        0,
        VEC_INTO_ITER_FORMS_STDOUT,
        "",
    );
}
