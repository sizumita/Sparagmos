//! Borrowed `BTreeMap` / `BTreeSet` range iteration under
//! the MIR sysroot: `BTreeMap::range` / `range_mut` and
//! `BTreeSet::range` return the family's other node-range
//! iterators -- the map's `Range` and `RangeMut` (a pair of
//! leaf-edge cursors over the tree's node storage) and the
//! set's `Range`, which wraps the map's. Their constructors
//! were never claimed: the (generic) constructor bodies
//! already run in every configuration and build the real
//! leaf-range state -- the bound search included, so the
//! reversed-bounds panic fires natively with no iteration
//! involved. What no configuration served was the step:
//! the modelled state machine rejects the types outright,
//! and the demand walk collected no step instance for them.
//! The range iterators therefore join the borrowed B-tree
//! family the `iter` / `keys` / `values` retirement uses
//! (see `driver_btree_iter_real.rs`): under the sysroot the
//! driver's reach rules demand their step and consumer
//! instances like the family's, and the conversion prefers
//! the collected bodies for the step, the back step, the
//! size hint and the consumers, adapters wrapping a range
//! included, recursively. The navigation the real bodies
//! run is the same node-cursor machinery the family's
//! `LazyLeafRange` steps use. The blanket
//! `IntoIterator::into_iter` identity names the range types
//! alongside the family's, as it already named `Iter` /
//! `Keys` / `Values`. In the default configuration the
//! arrangement is not consulted and the step keeps its
//! recorded stop (pinned below).
//!
//! Named remainders:
//!
//! - Owned `String` keys under the MIR sysroot are broken
//!   before any iteration, identically on the base this
//!   lane branched from: inserting six distinct `String`
//!   keys leaves a map of length 1 whose `get` finds
//!   nothing, so the search / insert key comparison
//!   misreads `String` keys in node storage in that
//!   configuration (the default configuration is correct).
//!   A range over such a map inherits the tree as built;
//!   `&str` keys and guest `Ord` types range correctly
//!   (see the guests below), as do `String` values.
//! - A `BTreeMap` built by `collect` (the bulk bottom-up
//!   build) is covered by `driver_btree_collect_build.rs`;
//!   a range over a collect-built map is exercised there
//!   (in the MIR configuration; the default
//!   configuration's range step keeps the stop the intro
//!   records).
//! - Composing a range (or an `Iter`) through the
//!   `&mut I` blanket `Iterator` impl -- `(&mut r).take(2)`
//!   -- stops with a field-projection type mismatch in the
//!   MIR configuration, identically for the family's
//!   already-landed `Iter` on the base: the blanket-adapter
//!   family's remainder, not the range step's.
//! - Dropping a `BTreeMap` whose value type carries a
//!   hand-written `Drop` impl stops on an unsupported
//!   `Drop` terminator in both configurations (the
//!   drop-glue family, as recorded for the `Iter` lane).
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
        "sparagmos-driver-btree-range-{}-{tag}",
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

/// Run `src` in the configuration named by `mir` and
/// require the guest to die with the reversed-bounds
/// panic: exit code 101, no stdout, and the native panic
/// report for the bound search (the location is inside
/// std's own source, so the toolchain path prefix is the
/// one part not pinned: a host with the rust-src
/// component reports the remapped `.../lib/rustlib/src/
/// rust/` layout and a host without it the
/// `/rustc/<commit>/` layout, so the assertion pins the
/// path from `library/` down).
fn assert_range_panic(tag: &str, src: &str, mir: bool) {
    let extra: Vec<String> = if mir {
        let Some(sysroot) = mir_sysroot() else {
            return;
        };
        vec![
            "--mir-sysroot".to_string(),
            sysroot.to_str().unwrap().to_string(),
        ]
    } else {
        Vec::new()
    };
    let extra_refs: Vec<&str> = extra.iter().map(|s| s.as_str()).collect();
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &extra_refs, &[]);
    assert_eq!(
        out.status.code(),
        Some(101),
        "guest {tag} exited wrong: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "",
        "guest {tag} printed the wrong stdout"
    );
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        stderr.starts_with("\nthread 'main' (1) panicked at "),
        "guest {tag} printed the wrong stderr: {stderr}"
    );
    assert!(
        stderr.ends_with(
            "library/alloc/src/collections/btree/search.rs:121:21:\n\
             range start is greater than range end in BTreeMap\n\
             note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n"
        ),
        "guest {tag} printed the wrong stderr: {stderr}"
    );
}

/// The bound-pair matrix and the range-argument forms:
/// every combination of bound kinds selects the same
/// entries natively.
const BOUNDS_GUEST: &str = r#"use std::collections::BTreeMap;
use std::ops::Bound::{Excluded, Included, Unbounded};
fn build() -> BTreeMap<i32, i32> {
    let mut m = BTreeMap::new();
    for i in 0..10 {
        m.insert(i, i * 10);
    }
    m
}
fn main() {
    let m = build();
    println!("ii {:?}", m.range((Included(2), Included(5))).map(|(k, _)| *k).collect::<Vec<_>>());
    println!("ie {:?}", m.range((Included(2), Excluded(5))).map(|(k, _)| *k).collect::<Vec<_>>());
    println!("ei {:?}", m.range((Excluded(2), Included(5))).map(|(k, _)| *k).collect::<Vec<_>>());
    println!("ee {:?}", m.range((Excluded(2), Excluded(5))).map(|(k, _)| *k).collect::<Vec<_>>());
    println!("ui {:?}", m.range((Unbounded, Included(1))).map(|(k, _)| *k).collect::<Vec<_>>());
    println!("eu {:?}", m.range((Excluded(7), Unbounded)).map(|(k, _)| *k).collect::<Vec<_>>());
    let uu: (std::ops::Bound<i32>, std::ops::Bound<i32>) = (Unbounded, Unbounded);
    println!("uu {:?}", m.range(uu).count());
    println!("rr {:?}", m.range(3..=6).map(|(k, _)| *k).collect::<Vec<_>>());
    println!("rf {:?}", m.range(6..).map(|(k, _)| *k).collect::<Vec<_>>());
    println!("rt {:?}", m.range(..4).map(|(k, _)| *k).collect::<Vec<_>>());
}
"#;

#[test]
fn range_bounds_matrix() {
    assert_mir_run(
        "bounds",
        BOUNDS_GUEST,
        0,
        "ii [2, 3, 4, 5]\nie [2, 3, 4]\nei [3, 4, 5]\nee [3, 4]\nui [0, 1]\neu [8, 9]\nuu 10\nrr [3, 4, 5, 6]\nrf [6, 7, 8, 9]\nrt [0, 1, 2, 3]\n",
        "",
    );
}

/// Empty ranges, bounds naming absent keys, and ranges
/// over an empty map yield nothing and step to `None`.
const EMPTY_GUEST: &str = r#"use std::collections::BTreeMap;
use std::ops::Bound::{Excluded, Included};
fn build() -> BTreeMap<i32, i32> {
    let mut m = BTreeMap::new();
    for i in 0..10 {
        m.insert(i, i * 10);
    }
    m
}
fn main() {
    let m = build();
    println!("abs {:?}", m.range(15..25).count());
    println!("abs2 {:?}", m.range((Included(-5), Excluded(0))).count());
    println!("empty1 {:?}", m.range(4..4).count());
    println!("empty2 {:?}", m.range((Included(4), Excluded(4))).next());
    let e: BTreeMap<i32, i32> = BTreeMap::new();
    println!("emptymap {:?} {:?}", e.range(..).count(), e.range(1..9).next());
}
"#;

#[test]
fn range_empty_and_absent() {
    assert_mir_run(
        "empty",
        EMPTY_GUEST,
        0,
        "abs 0\nabs2 0\nempty1 0\nempty2 None\nemptymap 0 None\n",
        "",
    );
}

/// `next` and `next_back` meet in the middle over the
/// leaf-range cursors, and an exhausted range stays
/// exhausted from both ends.
const MEET_GUEST: &str = r#"use std::collections::BTreeMap;
fn build() -> BTreeMap<i32, i32> {
    let mut m = BTreeMap::new();
    for i in 0..10 {
        m.insert(i, i * 10);
    }
    m
}
fn main() {
    let m = build();
    let mut r = m.range(1..9);
    println!("meet {:?} {:?} {:?} {:?}", r.next(), r.next_back(), r.next(), r.next_back());
    println!("meet-rest {:?}", r.map(|(k, _)| *k).collect::<Vec<_>>());
    let mut r2 = m.range(3..4);
    println!("fused {:?} {:?} {:?} {:?}", r2.next(), r2.next(), r2.next_back(), r2.next());
}
"#;

#[test]
fn range_meet_in_middle() {
    assert_mir_run(
        "meet",
        MEET_GUEST,
        0,
        "meet Some((1, 10)) Some((8, 80)) Some((2, 20)) Some((7, 70))\nmeet-rest [3, 4, 5, 6]\nfused Some((3, 30)) None None None\n",
        "",
    );
}

/// The trait consumers over a range: `count`, the
/// `sum` fold through `map`, `nth`, and the type's own
/// `last` / `min` / `max` overrides, which step the back
/// cursor. `size_hint` is the trait default for this
/// type natively -- the range stores no length -- and
/// the answer matches.
const CONSUMERS_GUEST: &str = r#"use std::collections::BTreeMap;
fn build() -> BTreeMap<i32, i32> {
    let mut m = BTreeMap::new();
    for i in 0..10 {
        m.insert(i, i * 10);
    }
    m
}
fn main() {
    let m = build();
    println!("count {}", m.range(2..8).count());
    println!("hint {:?}", m.range(2..8).size_hint());
    println!("sum {}", m.range(2..8).map(|(_, v)| *v).sum::<i32>());
    println!("nth {:?} {:?}", m.range(0..9).nth(3), m.range(0..9).nth(20));
    println!("last {:?}", m.range(2..8).last());
    println!("minmax {:?} {:?}", m.range(2..8).min(), m.range(2..8).max());
    let mut acc = 0;
    m.range(4..6).for_each(|(k, _)| acc += k);
    println!("foreach {}", acc);
}
"#;

#[test]
fn range_consumers() {
    assert_mir_run(
        "consumers",
        CONSUMERS_GUEST,
        0,
        "count 6\nhint (0, None)\nsum 270\nnth Some((3, 30)) None\nlast Some((7, 70))\nminmax Some((2, 20)) Some((7, 70))\nforeach 9\n",
        "",
    );
}

/// Adapters over a range step the range through their
/// own collected bodies: `take`, `rev` (which swaps the
/// cursors' roles), and `enumerate`.
const ADAPTERS_GUEST: &str = r#"use std::collections::BTreeMap;
fn build() -> BTreeMap<i32, i32> {
    let mut m = BTreeMap::new();
    for i in 0..10 {
        m.insert(i, i * 10);
    }
    m
}
fn main() {
    let m = build();
    println!("take {:?}", m.range(..).take(3).map(|(k, _)| *k).collect::<Vec<_>>());
    println!("rev {:?}", m.range(2..6).rev().map(|(k, _)| *k).collect::<Vec<_>>());
    println!("enum {:?}", m.range(5..8).enumerate().map(|(i, (k, _))| (i, *k)).collect::<Vec<_>>());
    for (k, _) in m.range(8..) {
        print!("{} ", k);
    }
    println!();
}
"#;

#[test]
fn range_adapters() {
    assert_mir_run(
        "adapters",
        ADAPTERS_GUEST,
        0,
        "take [0, 1, 2]\nrev [5, 4, 3, 2]\nenum [(0, 5), (1, 6), (2, 7)]\n8 9 \n",
        "",
    );
}

/// A cloned range steps independently of the original
/// (the cursors are copied), and the `Debug` impl --
/// which clones the range and drains the clone -- lists
/// the entries.
const CLONE_GUEST: &str = r#"use std::collections::BTreeMap;
fn build() -> BTreeMap<i32, i32> {
    let mut m = BTreeMap::new();
    for i in 0..10 {
        m.insert(i, i * 10);
    }
    m
}
fn main() {
    let m = build();
    let r3 = m.range(2..5);
    let r4 = r3.clone();
    println!("clone {:?} {:?}", r3.count(), r4.count());
    println!("debug {:?}", m.range(1..3));
    let base = m.range(0..6);
    let mut c1 = base.clone();
    let mut c2 = base;
    println!(
        "alt {:?} {:?} {:?} {:?}",
        c1.next().map(|(k, _)| *k),
        c2.next().map(|(k, _)| *k),
        c1.next().map(|(k, _)| *k),
        c2.next_back().map(|(k, _)| *k)
    );
}
"#;

#[test]
fn range_clone_and_debug() {
    assert_mir_run(
        "clone",
        CLONE_GUEST,
        0,
        "clone 3 3\ndebug [(1, 10), (2, 20)]\nalt Some(0) Some(0) Some(1) Some(5)\n",
        "",
    );
}

/// The set's range: it wraps the map's, so its step is
/// the map range's step with the key projected out.
const SET_GUEST: &str = r#"use std::collections::BTreeSet;
use std::ops::Bound::{Excluded, Included};
fn main() {
    let mut s = BTreeSet::new();
    for i in [5, 3, 9, 1, 7, 11, 13] {
        s.insert(i);
    }
    println!("set {:?}", s.range(3..11).collect::<Vec<_>>());
    println!("setb {:?}", s.range((Excluded(5), Included(11))).collect::<Vec<_>>());
    let mut sr = s.range(..);
    println!("setmeet {:?} {:?} {:?}", sr.next(), sr.next_back(), sr.next());
    println!("setcount {}", s.range(0..100).count());
    let se: BTreeSet<i32> = BTreeSet::new();
    println!("setempty {:?}", se.range(1..5).next());
}
"#;

#[test]
fn set_range() {
    assert_mir_run(
        "set",
        SET_GUEST,
        0,
        "set [3, 5, 7, 9]\nsetb [7, 9, 11]\nsetmeet Some(1) Some(13) Some(3)\nsetcount 7\nsetempty None\n",
        "",
    );
}

/// `range_mut`: the mutable cursors hand out `&mut`
/// references into the node storage, so writes through
/// them are the map's values afterwards.
const RANGE_MUT_GUEST: &str = r#"use std::collections::BTreeMap;
fn main() {
    let mut m = BTreeMap::new();
    for i in 0..8 {
        m.insert(i, i);
    }
    for (_, v) in m.range_mut(2..6) {
        *v += 100;
    }
    println!("mut {:?}", m.iter().map(|(k, v)| (*k, *v)).collect::<Vec<_>>());
    let mut rm = m.range_mut(5..);
    println!("rmnext {:?}", rm.next().map(|(k, v)| (*k, *v)));
    if let Some((_, v)) = rm.next() {
        *v = -1;
    }
    println!("mut2 {:?}", m.iter().map(|(k, v)| (*k, *v)).collect::<Vec<_>>());
    println!("rmcount {}", m.range_mut(..3).count());
    let mut sm: BTreeMap<i32, String> = BTreeMap::new();
    for i in 0..5 {
        sm.insert(i, format!("x{}", i));
    }
    for (_, v) in sm.range_mut(1..4) {
        v.push('!');
    }
    println!("smut {:?}", sm.values().cloned().collect::<Vec<_>>());
    println!("sget {:?}", sm.range(2..3).map(|(_, v)| v.clone()).collect::<Vec<_>>());
}
"#;

#[test]
fn range_mut_mutation() {
    assert_mir_run(
        "rangemut",
        RANGE_MUT_GUEST,
        0,
        "mut [(0, 0), (1, 1), (2, 102), (3, 103), (4, 104), (5, 105), (6, 6), (7, 7)]\nrmnext Some((5, 105))\nmut2 [(0, 0), (1, 1), (2, 102), (3, 103), (4, 104), (5, 105), (6, -1), (7, 7)]\nrmcount 3\nsmut [\"x0\", \"x1!\", \"x2!\", \"x3!\", \"x4\"]\nsget [\"x2!\"]\n",
        "",
    );
}

/// A range taken after insert / remove churn, and a
/// range spanning several nodes of a multi-level tree,
/// stepped from both ends until the cursors meet.
const CHURN_GUEST: &str = r#"use std::collections::BTreeMap;
fn main() {
    let mut c = BTreeMap::new();
    for i in 0..20 {
        c.insert(i, i * 2);
    }
    for i in [2, 5, 8, 11] {
        c.remove(&i);
    }
    c.insert(5, 555);
    println!("churn {:?}", c.range(0..14).map(|(k, v)| (*k, *v)).collect::<Vec<_>>());
    let mut big = BTreeMap::new();
    for i in 0..100 {
        big.insert(i, i * i);
    }
    println!("big {:?}", big.range(37..43).map(|(k, _)| *k).collect::<Vec<_>>());
    let mut br = big.range(10..90);
    let mut ends = Vec::new();
    loop {
        match (br.next(), br.next_back()) {
            (Some((k, _)), Some((k2, _))) => {
                ends.push(*k);
                ends.push(*k2);
            }
            _ => break,
        }
    }
    println!("bigends {} {:?}", ends.len(), &ends[..6]);
    println!("bigcount {}", big.range(10..90).count());
}
"#;

#[test]
fn range_churn_and_big_tree() {
    assert_mir_run(
        "churn",
        CHURN_GUEST,
        0,
        "churn [(0, 0), (1, 2), (3, 6), (4, 8), (5, 555), (6, 12), (7, 14), (9, 18), (10, 20), (12, 24), (13, 26)]\nbig [37, 38, 39, 40, 41, 42]\nbigends 80 [10, 89, 11, 88, 12, 87]\nbigcount 80\n",
        "",
    );
}

/// `&str` keys with `&str` and borrowed-bound searches:
/// the bound comparisons run through the key type's own
/// ordering.
const STR_KEYS_GUEST: &str = r#"use std::collections::BTreeMap;
use std::ops::Bound::{Excluded, Included};
fn main() {
    let mut sm = BTreeMap::new();
    sm.insert("apple", 1);
    sm.insert("banana", 2);
    sm.insert("cherry", 3);
    sm.insert("date", 4);
    println!("str {:?}", sm.range("banana".."date").map(|(k, v)| (*k, *v)).collect::<Vec<_>>());
    println!("strb {:?}", sm.range::<str, _>((Included("b"), Excluded("d"))).map(|(k, _)| *k).collect::<Vec<_>>());
}
"#;

#[test]
fn range_str_keys() {
    assert_mir_run(
        "strkeys",
        STR_KEYS_GUEST,
        0,
        "str [(\"banana\", 2), (\"cherry\", 3)]\nstrb [\"banana\", \"cherry\"]\n",
        "",
    );
}

/// A guest-defined `Ord` key type: the bound search and
/// the construction run the guest's own derived
/// comparisons.
const CUSTOM_KEY_GUEST: &str = r#"use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    a: i32,
    b: i32,
}

fn main() {
    let mut cm = BTreeMap::new();
    for i in 0..8 {
        cm.insert(Key { a: i % 3, b: i }, i * 7);
    }
    println!(
        "custom {:?}",
        cm.range(Key { a: 1, b: 0 }..Key { a: 2, b: 5 }).map(|(k, v)| (k.a, k.b, *v)).collect::<Vec<_>>()
    );
}
"#;

#[test]
fn range_custom_ord_key() {
    assert_mir_run(
        "customkey",
        CUSTOM_KEY_GUEST,
        0,
        "custom [(1, 1, 7), (1, 4, 28), (1, 7, 49), (2, 2, 14)]\n",
        "",
    );
}

/// A range handed to a generic consumer by value: the
/// consumer's own body steps it through the collected
/// step, with no adapter in between.
const GENERIC_GUEST: &str = r#"use std::collections::BTreeMap;

fn drain<'a, I: Iterator<Item = (&'a i32, &'a i32)>>(it: I) -> Vec<(i32, i32)> {
    it.map(|(k, v)| (*k, *v)).collect()
}

fn main() {
    let mut mm: BTreeMap<i32, i32> = BTreeMap::new();
    for i in 0..10 {
        mm.insert(i, i + 1);
    }
    println!("gen {:?}", drain(mm.range(2..5)));
    let mut r = mm.range(3..8);
    println!("direct {:?} rest {}", r.next().map(|(k, v)| (*k, *v)), r.count());
}
"#;

#[test]
fn range_generic_consumer() {
    assert_mir_run(
        "generic",
        GENERIC_GUEST,
        0,
        "gen [(2, 3), (3, 4), (4, 5)]\ndirect Some((3, 4)) rest 4\n",
        "",
    );
}

/// Zero-sized values and a one-entry map at exact
/// boundaries.
const ZST_GUEST: &str = r#"use std::collections::{BTreeMap, BTreeSet};
fn main() {
    let mut m: BTreeMap<i32, ()> = BTreeMap::new();
    for i in 0..6 {
        m.insert(i, ());
    }
    println!("zst count {} first {:?}", m.range(2..5).count(), m.range(2..5).next());
    let mut s: BTreeSet<()> = BTreeSet::new();
    s.insert(());
    println!("zset {:?}", s.range(..).count());
    let mut one = BTreeMap::new();
    one.insert(42, 1);
    println!(
        "one {:?} {:?} {:?}",
        one.range(42..43).map(|(k, _)| *k).collect::<Vec<_>>(),
        one.range(0..42).count(),
        one.range(43..).count()
    );
}
"#;

#[test]
fn range_zst_and_single() {
    assert_mir_run(
        "zst",
        ZST_GUEST,
        0,
        "zst count 3 first Some((2, ()))\nzset 1\none [42] 0 0\n",
        "",
    );
}

/// Reversed bounds panic at construction, in the bound
/// search itself -- before any step -- in both
/// configurations, exactly as natively. (Equal bounds
/// with an excluded side are empty rather than a panic;
/// see `range_empty_and_absent`.)
const REVERSED_GUEST: &str = r#"use std::collections::BTreeMap;
fn main() {
    let mut m = BTreeMap::new();
    for i in 0..10 {
        m.insert(i, i * 10);
    }
    let v: Vec<i32> = m.range(5..2).map(|(k, _)| *k).collect();
    println!("{:?}", v);
}
"#;

#[test]
fn range_reversed_bounds_panics() {
    assert_range_panic("rev-default", REVERSED_GUEST, false);
    assert_range_panic("rev-mir", REVERSED_GUEST, true);
}

const REVERSED_MUT_GUEST: &str = r#"use std::collections::BTreeMap;
use std::ops::Bound::{Excluded, Included};
fn main() {
    let mut m = BTreeMap::new();
    for i in 0..10 {
        m.insert(i, i * 10);
    }
    println!("c {:?}", m.range_mut((Excluded(5), Included(2))).count());
}
"#;

#[test]
fn range_mut_reversed_bounds_panics() {
    assert_range_panic("revmut-default", REVERSED_MUT_GUEST, false);
    assert_range_panic("revmut-mir", REVERSED_MUT_GUEST, true);
}

/// The default configuration's recorded stop, pinned:
/// the constructor runs its real body (the panic guest
/// above proves it), but the step is served by no model
/// there and no collected body is preferred, so the run
/// stops on the step's runtime-support error.
const STEP_GUEST: &str = r#"use std::collections::BTreeMap;
fn main() {
    let mut m = BTreeMap::new();
    for i in 0..10 {
        m.insert(i, i * 10);
    }
    let mut r = m.range(2..5);
    println!("{:?}", r.next());
}
"#;

#[test]
fn range_step_unserved_in_default() {
    let dir = temp_dir("defaultpin");
    let guest = fixture(&dir, "guest.rs", STEP_GUEST);
    let out = run_driver(&guest, &[], &[]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "");
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        stderr.starts_with(
            "sparagmos-driver run: unsupported: unsupported terminator: runtime support: \
             Iterator::next for std::collections::btree_map::Range<i32, i32> is not runtime-supported\n"
        ),
        "default-config range step changed its stop: {stderr}"
    );
}
