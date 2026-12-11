//! Consumption of body-built hashbrown table clone
//! products (`HashMap` / `HashSet`) under the MIR
//! sysroot (phase 2, Issue #1163, census family
//! (b)-2): the `CloneClone` claim's blocker (c) in
//! the record at `mir_std_deref_convert_kind`.
//!
//! With the claim experimentally lifted, production
//! completed but consumption read uninitialised
//! buckets: `contains` stopped inside
//! `PartialEq::eq`, the set's iteration inside
//! `IntoIter::next`, and the modelled service
//! completed the guest's output and stopped only in
//! the exit cleanup. The root was the bulk bucket
//! copy inside hashbrown's `RawTable::clone` (a
//! `copy_nonoverlapping` of the whole bucket range
//! out of a byte-displaced pointer): two sequence
//! access judgements mispriced it.
//!
//! - The stride: `seq_element_target` advanced a
//!   byte-denominated sequence by `ty_size` of the
//!   element type, which declines the composite
//!   element types (a multi-field tuple above all)
//!   and so defaulted the advance to one byte --
//!   every bucket after the first was read and
//!   written inside the first bucket's own bytes.
//!   The stride is now the element's full size
//!   (`ty_size_full`, which prices exactly those
//!   composites and agrees with `ty_size` wherever
//!   it answers), in both the byte-displaced rule
//!   and the folded-index rule.
//! - The element read: `read_seq_at_with_elem`
//!   read each element untyped, and an untyped read
//!   at a byte displacement over an allocation's
//!   storage denominates the position as a single
//!   byte, so a wider element read back as its own
//!   first byte. The read is now typed by the
//!   element type, as `read_bulk_base` already
//!   typed the base read: the codec load at the
//!   displacement prices the element whole.
//!
//! With both judgements the whole table surface
//! below is native-identical with the claim lifted
//! (production and consumption, at every table
//! size measured). The kind stays claimed on
//! blocker (d) in the same record -- the
//! body-served bulk and iterator routes over
//! aggregate elements with owning fields, which
//! stop on a transmute shape judgement where the
//! modelled service is exact -- so as shipped the
//! guests below pin the modelled surface: the
//! stops the abstract collection model shows, and
//! the exact shapes it serves, in both
//! configurations.
//!
//! Every expectation below is the native
//! compiler's own output for the same guest unless
//! a paragraph above says otherwise. The MIR
//! sysroot is a host artifact, not a repo one: the
//! tests locate it through
//! `SPARAGMOS_MIR_SYSROOT`, falling back to
//! `~/sysroot-mir-1.100.0-rel`, and skip when it is
//! absent (CI has none, and its behaviour must stay
//! the default one). The default-configuration
//! halves need no sysroot and always run.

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
        "sparagmos-driver-hashclone-{}-{tag}",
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
/// exact exit code and stream contents.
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

/// A guest the driver refuses (exit code 2) with
/// `fragment` in its report.
fn assert_stop(tag: &str, out: &Output, fragment: &str) {
    assert_eq!(
        out.status.code(),
        Some(2),
        "guest {tag} should stop: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(fragment),
        "guest {tag} stop should name {fragment:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}


/// A guest the modelled service stops on in the
/// default configuration while the body-served
/// (MIR) configuration runs it native-exact: the
/// default half is pinned by the stdout it printed
/// before the stop and the stop fragment, the MIR
/// half by the full native run.
fn assert_stop_default_mir_exact(
    tag: &str,
    src: &str,
    default_stdout: &str,
    fragment: &str,
    mir_stdout: &str,
) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        default_stdout,
        "guest {tag}/default printed the wrong stdout"
    );
    assert_stop(&format!("{tag}/default"), &out, fragment);
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_run(&format!("{tag}/mir"), &out, 0, mir_stdout, "");
}

/// A `HashSet<i32>` clone (the bucket element is
/// the pair `(i32, ())`, a four-byte stride):
/// membership, both iteration forms and the length
/// over the copied buckets. The modelled service
/// stops on a freed-allocation read partway in the
/// default configuration; with the claim retired
/// the body-served configuration is native-exact.
#[test]
fn hashset_int_clone_consumption() {
    assert_stop_default_mir_exact(
        "hashset-int-clone",
        r#"use std::collections::HashSet;
fn main() {
    let mut s = HashSet::new();
    s.insert(5);
    s.insert(6);
    s.insert(7);
    let c = s.clone();
    println!("contains5 {}", c.contains(&5));
    println!("contains9 {}", c.contains(&9));
    let mut v: Vec<_> = c.clone().into_iter().collect();
    v.sort();
    println!("into {:?}", v);
    let mut w: Vec<_> = c.iter().copied().collect();
    w.sort();
    println!("iter {:?}", w);
    println!("len {}", c.len());
    println!("done");
}
"#,
        "contains5 true\ncontains9 false\ninto [5, 6, 7]\n",
        "reference into freed allocation",
        "contains5 true\n\
         contains9 false\n\
         into [5, 6, 7]\n\
         iter [5, 6, 7]\n\
         len 3\n\
         done\n",
    );
}

/// A `HashMap<i32, i32>` clone (an eight-byte
/// bucket stride): lookup, membership and both
/// iteration forms; the modelled service is exact
/// for this shape in both configurations.
#[test]
fn hashmap_pair_clone_consumption() {
    assert_both(
        "hashmap-pair-clone",
        r#"use std::collections::HashMap;
fn main() {
    let mut m = HashMap::new();
    m.insert(2, 20);
    m.insert(1, 10);
    let c = m.clone();
    println!("get {:?}", c.get(&2));
    println!("contains {}", c.contains_key(&1));
    let mut pairs: Vec<_> = c.iter().map(|(k, v)| (*k, *v)).collect();
    pairs.sort();
    println!("iter {:?}", pairs);
    let mut owned: Vec<_> = c.into_iter().collect();
    owned.sort();
    println!("into {:?}", owned);
    println!("done");
}
"#,
        0,
        "get Some(20)\n\
         contains true\n\
         iter [(1, 10), (2, 20)]\n\
         into [(1, 10), (2, 20)]\n\
         done\n",
        "",
    );
}

/// A `HashMap<String, i32>` clone: the per-element
/// `clone_from_impl` production (no bulk bucket
/// copy), consumed by lookup and owning iteration.
/// The modelled service completes the guest's own
/// output and stops in the exit cleanup in the
/// default configuration; with the claim retired
/// the body-served configuration is native-exact.
#[test]
fn hashmap_string_key_clone_consumption() {
    assert_stop_default_mir_exact(
        "hashmap-string-clone",
        r#"use std::collections::HashMap;
fn main() {
    let mut m = HashMap::new();
    m.insert(String::from("k"), 3);
    m.insert(String::from("j"), 4);
    let c = m.clone();
    println!("getk {:?}", c.get("k"));
    println!("contains {}", c.contains_key("j"));
    let mut pairs: Vec<_> = c.into_iter().collect();
    pairs.sort();
    println!("into {:?}", pairs);
    println!("done");
}
"#,
        "getk Some(3)\ncontains true\ninto [(\"j\", 4), (\"k\", 3)]\ndone\n",
        "reference into freed allocation",
        "getk Some(3)\ncontains true\ninto [(\"j\", 4), (\"k\", 3)]\ndone\n",
    );
}

/// A `HashSet<String>` clone: membership and
/// owning iteration over the per-element product.
/// The modelled service completes the guest's own
/// output and stops in the exit cleanup in the
/// default configuration; with the claim retired
/// the body-served configuration is native-exact.
#[test]
fn hashset_string_clone_consumption() {
    assert_stop_default_mir_exact(
        "hashset-string-clone",
        r#"use std::collections::HashSet;
fn main() {
    let mut s = HashSet::new();
    s.insert(String::from("a"));
    s.insert(String::from("bb"));
    let c = s.clone();
    println!("contains {} {}", c.contains("a"), c.contains("z"));
    let mut v: Vec<_> = c.into_iter().collect();
    v.sort();
    println!("into {:?}", v);
    println!("done");
}
"#,
        "contains true false\ninto [\"a\", \"bb\"]\ndone\n",
        "reference into freed allocation",
        "contains true false\ninto [\"a\", \"bb\"]\ndone\n",
    );
}

/// A hundred-entry `HashMap` clone: the table has
/// crossed several growth boundaries, so the bulk
/// bucket copy spans many groups; value, shared
/// and owning iteration all sum the whole table.
/// The modelled service is exact for this shape in
/// both configurations.
#[test]
fn hashmap_large_clone_consumption() {
    assert_both(
        "hashmap-large-clone",
        r#"use std::collections::HashMap;
fn main() {
    let mut big: HashMap<i32, i32> = HashMap::new();
    for i in 0..100 {
        big.insert(i, i * 3);
    }
    let c = big.clone();
    let sum: i32 = c.values().sum();
    println!("sum {sum} len {}", c.len());
    let mut iter_sum = 0;
    for (k, v) in &c {
        iter_sum += k + v;
    }
    println!("iter {iter_sum}");
    let into_sum: i32 = c.into_iter().map(|(_, v)| v).sum();
    println!("into {into_sum}");
    println!("done");
}
"#,
        0,
        "sum 14850 len 100\n\
         iter 19800\n\
         into 14850\n\
         done\n",
        "",
    );
}

/// A clone of a clone, a map `clone_from`, and the
/// empty map's clone. The modelled service stops
/// on a freed-allocation read before any output in
/// the default configuration; with the claim
/// retired the body-served configuration is
/// native-exact.
#[test]
fn hashmap_clone_of_clone_and_clone_from() {
    assert_stop_default_mir_exact(
        "hashmap-clone-chain",
        r#"use std::collections::HashMap;
fn main() {
    let mut m = HashMap::new();
    m.insert(1, "one");
    m.insert(2, "two");
    let cc = m.clone().clone();
    println!("cc {:?} {:?}", cc.get(&1), cc.get(&9));
    let src: HashMap<i32, i32> =
        m.iter().map(|(k, v)| (*k, v.len() as i32)).collect();
    let mut target: HashMap<i32, i32> = HashMap::new();
    target.clone_from(&src);
    println!("from {} {:?}", target.len(), target.get(&1));
    let e: HashMap<i32, i32> = HashMap::new();
    let ec = e.clone();
    println!("empty {} {}", ec.len(), ec.is_empty());
    println!("done");
}
"#,
        "",
        "reference into freed allocation",
        "cc Some(\"one\") None\n\
         from 2 Some(3)\n\
         empty 0 true\n\
         done\n",
    );
}

/// A single-entry `HashSet` clone: the smallest
/// bulk bucket copy (four buckets, three of them
/// uninitialised) still lands every bucket. The
/// modelled service is exact for this shape in
/// both configurations.
#[test]
fn hashset_single_clone_consumption() {
    assert_both(
        "hashset-single-clone",
        r#"use std::collections::HashSet;
fn main() {
    let mut s = HashSet::new();
    s.insert(5);
    let c = s.clone();
    println!("contains {}", c.contains(&5));
    let mut v: Vec<_> = c.into_iter().collect();
    v.sort();
    println!("into {:?}", v);
    println!("done");
}
"#,
        0,
        "contains true\n\
         into [5]\n\
         done\n",
        "",
    );
}
