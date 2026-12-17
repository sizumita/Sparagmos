//! `Iterator::size_hint` answers for the adapters the
//! builtin model serves, and the `Vec` growth shapes that
//! consume them.
//!
//! The interpreter claims `Iterator::size_hint` as a
//! builtin and answers from the receiver's modelled state.
//! Adapter kinds it did not enumerate fell back to the
//! trait default `(0, None)`. That answer is contract-valid
//! as a hint, but std's `TrustedLen` consumers read the
//! upper bound as exact: `Vec::extend_trusted` (alloc's
//! `extend_trusted` in `vec/mod.rs`) panics with
//! `capacity overflow` when the upper bound is `None`. The
//! run-make recipes for `rust-lld`,
//! `rust-lld-x86_64-unknown-linux-gnu` and
//! `rust-lld-custom-target` died on exactly that panic
//! inside `run_make_support`'s regex execution — a guest
//! `Once<regex_syntax::hir::ClassUnicodeRange>` reached the
//! fallback — and `codegen-options-parsing` and
//! `print-target-cpus-native` stopped at the same line.
//! The model now serves `Once`/`OnceWith`, `Repeat`,
//! `RepeatN`, `Fuse`, `Inspect`, `StepBy`, `Peekable`,
//! `Cycle`, and the `(0, inner upper)` family
//! (`MapWhile`/`SkipWhile`/`Scan`, plus `TakeWhile` before
//! its flag trips) with std's own formulas, reading the
//! modelled state the step machine keeps; an unreadable
//! shape keeps the trait default rather than failing the
//! call. `Successors` keeps the default by design: it is
//! not `TrustedLen`, and its override only refines the
//! lower bound.
//!
//! The first guest prints the hint pair for every adapter
//! kind the model serves; the expected text is the native
//! run of the same program, so the test fails on any
//! answer that drifts from std's. The second guest runs
//! the growth shapes themselves through generic wrappers
//! (the library-code shape) and asserts the contents. The
//! size-hint model is shared, so the hints are native-exact
//! in both configurations; the MIR configuration runs when
//! `SPARAGMOS_MIR_SYSROOT` names a sysroot or the release
//! MIR sysroot is present on the host, and is skipped
//! otherwise.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

static NEXT_ID: AtomicU32 = AtomicU32::new(0);

fn fixture_dir(tag: &str) -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-size-hint-{}-{tag}-{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create fixture directory");
    dir
}

struct Output {
    status: std::process::ExitStatus,
    stdout: String,
    stderr: String,
}

fn run_driver(args: &[&str]) -> Output {
    let driver = env!("CARGO_BIN_EXE_sparagmos-driver");
    let out = Command::new(driver)
        .args(args)
        .output()
        .expect("run sparagmos-driver");
    Output {
        status: out.status,
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn assert_run(args: &[&str], source: &Path, expected_stdout: &str, label: &str) {
    let out = run_driver(args);
    assert!(
        out.status.success(),
        "{label}: driver run failed\nsource: {}\nstdout:\n{}\nstderr:\n{}",
        source.display(),
        out.stdout,
        out.stderr
    );
    assert_eq!(
        out.stdout.trim_end(),
        expected_stdout.trim_end(),
        "{label}: guest stdout differs"
    );
}

/// The configurations a guest runs under: always the
/// default configuration, plus the MIR-sysroot
/// configuration when one is available.
fn configs() -> Vec<(&'static str, Option<String>)> {
    let mut configs = vec![("default", None)];
    if let Ok(sysroot) = std::env::var("SPARAGMOS_MIR_SYSROOT") {
        if !sysroot.is_empty() {
            configs.push(("mir", Some(sysroot)));
            return configs;
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let candidate = Path::new(&home).join("sysroot-mir-1.100.0-rel");
        if candidate.is_dir() {
            configs.push(("mir", Some(candidate.to_string_lossy().into_owned())));
        }
    }
    configs
}

fn assert_configs(source: &Path, expected_stdout: &str) {
    for (label, sysroot) in configs() {
        let source_arg = source.to_string_lossy().into_owned();
        let mut args: Vec<&str> = vec!["run", &source_arg, "--edition", "2021"];
        if let Some(sysroot) = &sysroot {
            args.push("--mir-sysroot");
            args.push(sysroot);
        }
        assert_run(&args, source, expected_stdout, label);
    }
}

const HINTS_GUEST: &str = r#"
use std::iter::Iterator;

fn show(name: &str, lo: usize, hi: Option<usize>) {
    println!("{}: low={} high={:?}", name, lo, hi);
}

fn main() {
    let v: Vec<i32> = vec![10, 20, 30, 40];
    let s: &[i32] = &[1, 2, 3];

    let (lo, hi) = (0..10i32).size_hint();
    show("range", lo, hi);
    let (lo, hi) = (0..=10i32).size_hint();
    show("range-incl", lo, hi);
    let (lo, hi) = v.clone().into_iter().size_hint();
    show("vec-intoiter", lo, hi);
    let (lo, hi) = s.iter().size_hint();
    show("slice-iter", lo, hi);
    let (lo, hi) = s.iter().copied().size_hint();
    show("slice-copied", lo, hi);
    let (lo, hi) = s.iter().cloned().size_hint();
    show("slice-cloned", lo, hi);
    let (lo, hi) = s.iter().map(|x| x + 1).size_hint();
    show("map", lo, hi);
    let (lo, hi) = s.iter().enumerate().size_hint();
    show("enumerate", lo, hi);
    let (lo, hi) = s.iter().zip(v.iter()).size_hint();
    show("zip", lo, hi);
    let (lo, hi) = s.iter().chain(v.iter()).size_hint();
    show("chain", lo, hi);
    let (lo, hi) = v.iter().skip(2).size_hint();
    show("skip", lo, hi);
    let (lo, hi) = v.iter().take(2).size_hint();
    show("take", lo, hi);
    let (lo, hi) = (0..10i32).step_by(3).size_hint();
    show("stepby", lo, hi);
    let (lo, hi) = std::iter::repeat_n(7i32, 5).size_hint();
    show("repeatn", lo, hi);
    let (lo, hi) = std::iter::once(42i32).size_hint();
    show("once", lo, hi);
    let (lo, hi) = std::iter::empty::<i32>().size_hint();
    show("empty", lo, hi);
    let (lo, hi) = "hello".bytes().size_hint();
    show("bytes", lo, hi);
    let (lo, hi) = [1i32, 2, 3].into_iter().size_hint();
    show("array-intoiter", lo, hi);
    let (lo, hi) = s.iter().rev().size_hint();
    show("rev", lo, hi);
    let (lo, hi) = s.iter().copied().fuse().size_hint();
    show("fuse", lo, hi);
    let (lo, hi) = s.iter().copied().inspect(|_| {}).size_hint();
    show("inspect", lo, hi);
    let (lo, hi) = s.iter().copied().map(|x| x * 2).chain([8i32].iter().copied()).size_hint();
    show("copied-map-chain", lo, hi);
    let (lo, hi) = s.iter().copied().peekable().size_hint();
    show("peekable", lo, hi);
    let (lo, hi) = s.iter().copied().cycle().size_hint();
    show("cycle", lo, hi);
    let (lo, hi) = s.iter().copied().map_while(|x| Some(x)).size_hint();
    show("mapwhile", lo, hi);
    let (lo, hi) = std::iter::repeat(3i32).size_hint();
    show("repeat", lo, hi);
    let (lo, hi) = std::iter::once_with(|| 5i32).size_hint();
    show("once-with", lo, hi);
    let (lo, hi) = std::iter::from_fn(|| -> Option<i32> { None }).size_hint();
    show("from-fn", lo, hi);
    let (lo, hi) = s.iter().copied().take_while(|_| true).size_hint();
    show("takewhile", lo, hi);
    let (lo, hi) = s.iter().copied().skip_while(|_| false).size_hint();
    show("skipwhile", lo, hi);
    let (lo, hi) = s.iter().copied().scan(0i32, |st, x| { *st += x; Some(*st) }).size_hint();
    show("scan", lo, hi);
}
"#;

const HINTS_EXPECTED: &str = "\
range: low=10 high=Some(10)
range-incl: low=11 high=Some(11)
vec-intoiter: low=4 high=Some(4)
slice-iter: low=3 high=Some(3)
slice-copied: low=3 high=Some(3)
slice-cloned: low=3 high=Some(3)
map: low=3 high=Some(3)
enumerate: low=3 high=Some(3)
zip: low=3 high=Some(3)
chain: low=7 high=Some(7)
skip: low=2 high=Some(2)
take: low=2 high=Some(2)
stepby: low=4 high=Some(4)
repeatn: low=5 high=Some(5)
once: low=1 high=Some(1)
empty: low=0 high=Some(0)
bytes: low=5 high=Some(5)
array-intoiter: low=3 high=Some(3)
rev: low=3 high=Some(3)
fuse: low=3 high=Some(3)
inspect: low=3 high=Some(3)
copied-map-chain: low=4 high=Some(4)
peekable: low=3 high=Some(3)
cycle: low=18446744073709551615 high=None
mapwhile: low=0 high=Some(3)
repeat: low=18446744073709551615 high=None
once-with: low=1 high=Some(1)
from-fn: low=0 high=None
takewhile: low=0 high=Some(3)
skipwhile: low=0 high=Some(3)
scan: low=0 high=Some(3)";

const EXTEND_GUEST: &str = r#"
fn ext<I: Iterator<Item = i32>>(v: &mut Vec<i32>, i: I) {
    v.extend(i);
}

fn coll<I: Iterator<Item = i32>>(i: I) -> Vec<i32> {
    i.collect()
}

fn main() {
    // The record shape: a class-range vector grown from a
    // single `once` producer inside generic library code.
    let mut v = vec![1i32];
    ext(&mut v, std::iter::once(2));
    assert_eq!(v, [1, 2]);
    let w = coll(std::iter::once(7i32));
    assert_eq!(w, [7]);
    // The DFA table fill: `repeat` under `take`.
    let mut t: Vec<i32> = Vec::new();
    ext(&mut t, std::iter::repeat(9i32).take(4));
    assert_eq!(t, [9, 9, 9, 9]);
    let r = coll(std::iter::repeat(4i32).take(3));
    assert_eq!(r, [4, 4, 4]);
    // Stepped and counted producers.
    let mut u: Vec<i32> = Vec::new();
    ext(&mut u, (0..10i32).step_by(3));
    assert_eq!(u, [0, 3, 6, 9]);
    println!("trusted-len extend shapes ok");
}
"#;

#[test]
fn size_hint_pairs_match_std_for_modelled_adapters() {
    let dir = fixture_dir("hints");
    let source = dir.join("hints.rs");
    fs::write(&source, HINTS_GUEST).expect("write hints guest");
    assert_configs(&source, HINTS_EXPECTED);
}

#[test]
fn trusted_len_extend_shapes_do_not_overflow() {
    let dir = fixture_dir("extend");
    let source = dir.join("extend.rs");
    fs::write(&source, EXTEND_GUEST).expect("write extend guest");
    assert_configs(&source, "trusted-len extend shapes ok");
}
