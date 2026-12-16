//! Borrowed `BTreeMap` / `BTreeSet` iteration under the
//! MIR sysroot: the three registry claims for the family
//! (`BTreeIter` for `BTreeMap::iter` / `BTreeSet::iter`,
//! `BTreeKeys`, `BTreeValues`) are retired in that
//! configuration, so the constructors run std's real
//! bodies and the iterator state is the real layout -- a
//! node range (front and back traversal handles plus the
//! remaining length) for the map and set iterators, and
//! the wrapped range for `Keys` / `Values`. The steps
//! (`next` / `next_back`), `size_hint`, the exact-length
//! answer and the iterator consumers and adapters over
//! these iterators are likewise served by their real
//! bodies under the sysroot, through the demand walk and
//! the conversion preference for the family's tags
//! (adapters wrapping a borrowed B-tree iterator included,
//! recursively). Map and set construction was never
//! claimed, so the node storage the real bodies navigate
//! is already in the real layout. In the default
//! configuration the three claims keep their models,
//! which snapshot the elements into a slice-iterator
//! state.
//!
//! No interpreter mechanism change was needed for the
//! steps themselves: the real navigation walks the node
//! storage the unclaimed construction built. What the
//! retirement needed was the claim, demand and preference
//! plumbing saying the family's instances are body-served,
//! so neither conversion nor demand substitutes the
//! modelled constructor, step or consumer for them.
//!
//! Named remainders:
//!
//! - A `TrustedLen` collect (or any `with_capacity`-seeded
//!   fill) whose element is a composite value can
//!   mis-store element 0 of the destination buffer in
//!   this configuration: the pair `(String, i32)` pushed
//!   into a `Vec::with_capacity` reads its second field
//!   back as the string's capacity. The defect is in the
//!   destination buffer's first denomination of a
//!   composite element, needs no B-tree involvement, and
//!   reproduces identically on the base this lane branched
//!   from; pair items produced by these iterators reach it
//!   through `take(n).collect()`. It is a separate family
//!   (Vec buffer element denomination) and is recorded on
//!   the phase-2 issue with its minimal repro.
//! - `BTreeMap::range` / `BTreeSet::range` return a
//!   different iterator type whose step no configuration
//!   serves; it has no claim and is outside this family.
//! - Dropping a `BTreeMap` whose value type carries a
//!   hand-written `Drop` impl is served in both
//!   configurations: the map's own `Drop` impl drops it
//!   through a real `btree_map::IntoIter` built with
//!   `ptr::read`, and that state's glue dispatches on the
//!   state's shape (`DropPlan::BTreeIntoIter`) -- the
//!   modelled owned state drops its unyielded elements
//!   directly, the real layout is dropped by the type's
//!   own `Drop` impl body. See the drop guests below.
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
        "sparagmos-driver-btree-iter-{}-{tag}",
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

/// The headline guest: a `for` loop over `&map` and a
/// by-reference sum. Under the MIR sysroot the loop's
/// `IntoIterator` for the reference, the constructor and
/// every step run std's real bodies over the node range.
const ITER_PAIRS_GUEST: &str = r#"use std::collections::BTreeMap;
fn build() -> BTreeMap<i32, i32> {
    let mut m = BTreeMap::new();
    for i in 0..6 {
        m.insert(i, i + 100);
    }
    m
}
fn main() {
    let m = build();
    let mut pairs = Vec::new();
    for (k, v) in &m {
        pairs.push((*k, *v));
    }
    println!("{:?}", pairs);
    println!("sum {} valsum {}", m.iter().map(|(k, _)| *k).sum::<i32>(), m.values().sum::<i32>());
}
"#;

#[test]
fn iter_pairs() {
    assert_both(
        "pairs",
        ITER_PAIRS_GUEST,
        "[(0, 100), (1, 101), (2, 102), (3, 103), (4, 104), (5, 105)]\nsum 15 valsum 615\n",
    );
}

/// Direct `next` / `next_back` / `size_hint` interleaving
/// on `Keys` and `Values`: the wrapped range's handles
/// meet in the middle and the remaining length tracks
/// both ends.
const KEYS_VALUES_NEXT_GUEST: &str = r#"use std::collections::BTreeMap;
fn build() -> BTreeMap<i32, i32> {
    let mut m = BTreeMap::new();
    for i in 0..6 {
        m.insert(i, i + 100);
    }
    m
}
fn main() {
    let m = build();
    let mut ks = m.keys();
    println!("hint {:?}", ks.size_hint());
    println!("{:?} {:?} {:?}", ks.next(), ks.next_back(), ks.next());
    println!("hint {:?} len {}", ks.size_hint(), ks.len());
    let mut vs = m.values();
    println!("{:?} {:?} {:?}", vs.next_back(), vs.next(), vs.next_back());
    println!("rest {:?}", vs.collect::<Vec<_>>());
}
"#;

#[test]
fn keys_values_next() {
    assert_both(
        "keysnext",
        KEYS_VALUES_NEXT_GUEST,
        "hint (6, Some(6))\nSome(0) Some(5) Some(1)\nhint (3, Some(3)) len 3\nSome(105) Some(100) Some(104)\nrest [101, 102, 103]\n",
    );
}

/// The set iterator: one wrapped range, stepped from
/// both ends, then collected and summed.
const SET_ITER_GUEST: &str = r#"use std::collections::BTreeSet;
fn main() {
    let mut s = BTreeSet::new();
    for i in [5, 3, 9, 1, 7] {
        s.insert(i);
    }
    let mut it = s.iter();
    println!("{:?} {:?} {:?}", it.next(), it.next_back(), it.next());
    println!("rest {:?}", it.collect::<Vec<_>>());
    println!("all {:?} sum {}", s.iter().collect::<Vec<_>>(), s.iter().sum::<i32>());
}
"#;

#[test]
fn set_iter() {
    assert_both(
        "setiter",
        SET_ITER_GUEST,
        "Some(1) Some(9) Some(3)\nrest [5, 7]\nall [1, 3, 5, 7, 9] sum 25\n",
    );
}

/// A multi-level tree (40 entries): forward and reverse
/// drains agree, and the exact length is the node's
/// stored length at every point.
const BIG_TREE_GUEST: &str = r#"use std::collections::BTreeMap;
fn main() {
    let mut m = BTreeMap::new();
    for i in 0..40 {
        m.insert(i * 3 % 40, i);
    }
    let fwd: i32 = m.iter().map(|(_, v)| *v).sum();
    let bwd: i32 = m.iter().rev().map(|(_, v)| *v).sum();
    let mut it = m.iter();
    let mut met = 0;
    loop {
        match (it.next(), it.next_back()) {
            (Some(_), Some(_)) => met += 2,
            (Some(_), None) => {
                met += 1;
                break;
            }
            _ => break,
        }
        if it.len() == 0 {
            break;
        }
    }
    println!("fwd {} bwd {} met {} len {}", fwd, bwd, met, m.iter().len());
    println!("keys {} vals {}", m.keys().sum::<i32>(), m.values().sum::<i32>());
}
"#;

#[test]
fn big_tree() {
    assert_both("bigtree", BIG_TREE_GUEST, "fwd 780 bwd 780 met 40 len 40\nkeys 780 vals 780\n");
}

/// String keys iterate in key order, and the values
/// follow their keys through both steps and a collect.
const STR_KEYS_GUEST: &str = r#"use std::collections::BTreeMap;
fn main() {
    let mut m = BTreeMap::new();
    m.insert("pear".to_string(), 3);
    m.insert("apple".to_string(), 1);
    m.insert("fig".to_string(), 2);
    for (k, v) in &m {
        print!("{}={} ", k, v);
    }
    println!();
    println!("keys {:?}", m.keys().collect::<Vec<_>>());
    println!("first {:?} last {:?}", m.iter().next(), m.iter().next_back());
}
"#;

#[test]
fn str_keys() {
    assert_both(
        "strkeys",
        STR_KEYS_GUEST,
        "apple=1 fig=2 pear=3 \nkeys [\"apple\", \"fig\", \"pear\"]\nfirst Some((\"apple\", 1)) last Some((\"pear\", 3))\n",
    );
}

/// The generic consumers over the real state: `sum`,
/// `count`, `fold`, `for_each`, `nth` and `last` run
/// their real bodies, which drive the step bodies
/// themselves.
const CONSUMERS_GUEST: &str = r#"use std::collections::BTreeMap;
fn build() -> BTreeMap<i32, i32> {
    let mut m = BTreeMap::new();
    for i in 0..6 {
        m.insert(i, i + 100);
    }
    m
}
fn main() {
    let m = build();
    println!("sum {}", m.iter().map(|(k, _)| *k).sum::<i32>());
    println!("count {}", m.keys().count());
    println!("fold {}", m.iter().fold(0, |a, (_, v)| a + *v));
    let mut seen = Vec::new();
    m.values().for_each(|v| seen.push(*v));
    println!("foreach {:?}", seen);
    println!("nth {:?} last {:?}", m.iter().nth(2), m.iter().last());
}
"#;

#[test]
fn consumers() {
    assert_both(
        "consumers",
        CONSUMERS_GUEST,
        "sum 15\ncount 6\nfold 615\nforeach [100, 101, 102, 103, 104, 105]\nnth Some((2, 102)) last Some((5, 105))\n",
    );
}

/// Adapters over the borrowed iterators: `map`,
/// `enumerate`, `filter`, `skip` / `take`, `rev`,
/// `step_by` and `chain` (whose step is a fn-def-stepped
/// adapter) all compose over the real state.
const ADAPTERS_GUEST: &str = r#"use std::collections::BTreeMap;
fn build() -> BTreeMap<i32, i32> {
    let mut m = BTreeMap::new();
    for i in 0..20 {
        m.insert(i, i + 100);
    }
    m
}
fn main() {
    let m = build();
    println!("enum {:?}", m.iter().enumerate().map(|(i, (k, _))| (i, *k)).take(3).collect::<Vec<_>>());
    println!("skip {:?}", m.keys().skip(3).take(4).collect::<Vec<_>>());
    println!("filter {:?}", m.iter().filter(|(k, _)| *k % 3 == 0).map(|(k, _)| *k).collect::<Vec<_>>());
    println!("rev {:?}", m.keys().rev().take(3).collect::<Vec<_>>());
    println!("stepby {:?}", m.keys().step_by(5).collect::<Vec<_>>());
    println!("chain {:?}", m.keys().take(2).chain(m.keys().skip(18)).collect::<Vec<_>>());
    println!("copied {}", m.values().copied().sum::<i32>());
}
"#;

#[test]
fn adapters() {
    assert_both(
        "adapters",
        ADAPTERS_GUEST,
        "enum [(0, 0), (1, 1), (2, 2)]\nskip [3, 4, 5, 6]\nfilter [0, 3, 6, 9, 12, 15, 18]\nrev [19, 18, 17]\nstepby [0, 5, 10, 15]\nchain [0, 1, 18, 19]\ncopied 2190\n",
    );
}

/// Collect shapes: the pair collect through the nested
/// entry, scalar collects (including a short `take`),
/// a `zip` collect, and a round trip back into a map.
const COLLECTS_GUEST: &str = r#"use std::collections::BTreeMap;
fn build() -> BTreeMap<i32, i32> {
    let mut m = BTreeMap::new();
    for i in 0..6 {
        m.insert(i, i + 100);
    }
    m
}
fn main() {
    let m = build();
    println!("pairs {:?}", m.iter().collect::<Vec<_>>());
    println!("keys {:?}", m.keys().collect::<Vec<_>>());
    println!("take {:?}", m.keys().take(2).collect::<Vec<_>>());
    println!("zip {:?}", m.keys().zip(m.values()).collect::<Vec<_>>());
    let back: BTreeMap<i32, i32> = m.iter().map(|(k, v)| (*k, *v)).collect();
    println!("back {} {:?}", back.len(), back);
}
"#;

#[test]
fn collects() {
    assert_both(
        "collects",
        COLLECTS_GUEST,
        "pairs [(0, 100), (1, 101), (2, 102), (3, 103), (4, 104), (5, 105)]\nkeys [0, 1, 2, 3, 4, 5]\ntake [0, 1]\nzip [(0, 100), (1, 101), (2, 102), (3, 103), (4, 104), (5, 105)]\nback 6 {0: 100, 1: 101, 2: 102, 3: 103, 4: 104, 5: 105}\n",
    );
}

/// `extend` with a short borrowed source: under the
/// base this lane branched from, the modelled source's
/// `size_hint` left the trusted-extend body without an
/// upper bound and the extend panicked with a capacity
/// overflow; the real bodies answer exactly.
const EXTEND_KEYS_GUEST: &str = r#"use std::collections::BTreeMap;
fn build() -> BTreeMap<i32, i32> {
    let mut m = BTreeMap::new();
    for i in 0..6 {
        m.insert(i, i + 100);
    }
    m
}
fn main() {
    let m = build();
    let mut v = vec![999];
    v.extend(m.keys().take(3));
    println!("extend {:?}", v);
    let mut w: Vec<(i32, i32)> = Vec::new();
    w.extend(m.iter().map(|(k, v)| (*k, *v)));
    println!("pairs {:?}", w);
}
"#;

#[test]
fn extend_keys() {
    assert_both(
        "extendkeys",
        EXTEND_KEYS_GUEST,
        "extend [999, 0, 1, 2]\npairs [(0, 100), (1, 101), (2, 102), (3, 103), (4, 104), (5, 105)]\n",
    );
}

/// Drop-bearing values: a partially consumed iterator
/// drops mid-iteration, the elements are removed into a
/// vector and drop there exactly once each, in key
/// order. The emptied map is forgotten to keep this
/// guest scoped to the iterator and element drops (the
/// map's own drop is covered by `map_drop` below).
const DROP_GUEST: &str = r#"use std::collections::BTreeMap;
struct Dropper(u32);
impl Drop for Dropper {
    fn drop(&mut self) { println!("drop {}", self.0); }
}
fn main() {
    let mut m = BTreeMap::new();
    for i in 0..4 { m.insert(i, Dropper(i)); }
    {
        let mut it = m.iter();
        println!("first {:?}", it.next().map(|(k, _)| *k));
    }
    println!("iter dropped");
    let mut taken = Vec::new();
    for k in 0..4 { taken.push(m.remove(&k).unwrap()); }
    println!("map empty {}", m.is_empty());
    std::mem::forget(m);
    drop(taken);
    println!("taken dropped");
}
"#;

#[test]
fn drop_forms() {
    assert_both(
        "dropforms",
        DROP_GUEST,
        "first Some(0)\niter dropped\nmap empty true\ndrop 0\ndrop 1\ndrop 2\ndrop 3\ntaken dropped\n",
    );
}

/// The map's own drop with drop-bearing values: the
/// map's `Drop` impl reads the map out and drops it
/// through a real `btree_map::IntoIter`, whose remaining
/// elements drop exactly once each, in key order, in
/// both configurations (the census family A8 shape: the
/// real-layout iterator state used to be judged by the
/// modelled owned state's plan and stopped the drop).
const MAP_DROP_GUEST: &str = r#"use std::collections::BTreeMap;
struct Dropper(u32);
impl Drop for Dropper {
    fn drop(&mut self) { println!("drop {}", self.0); }
}
fn main() {
    let mut m = BTreeMap::new();
    for i in 0..4 { m.insert(i, Dropper(i)); }
    println!("built {}", m.len());
    drop(m);
    println!("map dropped");
}
"#;

#[test]
fn map_drop() {
    assert_both(
        "mapdrop",
        MAP_DROP_GUEST,
        "built 4\ndrop 0\ndrop 1\ndrop 2\ndrop 3\nmap dropped\n",
    );
}

/// A partially consumed owning iterator, in both
/// configurations: the yielded element drops once (by
/// hand here), the iterator's own drop drops exactly the
/// elements it still holds, in key order, and an empty
/// map drops silently. In the default configuration the
/// state is the modelled owned state; under the sysroot
/// it is the real layout, dropped by the `IntoIter`
/// type's own `Drop` impl body.
const INTO_ITER_PARTIAL_GUEST: &str = r#"use std::collections::BTreeMap;
struct Dropper(u32);
impl Drop for Dropper {
    fn drop(&mut self) { println!("drop {}", self.0); }
}
fn main() {
    let mut m = BTreeMap::new();
    for i in 0..5 { m.insert(i, Dropper(i)); }
    let mut it = m.into_iter();
    let first = it.next().unwrap();
    println!("yielded {}", first.0);
    drop(first.1);
    println!("first dropped");
    drop(it);
    println!("iter dropped");
    let empty: BTreeMap<u32, Dropper> = BTreeMap::new();
    drop(empty);
    println!("empty dropped");
}
"#;

#[test]
fn into_iter_partial_drop() {
    assert_both(
        "intoiterpartial",
        INTO_ITER_PARTIAL_GUEST,
        "yielded 0\ndrop 0\nfirst dropped\ndrop 1\ndrop 2\ndrop 3\ndrop 4\niter dropped\nempty dropped\n",
    );
}

/// The set's own drop with drop-bearing elements, in
/// both configurations: the elements drop exactly once
/// each, in key order.
const SET_DROP_GUEST: &str = r#"use std::collections::BTreeSet;
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Dropper(u32);
impl Drop for Dropper {
    fn drop(&mut self) { println!("drop {}", self.0); }
}
fn main() {
    let mut s = BTreeSet::new();
    for i in 0..3 { s.insert(Dropper(i)); }
    println!("built {}", s.len());
    drop(s);
    println!("set dropped");
}
"#;

#[test]
fn set_drop() {
    assert_both(
        "setdrop",
        SET_DROP_GUEST,
        "built 3\ndrop 0\ndrop 1\ndrop 2\nset dropped\n",
    );
}

/// `nth` / `last` directly on `Keys` and `Values`:
/// served by the real bodies under the MIR sysroot.
/// The default configuration's model answers these two
/// consumers wrong (its one-field `Keys` / `Values`
/// state defeats the modelled `nth` step), a defect of
/// the model this retirement replaces, so the guest is
/// asserted under the sysroot only.
const KEYS_NTH_GUEST: &str = r#"use std::collections::BTreeMap;
fn build() -> BTreeMap<i32, i32> {
    let mut m = BTreeMap::new();
    for i in 0..6 {
        m.insert(i, i + 100);
    }
    m
}
fn main() {
    let m = build();
    println!("nth {:?} last {:?}", m.keys().nth(2), m.keys().last());
    println!("vnth {:?} vlast {:?}", m.values().nth(1), m.values().last());
}
"#;

#[test]
fn keys_nth_last_mir() {
    assert_mir_run(
        "keysnth-mir",
        KEYS_NTH_GUEST,
        0,
        "nth Some(2) last Some(5)\nvnth Some(101) vlast Some(105)\n",
        "",
    );
}

/// Empty and single-element trees: both steps report
/// exhaustion immediately or meet on the one element.
const EMPTY_GUEST: &str = r#"use std::collections::{BTreeMap, BTreeSet};
fn main() {
    let m: BTreeMap<i32, i32> = BTreeMap::new();
    println!("empty {:?} {:?} {}", m.iter().next(), m.keys().next_back(), m.iter().count());
    let s: BTreeSet<i32> = BTreeSet::new();
    println!("set {:?}", s.iter().next());
    let mut one = BTreeMap::new();
    one.insert(7, 70);
    let mut it = one.iter();
    println!("one {:?} {:?} {:?}", it.next(), it.next_back(), it.next());
    println!("hint {:?}", one.keys().size_hint());
}
"#;

#[test]
fn empty_and_single() {
    assert_both(
        "empty",
        EMPTY_GUEST,
        "empty None None 0\nset None\none Some((7, 70)) None None\nhint (1, Some(1))\n",
    );
}

/// Zero-sized keys and values: the navigation counts
/// elements it cannot address by value size.
const ZST_GUEST: &str = r#"use std::collections::{BTreeMap, BTreeSet};
fn main() {
    let mut m: BTreeMap<i32, ()> = BTreeMap::new();
    m.insert(1, ());
    m.insert(2, ());
    m.insert(3, ());
    println!("unit vals {}", m.iter().count());
    println!("keys {:?}", m.keys().collect::<Vec<_>>());
    let mut s: BTreeSet<()> = BTreeSet::new();
    s.insert(());
    println!("unit set {}", s.iter().count());
    let mut k: BTreeMap<(), i32> = BTreeMap::new();
    k.insert((), 42);
    println!("unit key {:?}", k.iter().next());
}
"#;

#[test]
fn zst_forms() {
    assert_both(
        "zst",
        ZST_GUEST,
        "unit vals 3\nkeys [1, 2, 3]\nunit set 1\nunit key Some(((), 42))\n",
    );
}
