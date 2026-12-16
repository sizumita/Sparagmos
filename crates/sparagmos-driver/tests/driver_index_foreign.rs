//! `Index::index` / `IndexMut::index_mut` through a foreign
//! crate's own impls for the modelled receivers, with the
//! foreign index type: the run-make shape (a recipe's
//! support library building a regex, whose automata builder
//! indexes its state table by ID -- regex-automata's
//! `IndexMut<StateID> for Vec<T>` is the measured case).
//!
//! The builtin serves the modelled receivers (slices,
//! arrays, `Vec`, `String`) for core's own impls, whose
//! index types are the integers and the `ops::Range`
//! family. A foreign impl for the same receivers under
//! the same canonical name with its own index type is a
//! different impl: its index arrives as the ID newtype's
//! ADT value and `expect_index` stops the call with
//! "type mismatch in builtin std::ops::IndexMut::index_mut:
//! expected integer index, found ADT value". Unless the
//! reach walk demands the instance body for such an index
//! type, no collected body exists for conversion to bind.
//! The demand is the driver's half of the judgement (see
//! `consumer_instance_needs_body` in the driver's reach
//! walk); these tests pin it end to end.
//!
//! The fixture mirrors the measured layout: a prebuilt
//! dependency rlib holding the ID types and their indexing
//! impls (built with `-Zalways-encode-mir`, the way the
//! subset runner builds the run-make support tree), a
//! prebuilt support rlib whose bodies make the calls, and
//! a main crate that only calls the support library. Both
//! library crates are foreign to the main compilation, so
//! nothing about the impls is collected wholesale: every
//! body the run executes was demanded through the reach
//! walk.

use std::process::Command;

/// The dependency crate: the ID newtypes (an ID over a
/// small-index over an integer, as regex-automata's
/// `StateID(SmallIndex)` shape) and the indexing impls
/// for slices and `Vec` keyed by them. Each impl unwraps
/// the ID and indexes again with the bare integer.
const DEP_SRC: &str = r#"
#![crate_type = "rlib"]

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct SmallIndex(u32);

impl SmallIndex {
    pub fn new(index: usize) -> SmallIndex {
        SmallIndex(u32::try_from(index).unwrap())
    }

    pub fn as_usize(&self) -> usize {
        usize::try_from(self.0).unwrap()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct StateID(SmallIndex);

impl StateID {
    pub fn new(index: usize) -> StateID {
        StateID(SmallIndex::new(index))
    }

    pub fn as_usize(&self) -> usize {
        self.0.as_usize()
    }
}

impl<T> core::ops::Index<SmallIndex> for [T] {
    type Output = T;

    fn index(&self, index: SmallIndex) -> &T {
        &self[index.as_usize()]
    }
}

impl<T> core::ops::IndexMut<SmallIndex> for [T] {
    fn index_mut(&mut self, index: SmallIndex) -> &mut T {
        &mut self[index.as_usize()]
    }
}

impl<T> core::ops::Index<SmallIndex> for Vec<T> {
    type Output = T;

    fn index(&self, index: SmallIndex) -> &T {
        &self[index.as_usize()]
    }
}

impl<T> core::ops::IndexMut<SmallIndex> for Vec<T> {
    fn index_mut(&mut self, index: SmallIndex) -> &mut T {
        &mut self[index.as_usize()]
    }
}

impl<T> core::ops::Index<StateID> for Vec<T> {
    type Output = T;

    fn index(&self, index: StateID) -> &T {
        &self[index.as_usize()]
    }
}

impl<T> core::ops::IndexMut<StateID> for Vec<T> {
    fn index_mut(&mut self, index: StateID) -> &mut T {
        &mut self[index.as_usize()]
    }
}
"#;

/// The support crate: its bodies make the foreign-index
/// calls, the way the support library's bodies call into
/// its dependencies while building an automaton.
const SUPPORT_SRC: &str = r#"
#![crate_type = "rlib"]

extern crate id_index;

use id_index::{SmallIndex, StateID};

/// A state table written and read back by ID: the
/// `IndexMut<StateID> for Vec<T>` write is the measured
/// stop, the `Index` read its shared counterpart.
pub fn state_table() -> Vec<i32> {
    let mut states = vec![10, 20, 30];
    states[StateID::new(1)] = 99;
    states[StateID::new(2)] += 1;
    let first = states[StateID::new(0)];
    states[StateID::new(0)] = first + 1;
    states
}

/// A slice read by the small index itself (the other
/// foreign index type the dependency crate serves).
pub fn small_index_read() -> i32 {
    let table = [7, 8, 9];
    table[SmallIndex::new(2)]
}

/// A slice written through the small index.
pub fn small_index_write() -> Vec<i32> {
    let mut table = vec![1, 2, 3];
    table[SmallIndex::new(0)] = 42;
    table
}

/// The modelled index types through the same foreign-body
/// route: integer and range indexing of a `Vec` stay the
/// builtin's, so this is the control half of the fixture.
pub fn modelled_indices() -> i32 {
    let mut v = vec![1, 2, 3, 4];
    v[0] = 10;
    v[3] += 1;
    let mid: &[i32] = &v[1..3];
    v[1] + mid[0] + mid[1]
}
"#;

const MAIN_SRC: &str = r#"
extern crate support;

fn main() {
    assert_eq!(support::state_table(), vec![11, 99, 31]);
    assert_eq!(support::small_index_read(), 9);
    assert_eq!(support::small_index_write(), vec![42, 2, 3]);
    assert_eq!(support::modelled_indices(), 2 + 2 + 3);
    println!("foreign-index-ok");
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
fn foreign_index_impls_execute_through_support_bodies() {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-index-foreign-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let dep = build_rlib(&dir, "id_index", DEP_SRC, &[]);
    let support = build_rlib(&dir, "support", SUPPORT_SRC, &[("id_index", &dep)]);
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
        "foreign Index/IndexMut impls called from foreign bodies must execute; stderr={stderr}"
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "foreign-index-ok\n");
}
