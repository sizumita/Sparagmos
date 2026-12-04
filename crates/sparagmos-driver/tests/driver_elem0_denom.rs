//! Composite elements of a `Vec` buffer under the MIR
//! sysroot: the buffer's first denomination of a composite
//! element. Three denomination judgements priced an element
//! position as something else, and each is now judged by
//! the type evidence on record rather than by the value's
//! shape alone:
//!
//! - A whole-root write of one element through the
//!   buffer's base pointer (the `with_capacity` push
//!   shape): a tuple value was taken for the block's own
//!   array value and replaced the element sequence, so
//!   the next element's write landed inside element 0.
//!   The write's pointee type now judges: a non-sequence
//!   pointee matching the block's recorded element
//!   denomination names one element, and a tuple value
//!   under it is that element (both the handle-held
//!   projected write and the memory-backed element write
//!   apply the judgement).
//! - An element position read back through a pair of
//!   index steps (the slot step and the element step a
//!   slice base formed at the block's first element
//!   carries): the pair was absorbed into the head
//!   element whenever the head's shape had room for the
//!   second index, so a pair element's own fields took
//!   the step and the walk landed in the first field's
//!   interior. The block's recorded element type now
//!   judges: only a sequence element type absorbs the
//!   pair; anything else flattens it into the single
//!   element index it names.
//! - A byte-offset position (a byte-displaced pointer
//!   into the buffer, folded to a byte-slot index) whose
//!   remaining steps enter a composite element's field
//!   chain: the byte denomination served it, handing
//!   back the element's first byte as the field's value
//!   (a string field's pointer leaf read as an integer).
//!   When the position was denominated by the displaced
//!   pointer (the read's target carries a byte-offset
//!   step), the block's record denominates a wider
//!   aggregate, and the offset is a whole number of
//!   elements, the recorded element's pricing now takes
//!   the position, as it already did for field steps
//!   past the first. Plain index walks keep the byte
//!   denomination: their positions are byte composition,
//!   not displaced-pointer denominations.
//!
//! Before the fixes, in this configuration, a
//! `Vec::with_capacity` of `(String, i32)` pairs read
//! element 0's second field back as the string's
//! capacity, and a grown `Vec::new` buffer stopped on
//! the same fields; the default configuration was
//! unaffected. Pair elements produced by the retired
//! B-tree iterators reach the same positions through
//! `take(n).collect()`.
//!
//! Named remainder:
//!
//! - A `vec![...]` literal read back directly: the array
//!   is first stored as a union payload (the `MaybeUninit`
//!   storage of the boxed array the macro builds), and
//!   the handle fiction keeps that union denomination,
//!   while buffer reads denominate the same fiction as
//!   the flat element sequence. Element 0's fields
//!   mis-read the same way there (the second field reads
//!   as the string's capacity). That is the union-storage
//!   denomination of a boxed array turned buffer, a
//!   separate shape from the element denominations
//!   above, and it is recorded on the phase-2 issue.
//!   Collecting the same literal's elements into a fresh
//!   buffer (guests below) is served, because the
//!   collect path stores the elements in the buffer's
//!   own denomination.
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
        "sparagmos-driver-elem0-{}-{tag}",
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
fn with_capacity_pair_push() {
    assert_both(
        "with-capacity-pair-push",
        r#"fn main() {
    let mut v: Vec<(String, i32)> = Vec::with_capacity(2);
    v.push(("one".to_string(), 1));
    v.push(("two".to_string(), 2));
    println!("{:?}", v);
}
"#,
        "[(\"one\", 1), (\"two\", 2)]\n",
    );
}

#[test]
fn new_pair_push_fields() {
    assert_both(
        "new-pair-push-fields",
        r#"fn main() {
    let mut v: Vec<(String, i32)> = Vec::new();
    v.push(("one".to_string(), 1));
    v.push(("two".to_string(), 2));
    println!("e0.1={} e1.0={} e1.1={}", v[0].1, v[1].0, v[1].1);
}
"#,
        "e0.1=1 e1.0=two e1.1=2\n",
    );
}

#[test]
fn with_capacity_three_pairs() {
    assert_both(
        "with-capacity-three-pairs",
        r#"fn main() {
    let mut v: Vec<(String, i32)> = Vec::with_capacity(4);
    v.push(("one".to_string(), 1));
    v.push(("two".to_string(), 2));
    v.push(("three".to_string(), 3));
    println!("{:?}", v);
}
"#,
        "[(\"one\", 1), (\"two\", 2), (\"three\", 3)]\n",
    );
}

#[test]
fn pair_collect_trusted_len() {
    assert_both(
        "pair-collect-trusted-len",
        r#"fn main() {
    let mut v: Vec<(String, i32)> = Vec::new();
    v.push(("one".to_string(), 1));
    v.push(("two".to_string(), 2));
    let w: Vec<(String, i32)> = v.into_iter().take(2).collect();
    println!("{:?}", w);
}
"#,
        "[(\"one\", 1), (\"two\", 2)]\n",
    );
}

#[test]
fn pair_collect_from_array() {
    assert_both(
        "pair-collect-from-array",
        r#"fn main() {
    let v: Vec<(String, i32)> = [("one".to_string(), 1), ("two".to_string(), 2)]
        .into_iter()
        .collect();
    println!("{:?}", v);
}
"#,
        "[(\"one\", 1), (\"two\", 2)]\n",
    );
}

#[test]
fn struct_elements() {
    assert_both(
        "struct-elements",
        r#"struct P {
    s: String,
    n: i32,
}
fn main() {
    let mut v: Vec<P> = Vec::new();
    v.push(P { s: "one".to_string(), n: 1 });
    v.push(P { s: "two".to_string(), n: 2 });
    println!("{} {} {} {}", v[0].s, v[0].n, v[1].s, v[1].n);
}
"#,
        "one 1 two 2\n",
    );
}

#[test]
fn nested_array_elements() {
    assert_both(
        "nested-array-elements",
        r#"fn main() {
    let v: Vec<[i32; 3]> = vec![[1, 2, 3], [4, 5, 6]];
    println!("{} {} {}", v[0][1], v[1][0], v[1][2]);
}
"#,
        "2 4 6\n",
    );
}

#[test]
fn string_pair_elements() {
    assert_both(
        "string-pair-elements",
        r#"fn main() {
    let mut v: Vec<(String, String)> = Vec::new();
    v.push(("one".to_string(), "two".to_string()));
    println!("e0.1={}", v[0].1);
}
"#,
        "e0.1=two\n",
    );
}

#[test]
fn reversed_pair_with_capacity() {
    assert_both(
        "reversed-pair-with-capacity",
        r#"fn main() {
    let mut v: Vec<(i32, String)> = Vec::with_capacity(2);
    v.push((1, "one".to_string()));
    v.push((2, "two".to_string()));
    println!("{:?}", v);
}
"#,
        "[(1, \"one\"), (2, \"two\")]\n",
    );
}
