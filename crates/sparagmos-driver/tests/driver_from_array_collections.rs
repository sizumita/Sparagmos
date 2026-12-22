//! Array construction of the standard collections
//! through `From` / `Into` (`HashMap::from([(k, v); N])`
//! and its siblings).
//!
//! std's `From<[T; N]>` impls for the map, set, heap
//! and list collections are one-line delegations to the
//! collection's own `from_iter` over the array, and a
//! guest naming `from_iter` (or `collect`) directly ran
//! in both configurations. The `From` spelling stopped
//! in the default configuration: the conversion model's
//! dispatch serves an enumerated list of conversion
//! shapes and the array-to-collection pair is not one
//! of them, so the call fell through to "From::from
//! from [(&str, u128); 2] to std::collections::
//! HashMap<&str, u128, ...> is not runtime-supported" --
//! the stop the run-make recipe `repr128-dwarf` reached
//! after its DWARF load, and the only stop of
//! `extern-fn-reachable` (a `BTreeSet<&str>` built from
//! a `[&str; 6]`).
//!
//! The cure is a collection judgement, not a model
//! extension: for exactly these pairs the reach walk
//! collects the std instance body (see
//! `array_collection_from_needs_body` in the driver's
//! reach walk), and the body executes its `from_iter`
//! delegation through the same judgements that serve a
//! direct `collect`. The two array constructions the
//! dispatch does serve -- `Vec` and `VecDeque` -- are
//! not named by the judgement, so their modelled
//! conversions are not displaced (pinned below).
//!
//! Every expectation below is the native compiler's
//! own output for the same guest (exit code, stdout,
//! and stderr). The MIR sysroot is a host artifact, not
//! a repo one: the tests locate it through
//! `SPARAGMOS_MIR_SYSROOT`, falling back to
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
        "sparagmos-driver-fromarray-{}-{tag}",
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

const HASHMAP_PAIRS: &str = r#"
use std::collections::HashMap;
fn main() {
    let m = HashMap::from([("a", 128u128), ("b", 7u128)]);
    println!("len {}", m.len());
    println!("a {:?}", m.get("a"));
}
"#;

#[test]
fn hash_map_from_array_pairs() {
    assert_both("hashmap-pairs", HASHMAP_PAIRS, 0, "len 2\na Some(128)\n", "");
}

const HASHMAP_OWNED: &str = r#"
use std::collections::HashMap;
fn main() {
    let m = HashMap::from([(String::from("alpha"), 1i32), (String::from("beta"), 2i32)]);
    println!("len {}", m.len());
    println!("alpha {:?}", m.get("alpha"));
}
"#;

#[test]
fn hash_map_from_array_owned_keys() {
    assert_both("hashmap-owned", HASHMAP_OWNED, 0, "len 2\nalpha Some(1)\n", "");
}

const HASHMAP_INTO: &str = r#"
use std::collections::HashMap;
fn main() {
    let m: HashMap<&str, u32> = [("x", 5u32)].into();
    println!("len {}", m.len());
}
"#;

#[test]
fn hash_map_from_array_via_into() {
    assert_both("hashmap-into", HASHMAP_INTO, 0, "len 1\n", "");
}

const BTREEMAP_PAIRS: &str = r#"
use std::collections::BTreeMap;
fn main() {
    let m = BTreeMap::from([("a", 1i32), ("b", 2i32)]);
    println!("len {}", m.len());
    println!("a {:?}", m.get("a"));
}
"#;

#[test]
fn btree_map_from_array_pairs() {
    assert_both("btreemap-pairs", BTREEMAP_PAIRS, 0, "len 2\na Some(1)\n", "");
}

const HASHSET_ITEMS: &str = r#"
use std::collections::HashSet;
fn main() {
    let s = HashSet::from([3i32, 1, 3]);
    println!("len {}", s.len());
    println!("has1 {}", s.contains(&1));
}
"#;

#[test]
fn hash_set_from_array_items() {
    assert_both("hashset-items", HASHSET_ITEMS, 0, "len 2\nhas1 true\n", "");
}

const BTREESET_ITEMS: &str = r#"
use std::collections::BTreeSet;
fn main() {
    let s = BTreeSet::from([3i32, 1, 3]);
    println!("len {}", s.len());
    println!("has1 {}", s.contains(&1));
}
"#;

#[test]
fn btree_set_from_array_items() {
    assert_both("btreeset-items", BTREESET_ITEMS, 0, "len 2\nhas1 true\n", "");
}

const BINARYHEAP_ITEMS: &str = r#"
use std::collections::BinaryHeap;
fn main() {
    let h = BinaryHeap::from([3i32, 1, 4]);
    println!("len {}", h.len());
    println!("peek {:?}", h.peek());
}
"#;

#[test]
fn binary_heap_from_array_items() {
    assert_both("binaryheap-items", BINARYHEAP_ITEMS, 0, "len 3\npeek Some(4)\n", "");
}

const LINKEDLIST_ITEMS: &str = r#"
use std::collections::LinkedList;
fn main() {
    let l = LinkedList::from([3i32, 1, 4]);
    println!("len {}", l.len());
    println!("front {:?}", l.front());
}
"#;

#[test]
fn linked_list_from_array_items() {
    assert_both("linkedlist-items", LINKEDLIST_ITEMS, 0, "len 3\nfront Some(3)\n", "");
}

/// The two array constructions the model's dispatch
/// itself serves: the judgement does not name them, so
/// their modelled conversions keep serving the call.
const VEC_ITEMS: &str = r#"
fn main() {
    let v = Vec::from([3i32, 1, 4]);
    println!("len {}", v.len());
    println!("v1 {}", v[1]);
}
"#;

#[test]
fn vec_from_array_keeps_the_model() {
    assert_both("vec-items", VEC_ITEMS, 0, "len 3\nv1 1\n", "");
}

const VECDEQUE_ITEMS: &str = r#"
use std::collections::VecDeque;
fn main() {
    let d = VecDeque::from([3i32, 1, 4]);
    println!("len {}", d.len());
    println!("front {:?}", d.front());
}
"#;

#[test]
fn vec_deque_from_array_keeps_the_model() {
    assert_both("vecdeque-items", VECDEQUE_ITEMS, 0, "len 3\nfront Some(3)\n", "");
}
