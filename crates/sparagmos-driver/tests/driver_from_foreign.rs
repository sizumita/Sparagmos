//! The foreign-`From` family: conversions one side of
//! which is a type defined outside the standard
//! library, whose implementation is the defining
//! crate's own -- above all `From<Range<usize>>` for
//! regex-automata's `Span`, the conversion the
//! run-make recipes' regex use stands on.
//!
//! The defect this battery pins the cure of: in the
//! default configuration the `From::from` / `Into::into`
//! claim kept the conversion model's dispatch as the
//! only execution, and that dispatch serves an
//! enumerated list of standard-library shapes -- the
//! identity conversion, the integer pairs, the string
//! / path / box / counted-handle conversions, the
//! trivial one-field guest-struct construction -- and
//! stops every other pair at its fallthrough with
//! "From::from from std::ops::Range<usize> to
//! regex_automata::util::search::Span is not
//! runtime-supported". A foreign implementation is
//! none of those shapes by construction (the orphan
//! rule puts the impl in the foreign crate, whose
//! semantics the model cannot enumerate), so four
//! run-make records (the linker-flag recipes and
//! `weird-output-filenames`) stopped on the `Span`
//! instance inside the regex bodies their support
//! library drives. Under a MIR sysroot the claim
//! retires and the same guests ran.
//!
//! The cure is a collection judgement, not a model
//! extension: for a conversion pair the model does
//! not serve -- judged structurally in
//! `foreign_from_needs_body` in the driver's reach
//! walk, the counterpart of the dispatch's served
//! shapes where a foreign type is involved -- the
//! reach walk collects the instance body, and call
//! resolution binds the collected body as it does
//! for any other instance. The shapes the model
//! does serve keep the model, pinned below as the
//! control half: the identity conversion, the
//! core generic wrappers (`Box`, the counted
//! handles, the cells, `Pin`) whose impls are
//! core's own for every pointee, the trivial
//! one-field guest-struct construction, the scalar
//! pairs, and the named `CompletedProcess`
//! conversion the recipes' process model serves.
//!
//! The fixture reproduces the measured shape the
//! way the AsRef battery does: the impls live in a
//! prebuilt dependency crate, the calls in a
//! prebuilt support crate's bodies, and only the
//! assertions in the guest main -- a same-crate
//! shape collects the impl body directly and does
//! not reproduce the stop.
//!
//! Every expectation below is the native compiler's
//! own output for the same guest (exit code and
//! stdout). The defect lives in the default
//! configuration; a MIR sysroot retires the claim
//! wholesale and would mask it, so the test removes
//! `SPARAGMOS_MIR_SYSROOT` from the driver's
//! environment.

use std::process::Command;

/// The dependency crate: foreign types and their own
/// `From` implementations.
const DEP_SRC: &str = r#"
#![crate_type = "rlib"]

pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl From<std::ops::Range<usize>> for Span {
    fn from(range: std::ops::Range<usize>) -> Self {
        Span {
            start: range.start,
            end: range.end,
        }
    }
}

pub struct Limits {
    pub lo: usize,
    pub hi: usize,
}

impl From<Span> for Limits {
    fn from(span: Span) -> Self {
        Limits {
            lo: span.start,
            hi: span.end,
        }
    }
}

impl From<Span> for Vec<usize> {
    fn from(span: Span) -> Self {
        vec![span.start, span.end]
    }
}

/// The trivial one-field wrapper: the shape the
/// conversion model's own guest-struct construction
/// serves (a control, below).
pub struct Wrap(pub u32);

impl From<u32> for Wrap {
    fn from(value: u32) -> Self {
        Wrap(value)
    }
}
"#;

/// The support crate: its bodies make the conversion
/// calls, the way the run-make support library's
/// bodies call into the regex crates.
const SUPPORT_SRC: &str = r#"
#![crate_type = "rlib"]

extern crate span_holder;

use span_holder::{Limits, Span, Wrap};

pub fn span_of_range() -> (usize, usize) {
    let span = Span::from(2..5);
    (span.start, span.end)
}

pub fn span_into() -> (usize, usize) {
    let span: Span = (3..9).into();
    (span.start, span.end)
}

pub fn limits_of_span() -> (usize, usize) {
    let limits = Limits::from(Span { start: 4, end: 11 });
    (limits.lo, limits.hi)
}

pub fn vec_of_span() -> Vec<usize> {
    Vec::from(Span { start: 6, end: 13 })
}

/// The identity conversion at a foreign type: the
/// reflexive impl is core's, and the model serves
/// it (a control).
pub fn span_identity() -> (usize, usize) {
    let span = Span::from(Span { start: 1, end: 8 });
    (span.start, span.end)
}

/// `Box<T>: From<T>` is core's own impl for every
/// `T`; the model serves it as `Box::new` (a
/// control).
pub fn boxed_span_end() -> usize {
    let boxed: Box<Span> = Box::from(Span { start: 0, end: 17 });
    boxed.end
}

/// The one-field guest-struct construction the
/// model itself performs (a control).
pub fn wrap_value() -> u32 {
    Wrap::from(42u32).0
}

/// Modelled and body-demanded standard conversions
/// through the same foreign-body route (controls).
pub fn modelled_conversions() -> usize {
    let text = String::from("hello");
    let boxed: Box<str> = Box::from("xy");
    let ch = char::from(65u8);
    text.len() + boxed.len() + ch.len_utf8()
}
"#;

const MAIN_SRC: &str = r#"
extern crate support;

fn main() {
    assert_eq!(support::span_of_range(), (2, 5));
    assert_eq!(support::span_into(), (3, 9));
    assert_eq!(support::limits_of_span(), (4, 11));
    assert_eq!(support::vec_of_span(), vec![6, 13]);
    assert_eq!(support::span_identity(), (1, 8));
    assert_eq!(support::boxed_span_end(), 17);
    assert_eq!(support::wrap_value(), 42);
    assert_eq!(support::modelled_conversions(), 5 + 2 + 1);
    println!("foreign-from-ok");
}
"#;

fn build_rlib(dir: &std::path::Path, name: &str, src: &str, externs: &[(&str, &std::path::Path)]) -> std::path::PathBuf {
    let src_path = dir.join(format!("{name}.rs"));
    std::fs::write(&src_path, src).unwrap();
    let rlib = dir.join(format!("lib{name}.rlib"));
    let mut cmd = Command::new("rustup");
    cmd.args(["run", "1.100.0", "rustc"])
        .arg(&src_path)
        .arg("--edition")
        .arg("2021")
        .arg("--crate-type")
        .arg("rlib")
        .arg("--crate-name")
        .arg(name)
        .arg("-Zalways-encode-mir")
        .arg("-o")
        .arg(&rlib)
        .env("RUSTC_BOOTSTRAP", "1");
    for (extern_name, extern_path) in externs {
        cmd.arg("--extern")
            .arg(format!("{extern_name}={}", extern_path.display()))
            .arg("-L")
            .arg(format!("dependency={}", dir.display()));
    }
    let build = cmd.output().expect("failed to build a fixture rlib");
    assert!(
        build.status.success(),
        "the {name} fixture must compile: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    rlib
}

#[test]
fn foreign_from_conversions_execute_through_support_bodies() {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-from-foreign-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let dep = build_rlib(&dir, "span_holder", DEP_SRC, &[]);
    let support = build_rlib(&dir, "support", SUPPORT_SRC, &[("span_holder", &dep)]);
    let main_src = dir.join("main.rs");
    std::fs::write(&main_src, MAIN_SRC).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(&main_src)
        .arg("--edition")
        .arg("2021")
        .arg("--aux-lib")
        .arg(format!("support={}", support.display()))
        // The defect lives in the default configuration;
        // a MIR sysroot retires the claim wholesale and
        // would mask it.
        .env_remove("SPARAGMOS_MIR_SYSROOT")
        .output()
        .expect("failed to run sparagmos-driver");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "foreign From/Into conversions called from foreign bodies must execute; stderr={stderr}"
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "foreign-from-ok\n");
}
