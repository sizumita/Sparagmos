//! `sort` / `sort_unstable` with the default comparator
//! (and comparators passed as function items) over stored
//! aggregate elements, above all a collected `Vec<String>`.
//!
//! The defect: in the MIR configuration, sorting a
//! `Vec<String>` whose elements were built by `format!`,
//! `to_string`, `collect`, `push` or `extend` -- every
//! route that leaves the elements in the real aggregate
//! form in a grown buffer -- left the vector in its
//! original order, silently. The same held for
//! `sort_by(std::string::String::cmp)` and
//! `sort_unstable_by(std::cmp::Ord::cmp)`. A closure
//! comparator over the same vector ordered correctly, as
//! did a direct `a.cmp(&b)` on the same strings, a
//! literal-built vector, and `binary_search` / `max` /
//! `min` over the same elements: every one of those
//! reaches the comparison as a direct call.
//!
//! The discriminator is how the comparator is reached. A
//! direct call carries the comparison's `Self` type as a
//! generic argument; a comparator reached as a function
//! VALUE (the function item the generic sort entry is
//! handed) is served by the runtime name fallback, which
//! executes the comparison model with NO generic
//! arguments -- the callable's type is not part of the
//! fallback's name. The ordering comparison answers an
//! untagged call through its stored-box judgement, on the
//! assumption that a stored aggregate whose first-field
//! descent reaches a pointer is a stored box and the
//! pointer may stand in for it. That descent reaches an
//! interior pointer for every aggregate stored in wrapper
//! form: a stored `String`'s descent ends at its text
//! buffer pointer, which denotes the string's first byte,
//! not the string. Two stored strings therefore ordered
//! `Equal` whenever their first bytes agreed (and by
//! first byte alone otherwise), the sort saw one
//! ascending run, and the vector came out untouched.
//! Strings sharing a first byte make the boundary exact:
//! `["ax", "ab", "b"]` sorted to itself.
//!
//! The fix is in the shared comparison
//! (`box_mixed_cmp`): the untagged judgement exists for
//! one presentation only -- a stored box on one side and
//! the bare pointee snapshot a sort's rotation extracted
//! on the other -- so a pair of stored aggregates now
//! declines there, and the ordinary value comparison
//! judges the pair by descending the aggregates to the
//! values they hold (which is also how a genuine pair of
//! stored boxes is judged). The tagged judgement is
//! unchanged: the call's own `Self` tag has already
//! proven both sides are boxes before it substitutes.
//! The same untagged misjudgement decided any stored
//! aggregate pair -- a `Vec<Vec<i32>>` ordered by its
//! first element alone -- and is fixed by the same
//! decline.
//!
//! Named remainders (all verified identical on the base
//! this lane branched from):
//!
//! - Ordering two `Box<String>` values read out of a
//!   `Vec` answers `Greater` for both an ascending and a
//!   descending pair in the MIR configuration (the
//!   default configuration orders them correctly): the
//!   stored-box pair presentation of the tagged
//!   box-pointee comparison, recorded by the B-tree keys
//!   lane, a different mechanism from the untagged
//!   judgement fixed here. Sorting a `Vec<Box<String>>`
//!   itself orders correctly in both configurations
//!   (see `box_elements` below).
//! - A 30-element `Vec<Box<String>>` sort stops on a
//!   displaced-pointer write projection when an earlier
//!   sort already ran in the same guest, identically on
//!   the base (the same guest passes in isolation, and
//!   in the default configuration a 30-element
//!   `Vec<String>` sort after earlier sorts stops on
//!   the matching read projection): the sort machinery's
//!   element movement pricing under allocation reuse,
//!   disjoint from the comparator. The guests below keep
//!   one scenario each, as this suite's guests do.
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
        "sparagmos-driver-sort-default-cmp-{}-{tag}",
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

/// The headline guest: a `Vec<String>` built by
/// collecting `to_string` elements, sorted with the
/// default comparator. On the base the MIR configuration
/// returned both vectors in their original order.
const COLLECT_SORT_GUEST: &str = r#"fn main() {
    let mut v: Vec<String> = ["pear", "kiwi", "apple", "kiwi", "banana"]
        .iter().map(|s| s.to_string()).collect();
    v.sort();
    println!("sort {:?}", v);
    let mut u: Vec<String> = ["pear", "kiwi", "apple", "kiwi", "banana"]
        .iter().map(|s| s.to_string()).collect();
    u.sort_unstable();
    println!("unstable {:?}", u);
}
"#;

#[test]
fn collect_built_sort() {
    assert_both(
        "collect",
        COLLECT_SORT_GUEST,
        "sort [\"apple\", \"banana\", \"kiwi\", \"kiwi\", \"pear\"]\nunstable [\"apple\", \"banana\", \"kiwi\", \"kiwi\", \"pear\"]\n",
    );
}

/// The `format!` construction: the elements are real
/// aggregates from the start.
const FORMAT_COLLECT_SORT_GUEST: &str = r#"fn main() {
    let mut v: Vec<String> = (0..5).map(|i| format!("k{}", [3, 1, 4, 0, 2][i])).collect();
    v.sort();
    println!("sort {:?}", v);
}
"#;

#[test]
fn format_built_collect_sort() {
    assert_both(
        "fmtcollect",
        FORMAT_COLLECT_SORT_GUEST,
        "sort [\"k0\", \"k1\", \"k2\", \"k3\", \"k4\"]\n",
    );
}

/// `sort_unstable` over `format!`-built elements.
const FORMAT_COLLECT_UNSTABLE_GUEST: &str = r#"fn main() {
    let mut v: Vec<String> = ["pear", "kiwi", "apple", "kiwi", "banana"]
        .iter().map(|s| format!("{}", s)).collect();
    v.sort_unstable();
    println!("unstable {:?}", v);
}
"#;

#[test]
fn format_built_collect_sort_unstable() {
    assert_both(
        "fmtunstable",
        FORMAT_COLLECT_UNSTABLE_GUEST,
        "unstable [\"apple\", \"banana\", \"kiwi\", \"kiwi\", \"pear\"]\n",
    );
}

/// The discriminating case for the root cause: the
/// elements share a first byte, so a comparison that
/// reads only the first byte orders them `Equal` and
/// the sort leaves the vector untouched.
const FIRST_BYTE_GUEST: &str = r#"fn main() {
    let mut v: Vec<String> = ["ax", "ab", "b"].iter().map(|s| format!("{}", s)).collect();
    v.sort();
    println!("sort {:?}", v);
}
"#;

#[test]
fn first_byte_discrimination() {
    assert_both(
        "firstbyte",
        FIRST_BYTE_GUEST,
        "sort [\"ab\", \"ax\", \"b\"]\n",
    );
}

/// Thirty elements: the driftsort scale, with merges
/// and rotations over aggregate elements.
const THIRTY_GUEST: &str = r#"fn main() {
    let mut v: Vec<String> = (0..30).map(|i| format!("k{:02}", (i * 7) % 30)).collect();
    v.sort();
    println!("sort {:?}", v);
}
"#;

#[test]
fn thirty_elements() {
    assert_both(
        "thirty",
        THIRTY_GUEST,
        "sort [\"k00\", \"k01\", \"k02\", \"k03\", \"k04\", \"k05\", \"k06\", \"k07\", \"k08\", \"k09\", \"k10\", \"k11\", \"k12\", \"k13\", \"k14\", \"k15\", \"k16\", \"k17\", \"k18\", \"k19\", \"k20\", \"k21\", \"k22\", \"k23\", \"k24\", \"k25\", \"k26\", \"k27\", \"k28\", \"k29\"]\n",
    );
}

/// Reverse-sorted input.
const REVERSE_GUEST: &str = r#"fn main() {
    let mut v: Vec<String> = (0..5).map(|i| format!("k{}", 5 - i)).collect();
    v.sort();
    println!("rev {:?}", v);
}
"#;

#[test]
fn reverse_sorted_input() {
    assert_both(
        "reverse",
        REVERSE_GUEST,
        "rev [\"k1\", \"k2\", \"k3\", \"k4\", \"k5\"]\n",
    );
}

/// Duplicate elements.
const DUPLICATE_GUEST: &str = r#"fn main() {
    let mut v: Vec<String> = ["b", "a", "b", "a", "c"].iter().map(|s| format!("{}", s)).collect();
    v.sort();
    println!("dup {:?}", v);
}
"#;

#[test]
fn duplicate_inputs() {
    assert_both(
        "dup",
        DUPLICATE_GUEST,
        "dup [\"a\", \"a\", \"b\", \"b\", \"c\"]\n",
    );
}

/// Already-sorted input stays put.
const ALREADY_SORTED_GUEST: &str = r#"fn main() {
    let mut v: Vec<String> = ["a", "b", "c", "d"].iter().map(|s| format!("{}", s)).collect();
    v.sort_unstable();
    println!("sorted {:?}", v);
}
"#;

#[test]
fn already_sorted_input() {
    assert_both(
        "alreadysorted",
        ALREADY_SORTED_GUEST,
        "sorted [\"a\", \"b\", \"c\", \"d\"]\n",
    );
}

/// Two instances of one trait item demanded in a single
/// program: the `usize` sort's machinery demands
/// `PartialOrd::lt` for `usize` through direct calls (the
/// `integer_min` / `integer_max` bodies), and the `String`
/// sort reaches `lt` for `String` only as the function item
/// inside the `FnMut::call_mut` shim's generic arguments --
/// never as a constant operand of its own. The demand scan
/// follows the shim's arguments, so both instances are
/// collected and each call binds its own; when the scan did
/// not follow them, the `String` instance was never
/// collected and the shim call resolved by plain name to
/// the `usize` body, whose first statement loads a `usize`
/// through the `&String` it was handed and the guest
/// stopped on the transmute mismatch that load flattens
/// through. The `usize` sort runs first so both demands
/// exist before the `String` sort executes.
const MIXED_INSTANCE_GUEST: &str = r#"fn main() {
    let mut u: Vec<usize> = vec![5usize, 3, 9, 1];
    u.sort_unstable();
    println!("u {:?}", u);
    let mut v: Vec<String> = ["a", "b", "c", "d"].iter().map(|s| format!("{}", s)).collect();
    v.sort_unstable();
    println!("sorted {:?}", v);
}
"#;

#[test]
fn mixed_instance_sort_unstable() {
    assert_both(
        "mixedinst",
        MIXED_INSTANCE_GUEST,
        "u [1, 3, 5, 9]\nsorted [\"a\", \"b\", \"c\", \"d\"]\n",
    );
}

/// Insert-built (push) against collect-built: both
/// routes leave the elements in the aggregate form and
/// both were no-ops on the base.
const INSERT_VS_COLLECT_GUEST: &str = r#"fn main() {
    let mut a: Vec<String> = Vec::new();
    for s in ["pear", "kiwi", "apple"] { a.push(format!("{}", s)); }
    a.sort();
    println!("insert {:?}", a);
    let mut b: Vec<String> = ["pear", "kiwi", "apple"].iter().map(|s| format!("{}", s)).collect();
    b.sort();
    println!("collect {:?}", b);
}
"#;

#[test]
fn insert_vs_collect() {
    assert_both(
        "inscoll",
        INSERT_VS_COLLECT_GUEST,
        "insert [\"apple\", \"kiwi\", \"pear\"]\ncollect [\"apple\", \"kiwi\", \"pear\"]\n",
    );
}

/// Extend-built elements in a grown buffer.
const EXTEND_GUEST: &str = r#"fn main() {
    let mut v: Vec<String> = Vec::new();
    v.extend((0..5).map(|i| format!("k{}", [3, 1, 4, 0, 2][i])));
    v.sort();
    println!("extend {:?}", v);
}
"#;

#[test]
fn extend_built_sort() {
    assert_both(
        "extend",
        EXTEND_GUEST,
        "extend [\"k0\", \"k1\", \"k2\", \"k3\", \"k4\"]\n",
    );
}

/// The comparator handed over as a function item:
/// `sort_by(String::cmp)` and `sort_unstable_by(Ord::cmp)`
/// take the same function-value route as the default
/// comparator and were the same no-op on the base.
const FN_ITEM_GUEST: &str = r#"fn main() {
    let mut v: Vec<String> = (0..5).map(|i| format!("k{}", [3, 1, 4, 0, 2][i])).collect();
    v.sort_by(std::string::String::cmp);
    println!("sortby {:?}", v);
    let mut u: Vec<String> = (0..5).map(|i| format!("k{}", [3, 1, 4, 0, 2][i])).collect();
    u.sort_unstable_by(std::cmp::Ord::cmp);
    println!("unstableby {:?}", u);
}
"#;

#[test]
fn sort_by_function_item() {
    assert_both(
        "fnitem",
        FN_ITEM_GUEST,
        "sortby [\"k0\", \"k1\", \"k2\", \"k3\", \"k4\"]\nunstableby [\"k0\", \"k1\", \"k2\", \"k3\", \"k4\"]\n",
    );
}

/// Control: a closure comparator over the same
/// construction. The closure's own `cmp` calls are
/// direct, and this ordered correctly even on the base.
const CLOSURE_GUEST: &str = r#"fn main() {
    let mut v: Vec<String> = (0..5).map(|i| format!("k{}", [3, 1, 4, 0, 2][i])).collect();
    v.sort_by(|a, b| a.cmp(b));
    println!("closure {:?}", v);
}
"#;

#[test]
fn sort_by_closure_control() {
    assert_both(
        "closure",
        CLOSURE_GUEST,
        "closure [\"k0\", \"k1\", \"k2\", \"k3\", \"k4\"]\n",
    );
}

/// Control: `sort_by_key`, whose key comparisons are
/// direct calls.
const BY_KEY_GUEST: &str = r#"fn main() {
    let mut v: Vec<String> = ["ccc", "a", "bb"].iter().map(|s| format!("{}", s)).collect();
    v.sort_by_key(|s| s.len());
    println!("bykey {:?}", v);
}
"#;

#[test]
fn sort_by_key_control() {
    assert_both("bykey", BY_KEY_GUEST, "bykey [\"a\", \"bb\", \"ccc\"]\n");
}

/// Control: scalar elements were never misjudged.
const I32_GUEST: &str = r#"fn main() {
    let mut v: Vec<i32> = vec![5, 2, 9, 1, 7];
    v.sort();
    println!("i32 {:?}", v);
}
"#;

#[test]
fn i32_control() {
    assert_both("i32", I32_GUEST, "i32 [1, 2, 5, 7, 9]\n");
}

/// `(String, i32)` pairs: the pair comparison's first
/// judgement is the stored string's.
const PAIRS_GUEST: &str = r#"fn main() {
    let mut v: Vec<(String, i32)> = [("pear", 2), ("apple", 5), ("kiwi", 1)]
        .iter().map(|(s, n)| (format!("{}", s), *n)).collect();
    v.sort();
    println!("pairs {:?}", v);
}
"#;

#[test]
fn string_pairs() {
    assert_both(
        "pairs",
        PAIRS_GUEST,
        "pairs [(\"apple\", 5), (\"kiwi\", 1), (\"pear\", 2)]\n",
    );
}

/// Nested stored aggregates: a `Vec<Vec<i32>>` ordered
/// by the whole element, not by its first element alone
/// (the base's untagged judgement compared the two
/// element buffers' first elements: `[2, 1]` against
/// `[2, 0]` ordered `Equal`-by-first-element here only
/// through the full sequence comparison).
const NESTED_GUEST: &str = r#"fn main() {
    let mut v: Vec<Vec<i32>> = vec![vec![2, 1], vec![1, 9], vec![2, 0], vec![1, 9]];
    v.sort();
    println!("nested {:?}", v);
}
"#;

#[test]
fn nested_vec_elements() {
    assert_both(
        "nested",
        NESTED_GUEST,
        "nested [[1, 9], [1, 9], [2, 0], [2, 1]]\n",
    );
}

/// Genuine stored boxes: the untagged judgement's
/// mixed-pair substitution is theirs, and a pair of
/// stored boxes is judged by the ordinary comparison's
/// descent. Sorting boxes orders by the pointees in
/// both configurations.
const BOX_GUEST: &str = r#"fn main() {
    let mut a: Vec<Box<String>> = (0..5).map(|i| Box::new(format!("k{}", [4, 2, 5, 1, 3][i]))).collect();
    a.sort();
    println!("boxstr {:?}", a);
    let mut b: Vec<Box<i32>> = [5, 2, 9, 1, 7].iter().map(|x| Box::new(*x)).collect();
    b.sort();
    println!("boxi32 {:?}", b);
}
"#;

#[test]
fn box_elements() {
    assert_both(
        "boxes",
        BOX_GUEST,
        "boxstr [\"k1\", \"k2\", \"k3\", \"k4\", \"k5\"]\nboxi32 [1, 2, 5, 7, 9]\n",
    );
}
