//! `IntoIterator::into_iter` and `Iterator::next` for the
//! core iterators the modelled state machine does not
//! serve: the closure-state sources (`FromFn`,
//! `Successors`, `OnceWith`) and the adapters with no
//! modelled step (`RepeatN`, `Fuse`, `Inspect`, `Cycle`,
//! `MapWhile`, `Scan`, `TakeWhile`).
//!
//! The interpreter claims `IntoIterator::into_iter` as a
//! builtin and answers from an enumeration of the types
//! whose conversion it performs; these types were absent,
//! so the call stopped with `IntoIterator::into_iter for
//! std::iter::FromFn<...> is not runtime-supported` -- the
//! stop that ended the run-make recipe for
//! `codegen-options-parsing` inside aho-corasick's NFA
//! walk, and any guest's `for` loop over the sibling
//! shapes. Their `into_iter` is core's blanket identity,
//! so the model now returns the value unchanged, and the
//! driver's demand pass collects their `next` bodies
//! (`body_stepped_iterator_ty`): the modelled machine's
//! unclaimed-tag fallback steps them through those bodies,
//! and a direct `next` call runs the body as well.
//!
//! The first guest consumes a `FromFn` through a `for`
//! loop, an explicit `into_iter`, a generic
//! `IntoIterator` consumer and a `collect`. The second
//! runs the sibling family. The third is a control whose
//! shapes already worked. Expected text is the native run
//! of the same programs. Guests run in the default
//! configuration and, when a MIR sysroot is available, in
//! the MIR configuration as well.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

static NEXT_ID: AtomicU32 = AtomicU32::new(0);

fn fixture_dir(tag: &str) -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-fromfn-{}-{tag}-{id}",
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

fn write_guest(tag: &str, source: &str) -> PathBuf {
    let dir = fixture_dir(tag);
    let path = dir.join("guest.rs");
    fs::write(&path, source).expect("write guest source");
    path
}

const FROM_FN_GUEST: &str = r#"
fn consume<I: IntoIterator<Item = i32>>(it: I) -> i32 {
    it.into_iter().sum()
}

fn main() {
    let mut n = 0i32;
    let it = std::iter::from_fn(move || {
        n += 1;
        if n <= 3 { Some(n * 10) } else { None }
    });
    let mut sum = 0;
    for x in it {
        sum += x;
    }
    println!("sum={}", sum);

    let mut m = 100i32;
    let total = consume(std::iter::from_fn(move || {
        m += 1;
        if m <= 103 { Some(m) } else { None }
    }));
    println!("total={}", total);

    let v: Vec<i32> = std::iter::from_fn({
        let mut k = 0;
        move || {
            k += 1;
            if k <= 4 { Some(k) } else { None }
        }
    })
    .collect();
    println!("v={:?}", v);

    let mut count = 0;
    let mut step = std::iter::from_fn(move || {
        count += 1;
        if count <= 2 { Some(count) } else { None }
    })
    .into_iter();
    println!("first={:?}", step.next());
    println!("second={:?}", step.next());
    println!("third={:?}", step.next());
}
"#;

const FROM_FN_EXPECTED: &str = "\
sum=60
total=306
v=[1, 2, 3, 4]
first=Some(1)
second=Some(2)
third=None";

const SIBLINGS_GUEST: &str = r#"
fn main() {
    let mut s = 0;
    for x in std::iter::repeat_n(5i32, 3) {
        s += x;
    }
    println!("repeatn={}", s);

    let mut t = 0;
    for x in [1i32, 2, 3].iter().copied().fuse() {
        t += x;
    }
    println!("fuse={}", t);

    let mut u = 0;
    for x in [4i32, 5].iter().copied().inspect(|_| {}) {
        u += x;
    }
    println!("inspect={}", u);

    let mut w = 0;
    for x in std::iter::once_with(|| 7i32) {
        w += x;
    }
    println!("oncewith={}", w);

    let mut c = 0;
    for x in [1i32, 2].iter().copied().cycle().take(5) {
        c += x;
    }
    println!("cycle-take={}", c);

    let it = [1i32, 2].iter().copied().cycle();
    let mut d = 0;
    for x in it.into_iter().take(5) {
        d += x;
    }
    println!("cycle-direct={}", d);

    let v: Vec<i32> = std::iter::successors(Some(1i32), |x| {
        if *x < 8 { Some(x * 2) } else { None }
    })
    .collect();
    println!("successors={:?}", v);

    let mut mw = 0;
    for x in [1i32, 2, 9, 4]
        .iter()
        .copied()
        .map_while(|x| if x < 5 { Some(x * 10) } else { None })
    {
        mw += x;
    }
    println!("mapwhile={}", mw);

    let sc: Vec<i32> = [1i32, 2, 3]
        .iter()
        .copied()
        .scan(0i32, |st, x| {
            *st += x;
            Some(*st)
        })
        .collect();
    println!("scan={:?}", sc);

    let mut tw = 0;
    for x in [2i32, 4, 9, 6].iter().copied().take_while(|x| *x < 8) {
        tw += x;
    }
    println!("takewhile={}", tw);
}
"#;

const SIBLINGS_EXPECTED: &str = "\
repeatn=15
fuse=6
inspect=9
oncewith=7
cycle-take=7
cycle-direct=7
successors=[1, 2, 4, 8]
mapwhile=30
scan=[1, 3, 6]
takewhile=6";

const CONTROL_GUEST: &str = r#"
fn main() {
    let mut s = 0;
    for x in [1i32, 2, 3].iter().copied().map(|x| x * 2) {
        s += x;
    }
    println!("control-map={}", s);

    let mut t = 0;
    for x in [1i32, 2, 3].iter().copied() {
        t += x;
    }
    println!("control-copied={}", t);
}
"#;

const CONTROL_EXPECTED: &str = "\
control-map=12
control-copied=6";

#[test]
fn from_fn_into_iter_and_next() {
    let source = write_guest("fromfn", FROM_FN_GUEST);
    assert_configs(&source, FROM_FN_EXPECTED);
}

#[test]
fn body_stepped_sibling_iterators() {
    let source = write_guest("siblings", SIBLINGS_GUEST);
    assert_configs(&source, SIBLINGS_EXPECTED);
}

#[test]
fn modelled_adapter_control() {
    let source = write_guest("control", CONTROL_GUEST);
    assert_configs(&source, CONTROL_EXPECTED);
}
