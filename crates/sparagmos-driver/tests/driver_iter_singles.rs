//! Two modelled-iterator entries that had no arm, each
//! the recorded first stop of an official run-make
//! record:
//!
//! - `IntoIterator::into_iter` for
//!   `std::result::Result<T, E>` stopped with
//!   `IntoIterator::into_iter for
//!   std::result::Result<std::fs::DirEntry,
//!   std::io::Error> is not runtime-supported` -- the
//!   stop that ended `mir-opt-bisect-limit`, whose
//!   recipe flattens a `read_dir` iterator (each item
//!   is a `Result`). The conversion is now modelled
//!   beside `Option`'s: an `Ok` yields its payload
//!   once, an `Err` yields nothing, and the state is
//!   the same owned [items, next index] pair, so the
//!   front/back steps, the consumers and the drop
//!   plan serve it unchanged.
//! - `Iterator::next` for `std::str::Split<char>`
//!   over a haystack the guest holds as a sub-slice
//!   (the value `strip_prefix` / `strip_suffix` / a
//!   range index leaves behind) stopped with
//!   `Iterator::next for std::str::Split<char> is not
//!   runtime-supported` -- the stop that ended
//!   `sysroot-crates-are-unstable`, whose recipe
//!   splits a stripped file stem. The searcher-state
//!   decoders required the haystack (and needle) to
//!   be a whole string value; they now resolve a
//!   sub-slice window to its text first, the same
//!   resolution the slice readers already perform,
//!   and every split/matches flavour sharing the
//!   decoders inherits it.
//!
//! One parity note: a direct `collect` over the
//! one-shot iterator in the MIR configuration hits
//! the modelled consumer's reading of the real
//! nested layout (`option::IntoIter` over
//! `array::IntoIter`) -- `Option`'s iterator fails
//! there identically, so the shape predates this
//! entry and stays with the consumer machinery; the
//! guests collect through `flatten`, which serves
//! both configurations.
//!
//! Named remainders the guests deliberately avoid:
//! stepping a `Flatten` over a `std::fs::ReadDir`
//! outer iterator in place (a direct `next` call, a
//! `for` loop, a `map` composition) still declines
//! in the place-based flatten step -- the consumer
//! entries (`count`, `any`) the record uses step the
//! value-level machine and pass; and Display
//! formatting of a sub-sliced `str` itself is the
//! formatting machinery's own decline, not the
//! split step's.
//!
//! Expected text is the native run of the same
//! programs. Guests run in the default configuration
//! and, when a MIR sysroot is available, in the MIR
//! configuration as well.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

static NEXT_ID: AtomicU32 = AtomicU32::new(0);

fn fixture_dir(tag: &str) -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-iter-singles-{}-{tag}-{id}",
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

const RESULT_GUEST: &str = r#"
fn consume<I: IntoIterator<Item = i32>>(it: I) -> i32 {
    it.into_iter().sum()
}

fn main() {
    let ok: Result<i32, String> = Ok(41);
    let mut it = ok.into_iter();
    println!("first={:?}", it.next());
    println!("second={:?}", it.next());

    let err: Result<i32, String> = Err("boom".to_string());
    println!("err={:?}", err.into_iter().next());

    let mut sum = 0;
    for x in Ok::<i32, String>(7) {
        sum += x;
    }
    println!("for={sum}");
    println!("generic={}", consume(Ok::<i32, String>(5)));
    println!("generic-err={}", consume(Err::<i32, String>("e".to_string())));

    let v: Vec<i32> = vec![Ok(1), Err("e".to_string()), Ok(3)]
        .into_iter()
        .flatten()
        .collect();
    println!("flat={v:?}");
    let w: Vec<i32> = vec![Ok::<i32, String>(2), Ok(4)]
        .into_iter()
        .flatten()
        .collect();
    println!("flat2={w:?}");

    let mut back = Ok::<i32, String>(9).into_iter();
    println!("back={:?}", back.next_back());
    println!("back2={:?}", back.next_back());
}
"#;

const RESULT_EXPECTED: &str = "\
first=Some(41)
second=None
err=None
for=7
generic=5
generic-err=0
flat=[1, 3]
flat2=[2, 4]
back=Some(9)
back2=None";

const READ_DIR_GUEST: &str = r#"
fn main() {
    let dir = std::env::temp_dir().join("sparagmos-iter-singles-readdir");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), b"a").unwrap();
    std::fs::write(dir.join("b.Inline.rs"), b"b").unwrap();
    std::fs::write(dir.join("c.txt"), b"c").unwrap();

    let n = std::fs::read_dir(&dir).unwrap().flatten().count();
    println!("count={n}");

    let any = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .any(|entry| entry.file_name().to_string_lossy().contains(".Inline."));
    println!("any={any}");

    let none = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .any(|entry| entry.file_name().to_string_lossy().contains(".Missing."));
    println!("none={none}");

    let _ = std::fs::remove_dir_all(&dir);
}
"#;

const READ_DIR_EXPECTED: &str = "\
count=3
any=true
none=false";

const SPLIT_WINDOW_GUEST: &str = r#"
fn main() {
    // The record shape: a file name stripped to its
    // stem, then split on a char.
    let stem = "libstd-abc123.rlib"
        .strip_prefix("lib")
        .unwrap()
        .strip_suffix(".rlib")
        .unwrap();
    println!("stem-len={}", stem.len());
    println!("first={}", stem.split('-').next().unwrap());
    let parts: Vec<&str> = stem.split('-').collect();
    println!("parts={parts:?}");

    // A range-sliced haystack through the split
    // flavours.
    let sub = &"xxalpha,beta,gamma"[2..];
    let v: Vec<&str> = sub.split(',').collect();
    println!("sub={v:?}");
    println!("last={}", sub.rsplit(',').next().unwrap());
    let n: Vec<&str> = sub.splitn(2, ',').collect();
    println!("n={n:?}");
    let inc: Vec<&str> = sub.split_inclusive(',').collect();
    println!("inc={inc:?}");

    let term: Vec<&str> = "a,b,c,"
        .strip_prefix("a")
        .unwrap()
        .split_terminator(',')
        .collect();
    println!("term={term:?}");

    // Matches over a sub-sliced haystack.
    let m: Vec<&str> = sub.matches("beta").collect();
    println!("matches={m:?}");
    let mi: Vec<(usize, &str)> = sub.match_indices("a").collect();
    println!("mi={mi:?}");

    // A string pattern that is itself a sub-slice.
    let pat = &"xx--"[2..];
    let w: Vec<&str> = "a--b--c".split(pat).collect();
    println!("w={w:?}");

    // Predicate and char-set patterns over a
    // sub-sliced haystack.
    let p: Vec<&str> = sub.split(|c: char| c == ',').collect();
    println!("pred={p:?}");
    let q: Vec<&str> = "zzone;two,three"
        .strip_prefix("zz")
        .unwrap()
        .split([';', ','])
        .collect();
    println!("set={q:?}");
}
"#;

const SPLIT_WINDOW_EXPECTED: &str = "\
stem-len=10
first=std
parts=[\"std\", \"abc123\"]
sub=[\"alpha\", \"beta\", \"gamma\"]
last=gamma
n=[\"alpha\", \"beta,gamma\"]
inc=[\"alpha,\", \"beta,\", \"gamma\"]
term=[\"\", \"b\", \"c\"]
matches=[\"beta\"]
mi=[(0, \"a\"), (4, \"a\"), (9, \"a\"), (12, \"a\"), (15, \"a\")]
w=[\"a\", \"b\", \"c\"]
pred=[\"alpha\", \"beta\", \"gamma\"]
set=[\"one\", \"two\", \"three\"]";

#[test]
fn result_into_iter_modelled() {
    let source = write_guest("result", RESULT_GUEST);
    assert_configs(&source, RESULT_EXPECTED);
}

#[test]
fn read_dir_flatten_modelled() {
    let source = write_guest("readdir", READ_DIR_GUEST);
    assert_configs(&source, READ_DIR_EXPECTED);
}

#[test]
fn split_over_sub_sliced_haystack() {
    let source = write_guest("splitwin", SPLIT_WINDOW_GUEST);
    assert_configs(&source, SPLIT_WINDOW_EXPECTED);
}
