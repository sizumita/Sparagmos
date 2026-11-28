//! "One-past-the-end offset of a constant byte string"
//! denomination tests: build small fixture programs in a
//! temp dir, execute them with `sparagmos-driver run`, and
//! check the exit-code contract (0 = normal termination,
//! 101 = guest panic, 2 = could not convert/execute, with
//! the reason on stderr).
//!
//! An empty `HashMap` / `HashSet` iterates over hashbrown's
//! empty raw table, whose control bytes are a 16-byte
//! constant byte string. Forming the iterator's end pointer
//! offsets a pointer to that constant by its full length —
//! the one-past-the-end position, which has no element value
//! to denote. Before the fix the offset stopped with
//! "pointer offset: offset past the end of a byte string";
//! the position is now kept as an index projection on the
//! constant itself and the iteration runs to completion.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Fixture directories this test process created under the
/// system temp directory, removed when the process exits.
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

fn run_driver(src: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .output()
        .expect("failed to run sparagmos-driver")
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-byte-string-past-end-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

fn run_ok(tag: &str, name: &str, src: &str) -> String {
    let dir = temp_dir(tag);
    let path = fixture(&dir, name, src);
    let out = run_driver(&path);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "fixture must run to completion; stderr={stderr}"
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Iterating an empty `HashMap` in every direction forms
/// the end pointer one past hashbrown's empty control-byte
/// string; every count is zero.
#[test]
fn empty_hash_map_iterates() {
    let stdout = run_ok(
        "empty-hash-map",
        "empty_hash_map.rs",
        r#"use std::collections::HashMap;

fn main() {
    let m: HashMap<usize, usize> = HashMap::new();
    println!(
        "iter={} keys={} values={} into={}",
        m.iter().count(),
        m.keys().count(),
        m.values().count(),
        m.into_iter().count()
    );
}
"#,
    );
    assert_eq!(stdout, "iter=0 keys=0 values=0 into=0\n");
}

/// The same empty-table shape through `HashSet`.
#[test]
fn empty_hash_set_iterates() {
    let stdout = run_ok(
        "empty-hash-set",
        "empty_hash_set.rs",
        r#"use std::collections::HashSet;

fn main() {
    let s: HashSet<usize> = HashSet::new();
    println!(
        "iter={} into={}",
        s.iter().count(),
        s.into_iter().count()
    );
}
"#,
    );
    assert_eq!(stdout, "iter=0 into=0\n");
}

/// A populated map still iterates its real elements: the
/// in-bounds offsets over the table's storage are unchanged.
#[test]
fn populated_hash_map_still_iterates() {
    let stdout = run_ok(
        "populated-hash-map",
        "populated_hash_map.rs",
        r#"use std::collections::HashMap;

fn main() {
    let mut m: HashMap<usize, usize> = HashMap::new();
    m.insert(3, 30);
    m.insert(4, 40);
    let sum: usize = m.values().sum();
    println!("sum={sum}");
}
"#,
    );
    assert_eq!(stdout, "sum=70\n");
}
