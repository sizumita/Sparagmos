//! Collect-built `BTreeMap` / `BTreeSet` construction: the
//! bulk bottom-up build (`FromIterator::from_iter`, which
//! sorts the collected pairs and builds the tree from the
//! sorted sequence) in both configurations.
//!
//! The build stopped in both configurations with a
//! value-comparison type mismatch whenever the collected
//! pairs carried duplicate keys at driftsort merge scale
//! (and silently mis-built -- wrong length, wrong surviving
//! value -- at neighbouring scales). Insert-built maps were
//! unaffected. Two judgements in the sequence machinery
//! mispriced the same access:
//!
//! - The stable sort's merge copies the shorter run into
//!   the scratch buffer, a `[MaybeUninit<u8>; 4096]` stack
//!   array viewed as `[MaybeUninit<T>]`. The pointer the
//!   merge dereferences comes from
//!   `<[MaybeUninit<T>]>::as_mut_ptr`, whose second cast
//!   (`*mut [MaybeUninit<T>]` to `*mut T`) denotes the
//!   slice's first element entered through the wrapper.
//!   Conversion judged that cast as denoting the sequence
//!   as a whole (the `DataPtr` fallback), so the
//!   comparator's field projection walked the scratch
//!   storage's stored form and read the whole pair where
//!   the pair's first field belonged. Conversion now
//!   recognises the shape (`cast_slice_elem_entry_depth`)
//!   and emits `Rvalue::PtrFirstElemField`, the first-element
//!   retarget composed with the wrapper entry.
//! - The bulk copy into the byte-denominated scratch priced
//!   its elements by `ty_size`, which declines multi-field
//!   tuples, so the sequence composition advanced one byte
//!   slot per element instead of one element width. The
//!   stride judgement (`seq_slot_stride`) now prices the
//!   access element by the full layout walk (`ty_size_full`),
//!   as the rest of the byte model does.
//!
//! The retarget composes with the rest of the pointer
//! machinery through one further judgement: a pointer that
//! already denotes an entered element (an element index
//! followed by the entry step) is its own first element, so
//! `ptr_first_elem_value` no longer appends a first-element
//! step behind the entry -- the appended step walked into
//! the element's own first field, and offsets over the
//! result carried a displacement no read could resolve
//! (the large-input stable-sort walks over the sort
//! scratch are the shape that exposed it).
//!
//! Named remainders:
//!
//! - Under the MIR sysroot, a collect build at the largest
//!   size exercised here (1000 pairs) stops with a read of
//!   an uninitialized allocation inside the bulk build.
//!   The base this lane branched from stops at 100 pairs
//!   with the comparison mismatch fixed here, so the build
//!   never reached that read; it is a further remainder the
//!   fix exposes, in the uninitialised-read family, not
//!   part of this lane's mechanism. The default
//!   configuration builds all sizes, and the MIR
//!   configuration builds through 100 pairs (see
//!   `collect_map_sizes`).
//! - `BTreeSet<String>` built by collect under the MIR
//!   sysroot is still silently unsorted: the set's
//!   `from_iter` sorts with the default comparator
//!   (`inputs.sort()`), whose function-item comparator
//!   never reaches the modelled comparison in that
//!   configuration -- a different mechanism from the
//!   closure-comparator path fixed here (the map's
//!   `sort_by` and the set's scalar-element forms work;
//!   the default configuration is correct).
//! - Reading the scratch storage back byte by byte after
//!   an element-wise bulk copy into it (a `u8` view of a
//!   region whose slots hold whole elements) still stops
//!   on the byte view's denomination judgement, and a
//!   bare local byte array cast straight to a wider element
//!   type still mis-prices the pointer as an address: both
//!   reproduce identically on the base this lane branched
//!   from and are separate families.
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
        "sparagmos-driver-btree-collect-{}-{tag}",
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

/// Run `src` in both configurations with the same
/// expectation.
fn assert_both(tag: &str, src: &str, stdout: &str) {
    assert_default_run(tag, src, 0, stdout, "");
    assert_mir_run(tag, src, 0, stdout, "");
}

const LOOKUPS: &str = r#"
use std::collections::BTreeMap;
fn main() {
    let m: BTreeMap<i32, i32> = (0..40).map(|i| ((i % 20) * 3, i)).collect();
    println!("len {}", m.len());
    println!("get0 {:?}", m.get(&0));
    println!("get57 {:?}", m.get(&57));
    println!("get58 {:?}", m.get(&58));
    println!("contains33 {}", m.contains_key(&33));
    println!("contains34 {}", m.contains_key(&34));
}
"#;

#[test]
fn collect_map_lookups() {
    assert_both(
        "lookups",
        LOOKUPS,
        "len 20\nget0 Some(20)\nget57 Some(39)\nget58 None\ncontains33 true\ncontains34 false\n",
    );
}

const ITERATION: &str = r#"
use std::collections::BTreeMap;
fn main() {
    let m: BTreeMap<i32, i32> = (0..40).map(|i| ((i * 17) % 23, i)).collect();
    println!("{:?}", m.iter().collect::<Vec<_>>());
    println!("{:?}", m.keys().collect::<Vec<_>>());
    println!("{:?}", m.values().collect::<Vec<_>>());
}
"#;

#[test]
fn collect_map_iteration_order() {
    assert_both(
        "iteration",
        ITERATION,
        "[(0, 23), (1, 19), (2, 38), (3, 34), (4, 30), (5, 26), (6, 22), (7, 18), (8, 37), (9, 33), (10, 29), (11, 25), (12, 21), (13, 17), (14, 36), (15, 32), (16, 28), (17, 24), (18, 20), (19, 39), (20, 35), (21, 31), (22, 27)]\n[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22]\n[23, 19, 38, 34, 30, 26, 22, 18, 37, 33, 29, 25, 21, 17, 36, 32, 28, 24, 20, 39, 35, 31, 27]\n",
    );
}

const STRING_KEYS: &str = r#"
use std::collections::BTreeMap;
fn main() {
    let m: BTreeMap<String, i32> = (0..40).map(|i| (format!("k{:02}", i % 20), i)).collect();
    println!("len {}", m.len());
    println!("get k07 {:?}", m.get("k07"));
    println!("keys {:?}", m.keys().collect::<Vec<_>>());
}
"#;

#[test]
fn collect_map_string_keys() {
    assert_both(
        "string-keys",
        STRING_KEYS,
        "len 20\nget k07 Some(27)\nkeys [\"k00\", \"k01\", \"k02\", \"k03\", \"k04\", \"k05\", \"k06\", \"k07\", \"k08\", \"k09\", \"k10\", \"k11\", \"k12\", \"k13\", \"k14\", \"k15\", \"k16\", \"k17\", \"k18\", \"k19\"]\n",
    );
}

const SET_BUILD: &str = r#"
use std::collections::BTreeSet;
fn main() {
    let s: BTreeSet<i32> = (0..40).map(|i| (i * 17) % 20).collect();
    println!("len {} {:?}", s.len(), s.iter().collect::<Vec<_>>());
    println!("contains7 {}", s.contains(&7));
    println!("contains20 {}", s.contains(&20));
}
"#;

#[test]
fn collect_set_build() {
    assert_both(
        "set",
        SET_BUILD,
        "len 20 [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19]\ncontains7 true\ncontains20 false\n",
    );
}

const SET_STRING: &str = r#"
use std::collections::BTreeSet;
fn main() {
    let s: BTreeSet<String> = (0..40).map(|i| format!("k{:02}", (i * 17) % 20)).collect();
    println!("len {} {:?}", s.len(), s.iter().collect::<Vec<_>>());
}
"#;

#[test]
fn collect_set_string_keys_default() {
    // The MIR configuration's set build sorts through the
    // default comparator, the remainder named in the file
    // header; the default configuration serves it.
    assert_default_run(
        "set-string",
        SET_STRING,
        0,
        "len 20 [\"k00\", \"k01\", \"k02\", \"k03\", \"k04\", \"k05\", \"k06\", \"k07\", \"k08\", \"k09\", \"k10\", \"k11\", \"k12\", \"k13\", \"k14\", \"k15\", \"k16\", \"k17\", \"k18\", \"k19\"]\n",
        "",
    );
}

const RANGE: &str = r#"
use std::collections::BTreeMap;
fn main() {
    let m: BTreeMap<i32, i32> = (0..100).map(|i| (i % 30, i)).collect();
    println!("{:?}", m.range(5..12).collect::<Vec<_>>());
    println!("count {}", m.range(..).count());
    println!("rev {:?}", m.range(5..12).rev().take(2).collect::<Vec<_>>());
}
"#;

#[test]
fn collect_map_range() {
    // Range iteration is served under the MIR sysroot
    // (see driver_btree_range_real.rs); the default
    // configuration keeps its recorded stop there.
    assert_mir_run(
        "range",
        RANGE,
        0,
        "[(5, 95), (6, 96), (7, 97), (8, 98), (9, 99), (10, 70), (11, 71)]\ncount 30\nrev [(11, 71), (10, 70)]\n",
        "",
    );
}

const MIXED: &str = r#"
use std::collections::BTreeMap;
fn main() {
    let mut m: BTreeMap<i32, i32> = (0..30).map(|i| (i * 2, i)).collect();
    m.insert(7, 700);
    m.insert(60, 600);
    let old = m.insert(10, 1000);
    println!("len {} old {:?}", m.len(), old);
    println!("{:?}", m.iter().take(5).collect::<Vec<_>>());
    println!("get7 {:?} get60 {:?}", m.get(&7), m.get(&60));
}
"#;

#[test]
fn collect_then_insert_mixed() {
    assert_both(
        "mixed",
        MIXED,
        "len 32 old Some(5)\n[(0, 0), (2, 1), (4, 2), (6, 3), (7, 700)]\nget7 Some(700) get60 Some(600)\n",
    );
}

const SIZES: &str = r#"
use std::collections::BTreeMap;
fn main() {
    for n in [0i32, 1, 11, 12, 40, 100, 1000] {
        let m: BTreeMap<i32, i32> = (0..n).map(|i| (i % 37, i)).collect();
        let sum: i32 = m.values().sum();
        println!("n={} len={} sum={} first={:?}", n, m.len(), sum, m.iter().next());
    }
}
"#;

#[test]
fn collect_map_sizes() {
    // All sizes in the default configuration; under the MIR
    // sysroot the 1000-pair build stops on the
    // uninitialised-allocation read named in the header, so
    // the MIR run covers the sizes through 100 pairs.
    assert_default_run(
        "sizes",
        SIZES,
        0,
        "n=0 len=0 sum=0 first=None\nn=1 len=1 sum=0 first=Some((0, 0))\nn=11 len=11 sum=55 first=Some((0, 0))\nn=12 len=12 sum=66 first=Some((0, 0))\nn=40 len=37 sum=777 first=Some((0, 37))\nn=100 len=37 sum=2997 first=Some((0, 74))\nn=1000 len=37 sum=36297 first=Some((0, 999))\n",
        "",
    );
    assert_mir_run(
        "sizes-mir",
        SIZES_MIR,
        0,
        "n=0 len=0 sum=0 first=None\nn=1 len=1 sum=0 first=Some((0, 0))\nn=11 len=11 sum=55 first=Some((0, 0))\nn=12 len=12 sum=66 first=Some((0, 0))\nn=40 len=37 sum=777 first=Some((0, 37))\nn=100 len=37 sum=2997 first=Some((0, 74))\n",
        "",
    );
}

const SIZES_MIR: &str = r#"
use std::collections::BTreeMap;
fn main() {
    for n in [0i32, 1, 11, 12, 40, 100] {
        let m: BTreeMap<i32, i32> = (0..n).map(|i| (i % 37, i)).collect();
        let sum: i32 = m.values().sum();
        println!("n={} len={} sum={} first={:?}", n, m.len(), sum, m.iter().next());
    }
}
"#;

const STRUCT_KEYS: &str = r#"
use std::collections::BTreeMap;
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
struct Key(i32, i32);
fn main() {
    let m: BTreeMap<Key, i32> = (0..40).map(|i| (Key((i % 20) * 3, i % 5), i)).collect();
    println!("len {}", m.len());
    println!("get {:?}", m.get(&Key(30, 2)));
    println!("first {:?}", m.iter().next());
    println!("last {:?}", m.iter().next_back());
}
"#;

#[test]
fn collect_map_struct_keys() {
    assert_both(
        "struct-keys",
        STRUCT_KEYS,
        "len 20\nget None\nfirst Some((Key(0, 0), 20))\nlast Some((Key(57, 4), 39))\n",
    );
}

const TUPLE_KEYS: &str = r#"
use std::collections::BTreeMap;
fn main() {
    let m: BTreeMap<(i32, i32), i32> = (0..40).map(|i| ((i % 20, i % 3), i)).collect();
    println!("len {}", m.len());
    println!("{:?}", m.iter().take(3).collect::<Vec<_>>());
    println!("get {:?}", m.get(&(19, 2)));
}
"#;

#[test]
fn collect_map_tuple_keys() {
    assert_both(
        "tuple-keys",
        TUPLE_KEYS,
        "len 40\n[((0, 0), 0), ((0, 2), 20), ((1, 0), 21)]\nget None\n",
    );
}

const SORT_BY_DUP: &str = r#"
fn main() {
    let mut v: Vec<(i32, i32)> = (0..40).map(|i| ((i % 20) * 3, i)).collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    println!("{:?}", v.iter().map(|p| p.0).collect::<Vec<_>>());
    let mut w: Vec<(String, i32)> = (0..40).map(|i| (format!("k{:02}", i % 20), i)).collect();
    w.sort_by(|a, b| a.0.cmp(&b.0));
    println!("{:?}", w.iter().map(|p| p.1).collect::<Vec<_>>());
    let mut u: Vec<(i32, i32)> = (0..40).map(|i| ((i % 20) * 3, i)).collect();
    u.sort();
    println!("{:?}", u.iter().map(|p| p.0).collect::<Vec<_>>());
}
"#;

#[test]
fn sort_by_duplicate_keys() {
    assert_both(
        "sort-by-dup",
        SORT_BY_DUP,
        "[0, 0, 3, 3, 6, 6, 9, 9, 12, 12, 15, 15, 18, 18, 21, 21, 24, 24, 27, 27, 30, 30, 33, 33, 36, 36, 39, 39, 42, 42, 45, 45, 48, 48, 51, 51, 54, 54, 57, 57]\n[0, 20, 1, 21, 2, 22, 3, 23, 4, 24, 5, 25, 6, 26, 7, 27, 8, 28, 9, 29, 10, 30, 11, 31, 12, 32, 13, 33, 14, 34, 15, 35, 16, 36, 17, 37, 18, 38, 19, 39]\n[0, 0, 3, 3, 6, 6, 9, 9, 12, 12, 15, 15, 18, 18, 21, 21, 24, 24, 27, 27, 30, 30, 33, 33, 36, 36, 39, 39, 42, 42, 45, 45, 48, 48, 51, 51, 54, 54, 57, 57]\n",
    );
}
