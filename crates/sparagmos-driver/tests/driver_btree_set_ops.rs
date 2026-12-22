//! Borrowed B-tree iteration from inside collected std
//! bodies, in the default configuration: rustc inlines the
//! iterator constructors and the set -> keys -> map
//! forwarding inside std's generic bodies, so a collected
//! body such as `BTreeSet::is_subset` builds the map
//! iterator in the real layout (a `LazyLeafRange` over the
//! tree's node storage plus the remaining length) and calls
//! the step on it directly, while a call from guest code is
//! served by the modelled constructor, whose state is the
//! element snapshot. The modelled step serves the snapshot
//! layout only, so the two producers disagreed on the
//! state's representation and the step stopped with a
//! slice-iterator state mismatch. The step now converts
//! the real layout (and the forwarding wrappers around a
//! modelled snapshot) to the snapshot over the same
//! remaining sequence at the step boundary.
//!
//! The set-operation iterators (`Difference` and its
//! siblings) are the other half of the family: their steps
//! compose the inner iterator's step and set membership,
//! which the modelled state machine does not serve, so
//! their `next` bodies are collected and preferred (the
//! body-served collection-iterator family). Their
//! `size_hint` bodies are carved back out of that rule:
//! the bodies read the inner iterators' lengths through
//! the wrapper fields, which is only faithful while the
//! inner states keep the real layout, so the builtin's
//! `(0, None)` answer serves those calls.
//!
//! The guests are plain single-file programs in the
//! default configuration: the set operations run in
//! collected std bodies over sets the modelled
//! constructors built, which is the shape the run-make
//! record `tests/run-make/extern-fn-reachable` reaches
//! through its stage-3 program.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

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
        "sparagmos-driver-btree-set-ops-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

fn run_driver(src: &Path) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to run sparagmos-driver");
    drop(child.stdin.take());
    child.wait_with_output().expect("failed to run sparagmos-driver")
}

/// Run `src` in the default configuration and require the
/// exact exit code and stdout.
fn assert_run(tag: &str, src: &str, stdout: &str) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest);
    assert_eq!(
        out.status.code(),
        Some(0),
        "guest {tag} exited wrong: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        stdout,
        "guest {tag} printed the wrong stdout"
    );
}

const SUBSET_GUEST: &str = r#"use std::collections::BTreeSet;
fn main() {
    let expected: BTreeSet<&str> = BTreeSet::from(["fun1", "fun2", "fun3"]);
    let found: BTreeSet<&str> = BTreeSet::from(["fun1", "fun3", "fun4"]);
    println!("sup={}", found.is_superset(&expected));
    println!("sub={}", expected.is_subset(&found));
    println!("sup2={}", expected.is_superset(&found));
    let full: BTreeSet<&str> = BTreeSet::from(["fun1", "fun2", "fun3", "fun4"]);
    println!("sub2={}", expected.is_subset(&full));
    println!("disjoint={}", expected.is_disjoint(&found));
}
"#;

#[test]
fn subset_superset_from_collected_bodies() {
    assert_run(
        "subset",
        SUBSET_GUEST,
        "sup=false\nsub=false\nsup2=false\nsub2=true\ndisjoint=false\n",
    );
}

const DIFFERENCE_GUEST: &str = r#"use std::collections::BTreeSet;
fn main() {
    let expected: BTreeSet<&str> = BTreeSet::from(["fun1", "fun2", "fun3"]);
    let found: BTreeSet<&str> = BTreeSet::from(["fun1", "fun3", "fun4"]);
    let diff: Vec<&str> = expected.difference(&found).copied().collect();
    println!("diff={diff:?}");
    let back: Vec<&str> = found.difference(&expected).copied().collect();
    println!("back={back:?}");
    let mut it = expected.difference(&found);
    println!("hint={:?}", it.size_hint());
    println!("first={:?}", it.next());
}
"#;

#[test]
fn difference_collect_and_step() {
    assert_run(
        "difference",
        DIFFERENCE_GUEST,
        "diff=[\"fun2\"]\nback=[\"fun4\"]\nhint=(0, None)\nfirst=Some(\"fun2\")\n",
    );
}

const DIFFERENCE_SEARCH_GUEST: &str = r#"use std::collections::BTreeSet;
fn main() {
    // A self set far smaller than the other set takes the
    // search arm of `difference` (membership per element).
    let other: BTreeSet<String> = (1..=17).map(|i| format!("a{i}")).collect();
    let present: BTreeSet<String> = BTreeSet::from(["a5".to_string()]);
    let absent: BTreeSet<String> = BTreeSet::from(["a0".to_string()]);
    let d1: Vec<&String> = present.difference(&other).collect();
    println!("present={d1:?}");
    let d2: Vec<&String> = absent.difference(&other).collect();
    println!("absent={d2:?}");
}
"#;

#[test]
fn difference_search_arm() {
    assert_run(
        "difference-search",
        DIFFERENCE_SEARCH_GUEST,
        "present=[]\nabsent=[\"a0\"]\n",
    );
}

const SET_OPS_GUEST: &str = r#"use std::collections::BTreeSet;
fn main() {
    let a: BTreeSet<&str> = BTreeSet::from(["a", "b", "c"]);
    let b: BTreeSet<&str> = BTreeSet::from(["b", "c", "d"]);
    let inter: Vec<&str> = a.intersection(&b).copied().collect();
    println!("inter={inter:?}");
    let uni: Vec<&str> = a.union(&b).copied().collect();
    println!("union={uni:?}");
    let sym: Vec<&str> = a.symmetric_difference(&b).copied().collect();
    println!("sym={sym:?}");
}
"#;

#[test]
fn intersection_union_symmetric_difference() {
    assert_run(
        "set-ops",
        SET_OPS_GUEST,
        "inter=[\"b\", \"c\"]\nunion=[\"a\", \"b\", \"c\", \"d\"]\nsym=[\"a\", \"d\"]\n",
    );
}

const BIG_TREE_GUEST: &str = r#"use std::collections::BTreeSet;
fn main() {
    // Forty elements: several leaves under internal nodes,
    // so the range walk crosses node boundaries.
    let full: BTreeSet<i32> = (0..40).collect();
    let part: BTreeSet<i32> = (10..20).collect();
    println!("sub={}", part.is_subset(&full));
    println!("sup={}", full.is_superset(&part));
    let diff: Vec<i32> = full.difference(&part).copied().collect();
    println!("diff_len={}", diff.len());
    println!("diff_sum={}", diff.iter().sum::<i32>());
    let inter: Vec<i32> = full.intersection(&part).copied().collect();
    println!("inter_sum={}", inter.iter().sum::<i32>());
}
"#;

#[test]
fn big_tree_set_operations() {
    assert_run(
        "big-tree",
        BIG_TREE_GUEST,
        "sub=true\nsup=true\ndiff_len=30\ndiff_sum=635\ninter_sum=145\n",
    );
}
