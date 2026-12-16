//! An index step over a one-element modelled `Vec` whose
//! element is a tuple, read through a handle whose
//! allocation carries no recorded type (the `Arc` fixture
//! below is the measured shape; the `Box` and two-element
//! fixtures are controls that reach the same reads through
//! paths that carry their evidence).
//!
//! A modelled vector is the aggregate of its elements, so a
//! vector holding exactly one pair is a one-field aggregate
//! whose only field is a tuple -- the same shape as a struct
//! whose only field is an array, which the projection walks
//! read through the single-array-field pun (see
//! `project_value_ev`). The declared type decides the
//! collision where evidence exists; a handle-held allocation
//! records no type, so the walk over it has none, and the pun
//! descended into the pair: the index selected the pair's
//! first component instead of the pair, and the following
//! field step read past that component's only field --
//! reported as a read of an uninitialised place. The measured
//! case is regex-automata's `GroupInfoInner::group_len`
//! reading `slot_ranges` (a `Vec<(SmallIndex, SmallIndex)>`
//! holding one pair) through the `Arc<GroupInfoInner>` its
//! `GroupInfo` wraps, in `SmallIndex::as_usize`.
//!
//! The walk now judges the collision by the rest of the
//! projection when no type evidence exists: it completes the
//! walk under the pun reading, and when that completion
//! fails with a shape error (an uninitialised read or a type
//! mismatch, never a guest panic) it completes it under the
//! element reading instead. These fixtures run end to end
//! through `sparagmos-driver run` and pin the exact stdout.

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
        .arg("--edition")
        .arg("2021")
        .env_remove("SPARAGMOS_MIR_SYSROOT")
        .output()
        .expect("failed to run sparagmos-driver")
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-handle-vec-pair-index-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

fn run_ok(tag: &str, src: &str, expected_stdout: &str) {
    let dir = temp_dir(tag);
    let src = fixture(&dir, "prog.rs", src);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "program must run to completion; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected_stdout,
        "stdout must match the native run"
    );
}

const ARC_ONE_PAIR_SRC: &str = r#"
use std::sync::Arc;

struct Inner {
    ranges: Vec<(u32, u32)>,
    other: u32,
}

fn second(inner: &Inner) -> u32 {
    inner.ranges[0].1 - inner.ranges[0].0
}

fn main() {
    let a = Arc::new(Inner {
        ranges: vec![(2, 5)],
        other: 9,
    });
    println!("second {}", a.ranges[0].1);
    println!("first {}", a.ranges[0].0);
    println!("other {}", a.other);
    println!("diff {}", second(&a));
}
"#;

#[test]
fn run_mode_arc_one_element_vec_of_pairs_field_reads() {
    run_ok(
        "arc-one-pair",
        ARC_ONE_PAIR_SRC,
        "second 5\nfirst 2\nother 9\ndiff 3\n",
    );
}

const BOX_ONE_PAIR_SRC: &str = r#"
struct Inner {
    ranges: Vec<(u32, u32)>,
    other: u32,
}

fn main() {
    let b = Box::new(Inner {
        ranges: vec![(5, 7)],
        other: 3,
    });
    println!("boxsecond {}", b.ranges[0].1);
    println!("boxfirst {}", b.ranges[0].0);
    println!("boxother {}", b.other);
}
"#;

#[test]
fn run_mode_box_one_element_vec_of_pairs_field_reads() {
    run_ok(
        "box-one-pair",
        BOX_ONE_PAIR_SRC,
        "boxsecond 7\nboxfirst 5\nboxother 3\n",
    );
}

const ARC_TWO_PAIRS_SRC: &str = r#"
use std::sync::Arc;

struct Inner {
    ranges: Vec<(u32, u32)>,
}

fn main() {
    // Control: with two elements the aggregate has two
    // fields, the collision's shape never forms, and the
    // same reads take the ordinary element path.
    let a = Arc::new(Inner {
        ranges: vec![(1, 2), (3, 4)],
    });
    println!("p0 {} {}", a.ranges[0].0, a.ranges[0].1);
    println!("p1 {} {}", a.ranges[1].0, a.ranges[1].1);
}
"#;

#[test]
fn run_mode_arc_two_element_vec_of_pairs_field_reads() {
    run_ok("arc-two-pairs", ARC_TWO_PAIRS_SRC, "p0 1 2\np1 3 4\n");
}
