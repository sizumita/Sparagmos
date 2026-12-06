//! The index family under the MIR sysroot (phase 2,
//! Issue #1163, census family (b)-2 tranche 2): the
//! `Index` / `IndexMut` method claims, retired via
//! `mir_std_index_kind`, and the slice / string
//! index-failure leaves they shadowed --
//! `core::slice::index::slice_index_fail`,
//! `core::str::slice_error_fail` and
//! `core::slice::index::RangeError::report` -- retired
//! with the panic-report family (see
//! `mir_std_panic_kind`) now that the collected index
//! impl bodies call them. Under that configuration the
//! reach walk demands the impl body the compiler
//! selected for every instance a converted body names
//! -- the slice, array, `Vec`, `String`, `str` and
//! map impls, and a guest's own -- and conversion binds
//! it in place of the sequence model, which read the
//! receiver as a sequence and computed the failure
//! reports itself through the shared message helpers.
//!
//! What the retirement changes observably under the
//! MIR sysroot, each pinned below (the default
//! configuration is byte-identical to the base
//! everywhere: the models serve there as before):
//!
//! - The range reports take std's own branch order.
//!   The helpers judge the end bound before the start
//!   bound, so a range whose start is out of bounds is
//!   reported as an end failure (`&v[7..8]` on length 5
//!   reports `range end index 8`); the collected
//!   `slice_index_fail` body judges the start first
//!   and reports `range start index 7`. The same
//!   correction reaches the `RangeFrom` shape (the
//!   model reports `slice index starts at 9 but ends
//!   at 5` where core reports the start bound), the
//!   `RangeToInclusive` shape (the model adds one to
//!   the end before reporting it, and answers
//!   `range end index overflow` for `..=usize::MAX`;
//!   core reports the end as written), and the
//!   mutable range shape.
//! - The string reports take std's own wording. The
//!   helpers close the parenthesis after the byte
//!   range (`(bytes 1..3) of string`); the collected
//!   `slice_error_fail` body writes `(bytes 1..3 of
//!   string)`.
//! - A `String` element read out of a `Vec` and then
//!   range-sliced yields the slice: the model served
//!   `&vs[0][1..]` with an empty string under the MIR
//!   sysroot (the element's stored length did not
//!   reach the model's slice), where the collected
//!   bodies read the element's own storage.
//! - The `(Bound, Bound)` pair shapes run: the model
//!   rejects a tuple index outright (`expected integer
//!   index, found tuple`), so the default
//!   configuration stops; the collected pair impl
//!   runs through `RangeError::report`, whose leaf
//!   retired with this family.
//!
//! The default configuration keeps the models, so the
//! battery pins its reports as they stand there --
//! the branch and wording differences above are the
//! model's own, recorded in `driver_panic_leaves`'
//! docs as the shadowing family's remainders; this
//! family's retirement is what removes them under the
//! MIR sysroot.
//!
//! Every expectation below is the native compiler's
//! own output for the same guest (exit code, stdout,
//! and the panic report on stderr, file/line/column
//! included), required under the MIR sysroot; the
//! default configuration is required to match it
//! except where a note above says the model differs,
//! in which case the model's own output is pinned for
//! that half. The MIR sysroot is a host artifact, not
//! a repo one: the tests locate it through
//! `SPARAGMOS_MIR_SYSROOT`, falling back to
//! `~/sysroot-mir-1.100.0-rel`, and skip when it is
//! absent (CI has none, and its behaviour must stay
//! the default one). The default-configuration tests
//! need no sysroot and always run.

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
        "sparagmos-driver-indexretire-{}-{tag}",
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

fn run_mir(src: &Path) -> Option<Output> {
    mir_sysroot().map(|sysroot| {
        run_driver(
            src,
            &["--mir-sysroot", sysroot.to_str().unwrap()],
            &[],
        )
    })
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
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_run(&format!("{tag}/mir"), &out, code, stdout, &stderr);
}

/// A failing guest: exit code 101, empty stdout, and
/// the panic report `report` (with its location line)
/// on stderr.
fn assert_panic_both(tag: &str, src: &str, location: &str, report: &str) {
    let stderr = format!(
        "\nthread 'main' (1) panicked at {{path}}:{location}:\n{report}\
         \nnote: run with `RUST_BACKTRACE=1` environment variable \
         to display a backtrace\n"
    );
    assert_both(tag, src, 101, "", &stderr);
}

/// A failing guest whose report the index model words
/// differently in the default configuration: exit code
/// 101 and empty stdout in both, the model's own
/// report pinned for the default half and the native
/// report for the MIR half.
fn assert_panic_split(
    tag: &str,
    src: &str,
    location: &str,
    default_report: &str,
    mir_report: &str,
) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let build = |report: &str| {
        format!(
            "\nthread 'main' (1) panicked at {}:{location}:\n{report}\
             \nnote: run with `RUST_BACKTRACE=1` environment variable \
             to display a backtrace\n",
            guest.display()
        )
    };
    let out = run_driver(&guest, &[], &[]);
    assert_run(&format!("{tag}/default"), &out, 101, "", &build(default_report));
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_run(&format!("{tag}/mir"), &out, 101, "", &build(mir_report));
}

/// A guest the index model cannot serve at all (the
/// `(Bound, Bound)` pair shapes): the default
/// configuration stops with exit code 2 and no output;
/// under the MIR sysroot the guest runs with the exact
/// exit code and stream contents given.
fn assert_default_stops_mir(
    tag: &str,
    src: &str,
    mir_code: i32,
    mir_stdout: &str,
    mir_stderr: &str,
) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_eq!(
        out.status.code(),
        Some(2),
        "guest {tag}/default should stop: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "",
        "guest {tag}/default printed stdout before stopping"
    );
    let Some(out) = run_mir(&guest) else {
        return;
    };
    let mir_stderr = mir_stderr.replace("{path}", &guest.display().to_string());
    assert_run(&format!("{tag}/mir"), &out, mir_code, mir_stdout, &mir_stderr);
}

#[test]
fn vec_and_slice_indexing() {
    assert_both(
        "vec-ok",
        r#"fn main() {
    let v = vec![10, 20, 30, 40];
    println!("elem {} {} {}", v[0], v[3], v[1 + 1]);
    println!("full {:?}", &v[..]);
    println!("from {:?}", &v[2..]);
    println!("to {:?}", &v[..2]);
    println!("range {:?}", &v[1..3]);
    println!("incl {:?}", &v[1..=2]);
    println!("toincl {:?}", &v[..=1]);
    let s: &[i32] = &v;
    println!("slice {} {:?}", s[2], &s[1..]);
    let a = [5, 6, 7];
    println!("array {} {:?}", a[1], &a[..2]);
    let nested = vec![vec![1, 2], vec![3, 4, 5]];
    println!("nested {} {:?}", nested[1][2], &nested[0][..]);
    let vs = vec!["aa".to_string(), "bbb".to_string()];
    println!("strings {} {:?}", vs[1], &vs[0][1..]);
    let b: Box<[i32]> = vec![8, 9].into_boxed_slice();
    println!("boxed {}", b[1]);
    let mut dq = std::collections::VecDeque::from([4, 5, 6]);
    println!("deque {}", dq[2]);
    dq[0] = 44;
    println!("deque-mut {:?}", dq);
    let idx = 2usize;
    println!("var {}", v[idx]);
}
"#,
        0,
        "elem 10 40 30\n\
         full [10, 20, 30, 40]\n\
         from [30, 40]\n\
         to [10, 20]\n\
         range [20, 30]\n\
         incl [20, 30]\n\
         toincl [10, 20]\n\
         slice 30 [20, 30, 40]\n\
         array 6 [5, 6]\n\
         nested 5 [1, 2]\n\
         strings bbb \"a\"\n\
         boxed 9\n\
         deque 6\n\
         deque-mut [44, 5, 6]\n\
         var 30\n",
        "",
    );
}

#[test]
fn str_and_string_indexing() {
    assert_both(
        "str-ok",
        r#"fn main() {
    let s = "héllo";
    println!("len {}", s.len());
    println!("a {:?}", &s[..1]);
    println!("b {:?}", &s[1..3]);
    println!("c {:?}", &s[3..]);
    println!("d {:?}", &s[..3]);
    println!("e {:?}", &s[..]);
    println!("f {:?}", &s[3..4]);
    let owned = String::from("héllo");
    println!("g {:?}", &owned[1..3]);
    println!("h {:?}", &owned[..]);
    let t = "abcdef";
    println!("i {:?} {:?} {:?}", &t[2..5], &t[..=3], &t[4..]);
    let u = String::from("abcdef");
    println!("j {:?}", &u[1..=2]);
}
"#,
        0,
        "len 6\n\
         a \"h\"\n\
         b \"é\"\n\
         c \"llo\"\n\
         d \"hé\"\n\
         e \"héllo\"\n\
         f \"l\"\n\
         g \"é\"\n\
         h \"héllo\"\n\
         i \"cde\" \"abcd\" \"ef\"\n\
         j \"bc\"\n",
        "",
    );
}

#[test]
fn index_mut_writes() {
    assert_both(
        "mut-ok",
        r#"fn main() {
    let mut v = vec![1, 2, 3, 4];
    v[0] = 10;
    v[1..3][0] = 22;
    v[3] += 100;
    println!("vec {:?}", v);
    let mut a = [1, 2, 3];
    a[2] = 33;
    a[..2][1] = 22;
    println!("array {:?}", a);
    let sl: &mut [i32] = &mut v[1..];
    sl[0] = 77;
    println!("slice {:?}", v);
    let mut vs = vec![String::from("aa"), String::from("bb")];
    vs[1].push('c');
    println!("strings {:?}", vs);
    let mut nested = vec![vec![1, 2], vec![3, 4]];
    nested[0][1] = 20;
    nested[1][0] += 30;
    println!("nested {:?}", nested);
}
"#,
        0,
        "vec [10, 22, 3, 104]\n\
         array [1, 22, 33]\n\
         slice [10, 77, 3, 104]\n\
         strings [\"aa\", \"bbc\"]\n\
         nested [[1, 20], [33, 4]]\n",
        "",
    );
}

#[test]
fn map_indexing() {
    assert_both(
        "map-ok",
        r#"use std::collections::{BTreeMap, HashMap};
fn main() {
    let mut m = HashMap::new();
    m.insert("one", 1);
    m.insert("two", 2);
    println!("hash {} {}", m["one"], m["two"]);
    let mut b = BTreeMap::new();
    b.insert(3, "three");
    b.insert(1, "one");
    println!("btree {} {}", b[&3], b[&1]);
    let key = String::from("two");
    println!("owned-key {}", m[key.as_str()]);
}
"#,
        0,
        "hash 1 2\n\
         btree three one\n\
         owned-key 2\n",
        "",
    );
}

#[test]
fn custom_index_impl() {
    assert_both(
        "custom-ok",
        r#"use std::ops::{Index, IndexMut};
struct Grid {
    cells: [i32; 6],
    width: usize,
}
impl Index<(usize, usize)> for Grid {
    type Output = i32;
    fn index(&self, (r, c): (usize, usize)) -> &i32 {
        &self.cells[r * self.width + c]
    }
}
impl IndexMut<(usize, usize)> for Grid {
    fn index_mut(&mut self, (r, c): (usize, usize)) -> &mut i32 {
        &mut self.cells[r * self.width + c]
    }
}
fn main() {
    let mut g = Grid { cells: [1, 2, 3, 4, 5, 6], width: 3 };
    println!("custom {} {}", g[(0, 1)], g[(1, 2)]);
    g[(1, 0)] = 40;
    println!("custom-mut {:?}", g.cells);
}
"#,
        0,
        "custom 2 6\n\
         custom-mut [1, 2, 3, 40, 5, 6]\n",
        "",
    );
}

#[test]
fn index_methods_as_values() {
    assert_both(
        "value",
        r#"use std::ops::Index;
fn main() {
    let v = vec![10, 20, 30];
    let f = <Vec<i32> as Index<usize>>::index;
    println!("value {}", f(&v, 2));
    let g = <[i32] as Index<usize>>::index;
    let s: &[i32] = &v;
    println!("slice-value {}", g(s, 0));
    let h = <str as Index<std::ops::Range<usize>>>::index;
    println!("str-value {:?}", h("hello", 1..3));
}
"#,
        0,
        "value 30\n\
         slice-value 10\n\
         str-value \"el\"\n",
        "",
    );
}

#[test]
fn index_mut_as_value_and_full_range() {
    assert_both(
        "mut-value",
        r#"fn main() {
    let mut v = vec![1, 2, 3];
    let x = &mut v[..];
    x[0] = 9;
    x[2] += 30;
    println!("{:?}", v);
    let f = <Vec<i32> as std::ops::IndexMut<usize>>::index_mut;
    let m = f(&mut v, 1);
    *m = 22;
    println!("{:?}", v);
}
"#,
        0,
        "[9, 2, 33]\n\
         [9, 22, 33]\n",
        "",
    );
}

#[test]
fn bulk_built_indexing() {
    assert_both(
        "bulk",
        r#"fn main() {
    let nested: Vec<Vec<i32>> = (0..3).map(|i| vec![i, i + 10]).collect();
    println!("bulk {} {:?}", nested[2][1], &nested[1][..]);
    let cloned = nested.clone();
    println!("clone {} {:?}", cloned[0][0], &cloned[2][..1]);
    let strs: Vec<String> = ["a", "bb", "ccc"].iter().map(|s| s.to_string()).collect();
    println!("strs {} {:?}", strs[2], &strs[1][1..]);
    let flat: Vec<i32> = (0..5).map(|i| i * i).collect();
    println!("flat {} {:?}", flat[3], &flat[1..4]);
    let mut pushed: Vec<Vec<i32>> = Vec::new();
    for i in 0..2 {
        pushed.push(vec![i, i + 1]);
    }
    println!("pushed {}", pushed[1][1]);
}
"#,
        0,
        "bulk 12 [1, 11]\n\
         clone 0 [2]\n\
         strs ccc \"b\"\n\
         flat 9 [1, 4, 9]\n\
         pushed 2\n",
        "",
    );
}

#[test]
fn smart_pointer_indexing() {
    assert_both(
        "smartptr",
        r#"use std::rc::Rc;
fn main() {
    let rc: Rc<[i32]> = Rc::from([7, 8, 9]);
    println!("rc {} {:?}", rc[1], &rc[..2]);
    let b: Box<str> = "héllo".into();
    println!("boxstr {:?}", &b[1..3]);
    let cow: std::borrow::Cow<str> = std::borrow::Cow::Borrowed("abcd");
    println!("cow {:?}", &cow[1..3]);
    let arc: std::sync::Arc<[i32]> = std::sync::Arc::from([1, 2]);
    println!("arc {}", arc[0]);
}
"#,
        0,
        "rc 8 [7, 8]\n\
         boxstr \"é\"\n\
         cow \"bc\"\n\
         arc 1\n",
        "",
    );
}

#[test]
fn str_inclusive_indexing() {
    assert_both(
        "str-incl",
        r#"fn main() {
    let s = "héllo";
    println!("{:?} {:?}", &s[..=2], &s[0..=0]);
}
"#,
        0,
        "\"hé\" \"h\"\n",
        "",
    );
}

#[test]
fn vec_index_out_of_bounds() {
    assert_panic_both(
        "vec-oob",
        r#"fn main() {
    let v = vec![10, 20, 30];
    println!("{}", v[5]);
}
"#,
        "3:21",
        "index out of bounds: the len is 3 but the index is 5",
    );
}

#[test]
fn array_index_out_of_bounds() {
    assert_panic_both(
        "array-oob",
        r#"fn main() {
    let a = [1, 2, 3];
    let i = std::env::args().count() + 6;
    println!("{}", a[i]);
}
"#,
        "4:20",
        "index out of bounds: the len is 3 but the index is 7",
    );
}

#[test]
fn index_mut_out_of_bounds() {
    assert_panic_both(
        "mut-oob",
        r#"fn main() {
    let mut v = vec![1, 2, 3];
    v[9] = 1;
    println!("{:?}", v);
}
"#,
        "3:6",
        "index out of bounds: the len is 3 but the index is 9",
    );
}

#[test]
fn map_missing_key() {
    assert_panic_both(
        "map-missing",
        r#"use std::collections::HashMap;
fn main() {
    let mut m = HashMap::new();
    m.insert("one", 1);
    println!("{}", m["missing"]);
}
"#,
        "5:21",
        "no entry found for key",
    );
}

#[test]
fn huge_index_out_of_bounds() {
    assert_panic_both(
        "huge-oob",
        r#"fn main() {
    let v = vec![1, 2, 3];
    let i = usize::MAX - 1;
    println!("{}", v[i]);
}
"#,
        "4:21",
        "index out of bounds: the len is 3 but the index is 18446744073709551614",
    );
}

#[test]
fn deque_index_out_of_bounds() {
    assert_panic_both(
        "deque-oob",
        r#"use std::collections::VecDeque;
fn main() {
    let dq = VecDeque::from([4, 5, 6, 7]);
    println!("{}", dq[9]);
}
"#,
        "4:22",
        "out of bounds access",
    );
}

/// The range and string reports the model's helpers
/// already word exactly as core does: both
/// configurations produce the native report.
#[test]
fn range_and_str_reports_both_exact() {
    assert_panic_both(
        "range-end",
        r#"fn main() {
    let v = vec![1, 2, 3, 4, 5];
    println!("{:?}", &v[3..9]);
}
"#,
        "3:24",
        "range end index 9 out of range for slice of length 5",
    );
    assert_panic_both(
        "range-inverted",
        r#"fn main() {
    let v = vec![1, 2, 3, 4, 5];
    println!("{:?}", &v[3..2]);
}
"#,
        "3:24",
        "slice index starts at 3 but ends at 2",
    );
    assert_panic_both(
        "str-oob-end",
        r#"fn main() {
    let s = "héllo";
    println!("{:?}", &s[0..99]);
}
"#,
        "3:24",
        "end byte index 99 is out of bounds for string of length 6",
    );
    assert_panic_both(
        "str-oob-start",
        r#"fn main() {
    let s = "héllo";
    println!("{:?}", &s[99..100]);
}
"#,
        "3:24",
        "start byte index 99 is out of bounds for string of length 6",
    );
    assert_panic_both(
        "str-inverted",
        r#"fn main() {
    let s = "héllo";
    println!("{:?}", &s[4..2]);
}
"#,
        "3:24",
        "byte range starts at 4 but ends at 2",
    );
}

/// The range-start reports: the model's helpers judge
/// the end bound first and report an end failure; the
/// collected `slice_index_fail` body judges the start
/// first. The MIR half is the native report; the
/// default half pins the model's.
#[test]
fn range_start_reports() {
    assert_panic_split(
        "range-start",
        r#"fn main() {
    let v = vec![1, 2, 3, 4, 5];
    println!("{:?}", &v[7..8]);
}
"#,
        "3:24",
        "range end index 8 out of range for slice of length 5",
        "range start index 7 out of range for slice of length 5",
    );
    assert_panic_split(
        "range-start-eq",
        r#"fn main() {
    let v = vec![1, 2, 3, 4, 5];
    println!("{:?}", &v[6..6]);
}
"#,
        "3:24",
        "range end index 6 out of range for slice of length 5",
        "range start index 6 out of range for slice of length 5",
    );
    assert_panic_split(
        "range-from",
        r#"fn main() {
    let v = vec![1, 2, 3, 4, 5];
    println!("{:?}", &v[9..]);
}
"#,
        "3:24",
        "slice index starts at 9 but ends at 5",
        "range start index 9 out of range for slice of length 5",
    );
    assert_panic_split(
        "mut-range-start",
        r#"fn main() {
    let mut v = vec![1, 2, 3, 4, 5];
    v[6..8][0] = 9;
    println!("{:?}", v);
}
"#,
        "3:6",
        "range end index 8 out of range for slice of length 5",
        "range start index 6 out of range for slice of length 5",
    );
}

/// The `RangeToInclusive` reports: the model adds one
/// to the end before reporting it (and answers
/// `range end index overflow` at `usize::MAX`); the
/// collected body reports the end as written.
#[test]
fn range_to_inclusive_reports() {
    assert_panic_split(
        "incl-oob",
        r#"fn main() {
    let v = vec![1, 2, 3, 4, 5];
    println!("{:?}", &v[..=9]);
}
"#,
        "3:24",
        "range end index 10 out of range for slice of length 5",
        "range end index 9 out of range for slice of length 5",
    );
    assert_panic_split(
        "incl-max",
        r#"fn main() {
    let v = vec![1, 2, 3, 4, 5];
    println!("{:?}", &v[..=usize::MAX]);
}
"#,
        "3:24",
        "range end index overflow",
        "range end index 18446744073709551615 out of range for slice of length 5",
    );
}

/// The char-boundary reports: the model's helpers
/// close the parenthesis after the byte range; the
/// collected `slice_error_fail` body closes it after
/// `string`.
#[test]
fn char_boundary_reports() {
    assert_panic_split(
        "boundary-range",
        r#"fn main() {
    let s = "héllo";
    println!("{:?}", &s[2..4]);
}
"#,
        "3:24",
        "start byte index 2 is not a char boundary; it is inside 'é' (bytes 1..3) of string",
        "start byte index 2 is not a char boundary; it is inside 'é' (bytes 1..3 of string)",
    );
    assert_panic_split(
        "boundary-end",
        r#"fn main() {
    let s = "héllo";
    println!("{:?}", &s[0..2]);
}
"#,
        "3:24",
        "end byte index 2 is not a char boundary; it is inside 'é' (bytes 1..3) of string",
        "end byte index 2 is not a char boundary; it is inside 'é' (bytes 1..3 of string)",
    );
    assert_panic_split(
        "boundary-string-from",
        r#"fn main() {
    let s = String::from("héllo");
    println!("{:?}", &s[2..]);
}
"#,
        "3:24",
        "start byte index 2 is not a char boundary; it is inside 'é' (bytes 1..3) of string",
        "start byte index 2 is not a char boundary; it is inside 'é' (bytes 1..3 of string)",
    );
    assert_panic_split(
        "boundary-rangeto",
        r#"fn main() {
    let s = "héllo";
    println!("{:?}", &s[..2]);
}
"#,
        "3:24",
        "end byte index 2 is not a char boundary; it is inside 'é' (bytes 1..3) of string",
        "end byte index 2 is not a char boundary; it is inside 'é' (bytes 1..3 of string)",
    );
    assert_panic_split(
        "boundary-empty",
        r#"fn main() {
    let s = "héllo";
    println!("{:?}", &s[2..2]);
}
"#,
        "3:24",
        "start byte index 2 is not a char boundary; it is inside 'é' (bytes 1..3) of string",
        "start byte index 2 is not a char boundary; it is inside 'é' (bytes 1..3 of string)",
    );
    assert_panic_split(
        "boundary-inclusive",
        r#"fn main() {
    let s = "héllo";
    println!("{:?}", &s[..=1]);
}
"#,
        "3:24",
        "end byte index 2 is not a char boundary; it is inside 'é' (bytes 1..3) of string",
        "end byte index 2 is not a char boundary; it is inside 'é' (bytes 1..3 of string)",
    );
}

/// The `(Bound, Bound)` pair shapes: the model rejects
/// a tuple index, so the default configuration stops;
/// the collected pair impl runs under the MIR sysroot,
/// through the retired `RangeError::report` leaf on
/// the failure shapes.
#[test]
fn bound_pair_indexing() {
    assert_default_stops_mir(
        "bound-pair-ok",
        r#"use std::ops::Bound::{Excluded, Included, Unbounded};
fn main() {
    let v = vec![1, 2, 3, 4, 5];
    println!("{:?} {:?}", &v[(Included(1), Excluded(3))], &v[(Unbounded, Included(0))]);
}
"#,
        0,
        "[2, 3] [1]\n",
        "",
    );
    assert_default_stops_mir(
        "bound-pair-end",
        r#"use std::ops::Bound::{Excluded, Included};
fn main() {
    let v = vec![1, 2, 3, 4, 5];
    println!("{:?}", &v[(Included(0), Included(9))]);
}
"#,
        101,
        "",
        "\nthread 'main' (1) panicked at {path}:4:24:\n\
         range end index 9 out of range for slice of length 5\
         \nnote: run with `RUST_BACKTRACE=1` environment variable \
         to display a backtrace\n",
    );
    assert_default_stops_mir(
        "bound-pair-start",
        r#"use std::ops::Bound::{Excluded, Included};
fn main() {
    let v = vec![1, 2, 3, 4, 5];
    println!("{:?}", &v[(Excluded(3), Included(2))]);
}
"#,
        101,
        "",
        "\nthread 'main' (1) panicked at {path}:4:24:\n\
         range end index 3 out of range for slice of length 5\
         \nnote: run with `RUST_BACKTRACE=1` environment variable \
         to display a backtrace\n",
    );
}
