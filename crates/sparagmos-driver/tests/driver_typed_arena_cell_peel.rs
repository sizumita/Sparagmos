//! Run-mode test for the `MaybeUninit` wrapper peel
//! behind a field-stepped position whose declared type
//! is a transparent cell (Issue #1318,
//! `tests/ui-fulldeps/regions-mock-tcx.rs`).
//!
//! `TypedArena::grow` reaches its chunk vector through
//! `RefCell::borrow_mut`: the `RefMut`'s value pointer
//! denotes the arena's `chunks` field one step further
//! in -- the `RefCell`'s own `value` field, whose
//! declared type is `UnsafeCell<Vec<ArenaChunk<T>>>`.
//! The value stored there is the cell's own value form
//! (a one-field enum holding the vector), and the peel
//! into the wrapper's payload field is the only route
//! to the vector the later steps address. A
//! declared-type refusal that declines the peel for
//! every non-`MaybeUninit` ADT position strands those
//! steps one layer out, and the chunk index lands on
//! the reference the stranded position holds
//! (`type mismatch in index projection on
//! _6.*[len - 1]: expected array, byte or string
//! value, found reference`) -- the flip
//! `regions-mock-tcx` took when the refusal was
//! extended from home-local positions to field-stepped
//! ones. The refusal now covers only the position
//! whose declared type is a vector itself, the one
//! form whose own modelled value the wrapper evidence
//! cannot tell from a wrapper layer.
//!
//! The guest is the record's arena usage in miniature:
//! a `TypedArena` from the toolchain's `rustc_arena`
//! (with `rustc_driver` pulled in for its object code,
//! as the record does), filled past its first chunk so
//! `grow` runs against a non-empty chunk vector and
//! reads the last chunk back.

use std::path::{Path, PathBuf};
use std::process::Command;

fn fixture(dir: &Path, name: &str, src: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, src).unwrap();
    path
}

const ARENA_SRC: &str = r##"
#![feature(rustc_private)]

extern crate rustc_arena;

#[allow(unused_extern_crates)]
extern crate rustc_driver;

use rustc_arena::TypedArena;

#[derive(Debug, PartialEq)]
enum S {
    Int,
    Fun(u32, u32),
}

fn main() {
    let arena = TypedArena::default();
    let a = arena.alloc(S::Int);
    assert_eq!(*a, S::Int);
    let _ = arena.alloc(S::Fun(1, 2));
    let _ = arena.alloc(S::Fun(3, 4));
    let _ = arena.alloc(S::Fun(5, 6));
    let _ = arena.alloc(S::Fun(7, 8));
    let _ = arena.alloc(S::Fun(9, 10));
    let _ = arena.alloc(S::Fun(11, 12));
    let _ = arena.alloc(S::Fun(13, 14));
    let _ = arena.alloc(S::Fun(15, 16));
    let b = arena.alloc(S::Fun(20, 22));
    match *b {
        S::Fun(x, y) => assert_eq!(x + y, 42),
        S::Int => panic!("wrong variant"),
    }
    println!("typed-arena-cell-peel-ok");
}
"##;

/// The arena's chunk vector sits behind the `RefCell`'s
/// `UnsafeCell` field; growing the arena and indexing
/// its last chunk must resolve through the wrapper
/// peel, not stop on the reference the unpeeled
/// position holds.
#[test]
fn typed_arena_grow_indexes_last_chunk_through_cell_peel() {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-arena-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let src = fixture(&dir, "arena_case.rs", ARENA_SRC);
    let out = Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(&src)
        .arg("--edition")
        .arg("2021")
        .env("RUSTC_BOOTSTRAP", "1")
        .env_remove("SPARAGMOS_MIR_SYSROOT")
        .output()
        .expect("failed to run sparagmos-driver");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "arena case must run to completion; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "typed-arena-cell-peel-ok\n",
        "arena case stdout mismatch; stderr={stderr}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
