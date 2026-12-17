//! `Deref::deref` / `DerefMut::deref_mut` on a foreign
//! crate's own guard types, called from inside another
//! foreign crate's bodies: the run-make shape (a recipe's
//! binary driving `regex_automata`'s pool guard --
//! `PoolGuard<Cache, ..>` is the measured case).
//!
//! The builtin models serve only the enumerated receiver
//! shapes (the string-like types, `Vec`, `Box`, the
//! refcount handles, the lock and cell guards, the
//! one-field wrappers); a foreign guard's impl projects
//! its own fields, which no model computes, and the
//! builtin stops the call. Unless the reach walk demands
//! the instance body for such a `Self` type, no collected
//! body exists for conversion to bind and the call stops
//! with "DerefMut::deref_mut for <type> is not
//! runtime-supported". The demand is the driver's half of
//! the judgement (see `consumer_instance_needs_body` in
//! the driver's reach walk); these tests pin it end to
//! end.
//!
//! The fixture mirrors the measured layout: a prebuilt
//! dependency rlib holding the guard types and their
//! deref impls (built with `-Zalways-encode-mir`, the way
//! the subset runner builds the run-make support tree), a
//! prebuilt support rlib whose bodies call them, and a
//! main crate that only calls the support library. Both
//! library crates are foreign to the main compilation, so
//! nothing about the impls is collected wholesale: every
//! body the run executes was demanded through the reach
//! walk.

use std::process::Command;

/// The dependency crate: the pooled value and the guard
/// types with their deref impls (the `PoolGuard` shape
/// owns the value and dereferences to it by projecting
/// its own field, as regex-automata's does).
const DEP_SRC: &str = r#"
#![crate_type = "rlib"]

pub struct Cache {
    pub buf: Vec<u8>,
    pub hits: usize,
}

impl Cache {
    pub fn new() -> Cache {
        Cache { buf: Vec::new(), hits: 0 }
    }

    pub fn record(&mut self, byte: u8) {
        self.buf.push(byte);
        self.hits += 1;
    }

    pub fn total(&self) -> usize {
        self.buf.iter().map(|b| *b as usize).sum()
    }
}

pub struct PoolGuard<T> {
    value: T,
    checked_out: bool,
}

impl<T> PoolGuard<T> {
    pub fn new(value: T) -> PoolGuard<T> {
        PoolGuard { value, checked_out: true }
    }

    pub fn is_checked_out(&self) -> bool {
        self.checked_out
    }
}

impl<T> std::ops::Deref for PoolGuard<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T> std::ops::DerefMut for PoolGuard<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.value
    }
}

/// A second foreign shape: the guard holds the value
/// behind a box and dereferences through it.
pub struct BoxGuard<T> {
    value: Box<T>,
}

impl<T> BoxGuard<T> {
    pub fn new(value: T) -> BoxGuard<T> {
        BoxGuard { value: Box::new(value) }
    }
}

impl<T> std::ops::Deref for BoxGuard<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T> std::ops::DerefMut for BoxGuard<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.value
    }
}
"#;

/// The support crate: its bodies make the deref calls,
/// the way the run-make recipes' dependency bodies call
/// into the guard.
const SUPPORT_SRC: &str = r#"
#![crate_type = "rlib"]

extern crate guard_holder;

use guard_holder::{BoxGuard, Cache, PoolGuard};

pub fn guard_mutate() -> (usize, usize, usize) {
    let mut guard = PoolGuard::new(Cache::new());
    guard.record(3);
    guard.record(4);
    guard.hits += 10;
    (guard.total(), guard.hits, guard.buf.len())
}

pub fn guard_read() -> usize {
    let guard = PoolGuard::new(Cache::new());
    guard.total()
}

pub fn box_guard_mutate() -> usize {
    let mut guard = BoxGuard::new(Cache::new());
    guard.record(7);
    guard.total()
}

/// The modelled receivers through the same foreign-body
/// route: their derefs stay the builtin's, so this is the
/// control half of the fixture.
pub fn modelled_derefs() -> usize {
    let mut s = String::from("ab");
    s.make_ascii_uppercase();
    let mut boxed = Box::new(String::from("x"));
    boxed.push('y');
    let mut v = vec![3u8, 1, 2];
    let slice: &mut [u8] = &mut v;
    slice.sort_unstable();
    s.len() + boxed.len() + slice[0] as usize
}
"#;

const MAIN_SRC: &str = r#"
extern crate support;

fn main() {
    assert_eq!(support::guard_mutate(), (7, 12, 2));
    assert_eq!(support::guard_read(), 0);
    assert_eq!(support::box_guard_mutate(), 7);
    assert_eq!(support::modelled_derefs(), 2 + 2 + 1);
    println!("foreign-deref-ok");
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
fn foreign_deref_guards_execute_through_support_bodies() {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-deref-foreign-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let dep = build_rlib(&dir, "guard_holder", DEP_SRC, &[]);
    let support = build_rlib(&dir, "support", SUPPORT_SRC, &[("guard_holder", &dep)]);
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
        "foreign Deref/DerefMut guards called from foreign bodies must execute; stderr={stderr}"
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "foreign-deref-ok\n");
}
