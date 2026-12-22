//! Regression battery for the narrowed `Call` func-operand
//! rule in the reach walk's `fndef_constants` (the fix for
//! the PR #1375 regression, Issue #1376).
//!
//! PR #1375 stopped reporting a `Call` terminator's `func`
//! operand as a value demand for every kind, so that a
//! directly called `From` / `Into` instance's body is not
//! collected (a collected `String::from(&str)` body drags
//! in the unconvertible `ConvertVec::to_vec` and fails the
//! whole program's conversion). The exclusion was too
//! wide: the other kinds `value_demand_needs_body` collects
//! under a value demand — `Deref` above all — had always
//! been collected for directly called instances too, and
//! bodies across the suite depend on that demand. The
//! official measurement of PR #1375's head lost fourteen
//! run-make procedure records (their recipes' support code
//! stopped with unconverted `Deref` and formatter bodies)
//! and fourteen JIT records (`Deref::deref` with no
//! collected body to lower, and a deref-pattern string
//! comparison silently taking the wrong arm in
//! `tests/ui/pattern/deref-patterns/basic.rs`). The rule
//! is now narrowed to `From` / `Into` func operands.
//!
//! The guest pins both sides in `run` and `run-jit` modes:
//! - a directly called `Deref::deref` — on a guest wrapper
//!   and on `String` — whose body must be collected for
//!   the JIT to lower the call and for the comparison
//!   through the dereferenced `str` to take the right arm;
//! - a directly called `String::from(&str)`, whose body
//!   must stay uncollected (the model serves the call), so
//!   the JIT conversion is not poisoned by it.
//!
//! On the PR #1375 head the `run-jit` run fails (the
//! `Deref::deref` call has no collected body to lower);
//! with the func-operand exclusion removed entirely, the
//! `run-jit` run fails the other way (the collected
//! `String::from(&str)` body fails JIT conversion).

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn driver_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_sparagmos-driver"))
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-deref-direct-call-{}-{tag}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_driver(mode: &str, src: &Path, cwd: &Path) -> Output {
    Command::new(driver_bin())
        .arg(mode)
        .arg(src)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("failed to run sparagmos-driver")
}

const GUEST: &str = r#"use std::ops::Deref;

struct Wrap(String);

impl Deref for Wrap {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

fn main() {
    let w = Wrap(String::from("42"));
    let via_trait: &str = Deref::deref(&w);
    let via_coercion: &str = &w;
    let s = String::from("42");
    let sd: &str = Deref::deref(&s);
    println!(
        "{} {} {} {}",
        via_trait == "42",
        via_coercion == "42",
        sd == "42",
        s.len()
    );
}
"#;

const EXPECTED: &str = "true true true 2\n";

#[test]
fn deref_direct_call_run_and_jit() {
    let dir = temp_dir("modes");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let guest = dir.join("guest.rs");
    std::fs::File::create(&guest)
        .unwrap()
        .write_all(GUEST.as_bytes())
        .unwrap();
    for mode in ["run", "run-jit"] {
        let out = run_driver(mode, &guest, &work);
        assert_eq!(
            out.status.code(),
            Some(0),
            "guest {mode} exited wrong: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            EXPECTED,
            "guest {mode} printed the wrong stdout"
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stderr),
            "",
            "guest {mode} printed the wrong stderr"
        );
    }
}
