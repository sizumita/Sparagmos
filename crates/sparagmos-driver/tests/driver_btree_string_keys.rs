//! Owned `String` keys in `BTreeMap` / `BTreeSet` under
//! the MIR sysroot, and the stored-string ordering they
//! stand on.
//!
//! The defect, as recorded by the range lane: inserting
//! six distinct `String` keys left a map of length 1 whose
//! `get` found nothing. The map's construction and the
//! search's navigation were never at fault -- the keys the
//! search compared were misread. `Ord::cmp` is served by
//! the modelled value comparison in every configuration
//! (the claim is not one of the retired families), and the
//! comparison judged a stored `String` -- one loaded out
//! of a collection's storage, which takes the real
//! aggregate form -- only against a bare string side. Two
//! aggregate-shaped sides fell to the structural
//! comparison, which orders the aggregates by their
//! bookkeeping fields and resolves the buffer pointer to
//! the single element at its recorded projection (the
//! first byte): two stored strings sharing a first byte,
//! a capacity and a length ordered `Equal` however their
//! remaining bytes differed, and a stored string against
//! a local aggregate string could stop on the structural
//! mismatch outright. The B-tree search, comparing the
//! probe key against the keys in node storage, therefore
//! found every probe equal to the first key (inserts
//! replaced it, `len` stayed 1) or walked past the key it
//! sought (`get` found nothing). The equality comparison
//! already judged the same pair by the two texts (see
//! `values_equal`); the ordering comparison now does the
//! same: when a side denotes its string in the real
//! aggregate form or the element form and the partner is
//! an aggregate that denotes its string in either form,
//! the pair orders as the two texts. The blindness was
//! never B-tree-specific -- sorting or binary-searching a
//! `Vec<String>`, or ordering a `(String, i32)` pair, hit
//! the same judgement -- and the fix is in the shared
//! comparison, not in the tree.
//!
//! What decides whether a map is affected is the form the
//! keys' construction leaves them in: keys built by
//! `format!` (and, in the MIR configuration, keys read
//! back out of any storage) take the aggregate form,
//! while the modelled construction of the default
//! configuration leaves the bare form the comparison
//! always read correctly -- which is why the default
//! configuration was never wrong here.
//!
//! Named remainders (all verified identical on the base
//! this lane branched from):
//!
//! - A `BTreeMap` built by `collect` (the bulk bottom-up
//!   build) stops with a value-comparison type mismatch
//!   in both configurations, at the build itself -- the
//!   collect entry's family, recorded by the iteration
//!   lanes. Insert-built maps, including maps whose KEYS
//!   were built by a collect into a `Vec` first (see
//!   `collect_built_keys` below), are unaffected.
//! - Ordering two `Box<String>` values read out of a
//!   `Vec` answers `Greater` for an ascending pair in the
//!   MIR configuration (locally held boxes order
//!   correctly, and equality is correct): the stored-box
//!   pair presentation of the box-pointee comparison, a
//!   different mechanism from the stored-string read
//!   fixed here.
//! - `slice::sort` / `sort_unstable` with the default
//!   comparator (the `Ord::cmp` function item) over a
//!   `Vec<String>` whose elements were collected leave
//!   the order untouched in the MIR configuration,
//!   identically on the base: that route's comparisons
//!   never reach the modelled comparison as a string
//!   pair, while a guest closure handed to `sort_by`
//!   over the same vector (whose `cmp` calls are direct)
//!   orders correctly, as does `sort` over a
//!   literal-built vector in both configurations.
//! - Composing a B-tree iterator through the `&mut I`
//!   blanket `Iterator` impl stops with a
//!   field-projection type mismatch in the MIR
//!   configuration (the blanket-adapter family, recorded
//!   by the iteration lanes).
//! - Dropping a `BTreeMap` whose value type carries a
//!   hand-written `Drop` impl stops on an unsupported
//!   `Drop` terminator in both configurations (the
//!   drop-glue family).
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
        "sparagmos-driver-btree-string-keys-{}-{tag}",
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

/// The headline guest: six distinct keys built by
/// `format!` -- the construction that leaves the keys in
/// the aggregate form. On the base the MIR configuration
/// kept a length-1 map whose `get` found nothing.
const FORMAT_KEYS_GUEST: &str = r#"use std::collections::BTreeMap;
fn main() {
    let mut m: BTreeMap<String, i32> = BTreeMap::new();
    for i in 0..6 {
        m.insert(format!("key{}", i), i);
    }
    println!("len {}", m.len());
    for i in 0..6 {
        println!("get{} {:?}", i, m.get(&format!("key{}", i)));
    }
    println!("strprobe {:?}", m.get("key3"));
    println!("keys {:?}", m.keys().collect::<Vec<_>>());
}
"#;

#[test]
fn format_built_keys() {
    assert_both(
        "fmtkeys",
        FORMAT_KEYS_GUEST,
        "len 6\nget0 Some(0)\nget1 Some(1)\nget2 Some(2)\nget3 Some(3)\nget4 Some(4)\nget5 Some(5)\nstrprobe Some(3)\nkeys [\"key0\", \"key1\", \"key2\", \"key3\", \"key4\", \"key5\"]\n",
    );
}

/// Sixty keys: enough to split leaves and grow the tree
/// past one level, with overwrite / remove churn and the
/// key-value ends read back.
const BIG_TREE_GUEST: &str = r#"use std::collections::BTreeMap;
fn main() {
    let mut m: BTreeMap<String, i32> = BTreeMap::new();
    for i in 0..60 {
        m.insert(format!("key{:03}", i), i);
    }
    println!("len {}", m.len());
    println!("gets {} {} {}", m.get("key000").unwrap(), m.get("key037").unwrap(), m.get("key059").unwrap());
    println!("absent {:?}", m.get("key060"));
    println!("contains {}", m.contains_key("key042"));
    let old = m.insert(format!("key010"), 999);
    println!("overwrite {:?} len {} now {}", old, m.len(), m.get("key010").unwrap());
    let r = m.remove("key010");
    println!("remove {:?} len {} get {:?}", r, m.len(), m.get("key010"));
    println!("first5 {:?}", m.keys().take(5).collect::<Vec<_>>());
    println!("last3 {:?}", m.keys().rev().take(3).collect::<Vec<_>>());
    println!("gkv {:?} first {:?} last {:?}", m.get_key_value("key020"), m.first_key_value().map(|(k, v)| (k.as_str(), *v)), m.last_key_value().map(|(k, v)| (k.as_str(), *v)));
}
"#;

#[test]
fn big_tree_growth_and_churn() {
    assert_both(
        "bigtree",
        BIG_TREE_GUEST,
        "len 60\ngets 0 37 59\nabsent None\ncontains true\noverwrite Some(10) len 60 now 999\nremove Some(999) len 59 get None\nfirst5 [\"key000\", \"key001\", \"key002\", \"key003\", \"key004\"]\nlast3 [\"key059\", \"key058\", \"key057\"]\ngkv Some((\"key020\", 20)) first Some((\"key000\", 0)) last Some((\"key059\", 59))\n",
    );
}

/// The empty key, shared-prefix keys (whose first bytes
/// all agree -- the shape the structural comparison
/// could not tell apart) and long heap-allocated keys.
const PREFIX_KEYS_GUEST: &str = r#"use std::collections::BTreeMap;
fn main() {
    let mut p: BTreeMap<String, i32> = BTreeMap::new();
    p.insert(String::new(), -1);
    p.insert("a".to_string(), 0);
    p.insert("aa".to_string(), 1);
    p.insert("aaa".to_string(), 2);
    p.insert("aaaa".to_string(), 3);
    p.insert("aab".to_string(), 4);
    p.insert("ab".to_string(), 5);
    p.insert("b".to_string(), 6);
    let long1 = "x".repeat(200);
    let long2 = format!("{}y", "x".repeat(199));
    p.insert(long1.clone(), 7);
    p.insert(long2.clone(), 8);
    println!("p len {}", p.len());
    println!("p empty {:?} aaa {:?} aab {:?} long {:?}", p.get(""), p.get("aaa"), p.get("aab"), p.get(long2.as_str()));
    println!("p keylens {:?}", p.keys().map(|k| k.len()).collect::<Vec<_>>());
}
"#;

#[test]
fn prefix_empty_and_long_keys() {
    assert_both(
        "prefix",
        PREFIX_KEYS_GUEST,
        "p len 10\np empty Some(-1) aaa Some(2) aab Some(4) long Some(8)\np keylens [0, 1, 2, 3, 4, 3, 2, 1, 200, 200]\n",
    );
}

/// Keys built by a `collect` into a `Vec` first, then
/// cloned into the map: the stored keys are read out of
/// one collection's storage into another's.
const COLLECT_KEYS_GUEST: &str = r#"use std::collections::BTreeMap;
fn main() {
    let ks: Vec<String> = (0..20).map(|i| format!("c{}", i)).collect();
    let mut cm: BTreeMap<String, i32> = BTreeMap::new();
    for (i, k) in ks.iter().enumerate() {
        cm.insert(k.clone(), i as i32);
    }
    println!("len {} get {:?}", cm.len(), cm.get("c17"));
    println!("keys {:?}", cm.keys().collect::<Vec<_>>());
}
"#;

#[test]
fn collect_built_keys() {
    assert_both(
        "collectkeys",
        COLLECT_KEYS_GUEST,
        "len 20 get Some(17)\nkeys [\"c0\", \"c1\", \"c10\", \"c11\", \"c12\", \"c13\", \"c14\", \"c15\", \"c16\", \"c17\", \"c18\", \"c19\", \"c2\", \"c3\", \"c4\", \"c5\", \"c6\", \"c7\", \"c8\", \"c9\"]\n",
    );
}

/// Word keys inserted out of order through `to_string`:
/// the construction-route control at tree scale.
const WORD_KEYS_GUEST: &str = r#"use std::collections::BTreeMap;
fn main() {
    let mut m: BTreeMap<String, i32> = BTreeMap::new();
    let words = ["pear", "apple", "fig", "kiwi", "plum", "date", "melon", "grape", "lemon", "mango", "peach", "cherry"];
    for (i, w) in words.iter().enumerate() {
        m.insert(w.to_string(), i as i32);
    }
    println!("len {}", m.len());
    println!("fig {:?} mango {:?} absent {:?}", m.get("fig"), m.get("mango"), m.get("quince"));
    println!("keys {:?}", m.keys().collect::<Vec<_>>());
    println!("rm {:?} len {}", m.remove("date"), m.len());
}
"#;

#[test]
fn word_keys_unsorted() {
    assert_both(
        "wordkeys",
        WORD_KEYS_GUEST,
        "len 12\nfig Some(2) mango Some(9) absent None\nkeys [\"apple\", \"cherry\", \"date\", \"fig\", \"grape\", \"kiwi\", \"lemon\", \"mango\", \"melon\", \"peach\", \"pear\", \"plum\"]\nrm Some(5) len 11\n",
    );
}

/// Ranges over `String` keys: the bound search compares
/// the bounds against node-storage keys exactly as the
/// insert search does. MIR configuration only -- the
/// default configuration keeps the range step's recorded
/// stop (pinned below).
const RANGES_GUEST: &str = r#"use std::collections::BTreeMap;
use std::ops::Bound::{Excluded, Included, Unbounded};
fn main() {
    let mut m: BTreeMap<String, i32> = BTreeMap::new();
    for i in 0..60 {
        m.insert(format!("key{:03}", i), i);
    }
    println!("range {:?}", m.range((Included("key010".to_string()), Excluded("key014".to_string()))).map(|(k, _)| k).collect::<Vec<_>>());
    println!("range2 {:?}", m.range("key055".to_string()..).map(|(k, _)| k).collect::<Vec<_>>());
    println!("range3 {:?}", m.range((Unbounded, Included("key002".to_string()))).map(|(k, _)| k).collect::<Vec<_>>());
    println!("empty {:?}", m.range("key015".to_string().."key015".to_string()).count());
}
"#;

#[test]
fn string_key_ranges() {
    assert_mir_run(
        "ranges-mir",
        RANGES_GUEST,
        0,
        "range [\"key010\", \"key011\", \"key012\", \"key013\"]\nrange2 [\"key055\", \"key056\", \"key057\", \"key058\", \"key059\"]\nrange3 [\"key000\", \"key001\", \"key002\"]\nempty 0\n",
        "",
    );
}

/// The default configuration's recorded stop for the
/// range step over a `String`-keyed map, pinned as the
/// range lane pinned it for scalar keys.
#[test]
fn string_range_step_unserved_in_default() {
    let dir = temp_dir("defaultpin");
    let guest = fixture(&dir, "guest.rs", RANGES_GUEST);
    let out = run_driver(&guest, &[], &[]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "");
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        stderr.starts_with(
            "sparagmos-driver run: unsupported: unsupported terminator: runtime support: \
             Iterator::next for std::collections::btree_map::Range<std::string::String, i32> is not runtime-supported\n"
        ),
        "default-config string-key range step changed its stop: {stderr}"
    );
}

/// `BTreeSet<String>`: insertion in reverse order,
/// membership, the ends, and removal.
const SET_GUEST: &str = r#"use std::collections::BTreeSet;
fn main() {
    let mut s: BTreeSet<String> = BTreeSet::new();
    for i in 0..30 {
        s.insert(format!("s{:02}", 29 - i));
    }
    println!("set len {} has {} first {:?} last {:?}", s.len(), s.contains("s07"), s.first(), s.last());
    println!("set iter {:?}", s.iter().take(3).collect::<Vec<_>>());
    let sr = s.remove("s07");
    println!("set remove {} len {} has {}", sr, s.len(), s.contains("s07"));
}
"#;

#[test]
fn btree_set_string_keys() {
    assert_both(
        "setkeys",
        SET_GUEST,
        "set len 30 has true first Some(\"s00\") last Some(\"s29\")\nset iter [\"s00\", \"s01\", \"s02\"]\nset remove true len 29 has false\n",
    );
}

/// The set's range over `String` members (MIR only, as
/// with the map's range).
const SET_RANGE_GUEST: &str = r#"use std::collections::BTreeSet;
fn main() {
    let mut s: BTreeSet<String> = BTreeSet::new();
    for i in 0..30 {
        s.insert(format!("s{:02}", i));
    }
    println!("set range {:?}", s.range("s10".to_string().."s13".to_string()).collect::<Vec<_>>());
    println!("set range rev {:?}", s.range("s27".to_string()..).rev().collect::<Vec<_>>());
}
"#;

#[test]
fn btree_set_string_range() {
    assert_mir_run(
        "setrange-mir",
        SET_RANGE_GUEST,
        0,
        "set range [\"s10\", \"s11\", \"s12\"]\nset range rev [\"s29\", \"s28\", \"s27\"]\n",
        "",
    );
}

/// The entry API over `String` keys: the vacant /
/// occupied decision is the same search.
const ENTRY_GUEST: &str = r#"use std::collections::BTreeMap;
fn main() {
    let mut e: BTreeMap<String, i32> = BTreeMap::new();
    *e.entry("one".to_string()).or_insert(1) += 10;
    *e.entry("one".to_string()).or_insert(2) += 100;
    e.entry("two".to_string()).or_insert(2);
    e.entry(format!("thr{}", "ee")).or_insert(3);
    println!("entry {:?} {:?} {:?} len {}", e.get("one"), e.get("two"), e.get("three"), e.len());
}
"#;

#[test]
fn entry_api() {
    assert_both(
        "entry",
        ENTRY_GUEST,
        "entry Some(111) Some(2) Some(3) len 3\n",
    );
}

/// The mechanism under the family, pinned directly:
/// ordering `String` values read out of storage -- the
/// elements of a `Vec<String>`, against each other and
/// against a local string, and as the first field of a
/// pair -- plus `binary_search` and a `sort_by` whose
/// closure calls `cmp` directly, over stored strings.
/// On the base the MIR configuration ordered every
/// stored pair `Equal` (and stopped on the
/// stored-against-local pair).
const STORED_ORDERING_GUEST: &str = r#"fn main() {
    let mut v: Vec<String> = Vec::new();
    for i in 0..4 {
        v.push(format!("key{}", i));
    }
    println!("cmp {:?} {:?} {:?} {:?}", v[0].cmp(&v[1]), v[1].cmp(&v[0]), v[0].cmp(&v[2]), v[2].cmp(&v[3]));
    println!("eq {} {}", v[0] == v[1], v[1] == "key1".to_string());
    let local = "key1".to_string();
    println!("elem/local {:?} {:?}", v[1].cmp(&local), v[0].cmp(&local));
    let vp: Vec<(String, i32)> = vec![("key0".to_string(), 0), ("key1".to_string(), 1)];
    println!("pair {:?}", vp[0].cmp(&vp[1]));
    let mut w: Vec<String> = (0..4).rev().map(|i| format!("key{}", i)).collect();
    w.sort_by(|x, y| x.cmp(y));
    println!("sorted {:?}", w);
    println!("binsearch {:?}", v.binary_search(&"key2".to_string()));
}
"#;

#[test]
fn stored_string_ordering() {
    assert_both(
        "storedord",
        STORED_ORDERING_GUEST,
        "cmp Less Greater Less Less\neq false true\nelem/local Equal Less\npair Less\nsorted [\"key0\", \"key1\", \"key2\", \"key3\"]\nbinsearch Ok(2)\n",
    );
}

/// `String` values under scalar keys: the control that
/// was never broken, kept as one.
const STRING_VALUES_GUEST: &str = r#"use std::collections::BTreeMap;
fn main() {
    let mut vm: BTreeMap<i32, String> = BTreeMap::new();
    for i in 0..10 {
        vm.insert(i, format!("v{}", i));
    }
    println!("values {:?} {:?}", vm.get(&3), vm.get(&9));
    println!("vals {:?}", vm.values().collect::<Vec<_>>());
}
"#;

#[test]
fn string_values_control() {
    assert_both(
        "strvals",
        STRING_VALUES_GUEST,
        "values Some(\"v3\") Some(\"v9\")\nvals [\"v0\", \"v1\", \"v2\", \"v3\", \"v4\", \"v5\", \"v6\", \"v7\", \"v8\", \"v9\"]\n",
    );
}
