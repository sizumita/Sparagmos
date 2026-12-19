//! The element pointer `array::map`'s machinery forms over
//! a `ManuallyDrop<[T; N]>` place, and the genuine-uninit
//! controls around it.
//!
//! `try_map` builds its `Drain` from
//! `NonNull::from_mut(&mut me).cast::<T>()` over the
//! `ManuallyDrop<[T; N]>` local `me`. In the stored MIR of
//! `try_map` the sequence is inlined and fused into a single
//! transmute of the bare pointer `*mut ManuallyDrop<[T; N]>`
//! into the chain-shaped target `NonNull<T>`. Conversion
//! rebuilt the wrapper around the verbatim pointer: the
//! payload kept denoting the wrapper place itself, although
//! the cast it fuses denotes the array's first element
//! entered through the wrapper. Every reader then took the
//! stored pointer for an element pointer: the closure
//! `try_from_fn` invokes received the whole `ManuallyDrop`
//! aggregate as the element value, so a read of the
//! element's first field found the array and a read of its
//! second field stopped as a read of an uninitialized
//! place (the census shape: `SlimMaskBuilder::from_teddy`'s
//! closure over the pair the teddy builder maps).
//!
//! The wrap conversions now denominate the payload by the
//! same field-0 peel (with its array first-element
//! continuation) the bare-pointer cast conversion applies:
//! the pointer-chain wrap (`NonNull` / `Unique` / `Box`
//! targets) judges the source pointer against the chain's
//! bottom pointer type, and the transparent-wrapper wrap
//! and the wrapper-to-wrapper rewrap carry the same
//! continuation as a first-element flag on the aggregate's
//! payload entry. The evaluators apply it as the field
//! entries followed by the first-element entry, exactly
//! `Rvalue::PtrFieldFirstElem`'s composition.
//!
//! The controls pin the other side: an element (or field)
//! that is genuinely uninitialised still stops as a read
//! of an uninitialized place, through the same machinery.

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
        .output()
        .expect("failed to run sparagmos-driver")
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-array-map-drain-cast-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

fn run_ok(tag: &str, name: &str, src: &str, stdout: &str) {
    let dir = temp_dir(tag);
    let path = fixture(&dir, name, src);
    let out = run_driver(&path);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "fixture must run to completion; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        stdout,
        "fixture printed the wrong stdout"
    );
}

fn run_stops(tag: &str, name: &str, src: &str, reason: &str) {
    let dir = temp_dir(tag);
    let path = fixture(&dir, name, src);
    let out = run_driver(&path);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(2),
        "fixture must stop as unexecutable; stderr={stderr}"
    );
    assert!(
        stderr.contains(reason),
        "stop reason must name {reason:?}; stderr={stderr}"
    );
}

/// The shared element shape: two byte-mask fields, written
/// per bucket by `add` (the teddy mask builder's shape in
/// miniature).
const ELEM: &str = r#"
#[derive(Clone, Copy, Default, Debug)]
struct B {
    lo: [u8; 32],
    hi: [u8; 32],
}

impl B {
    fn add(&mut self, bucket: usize, byte: u8) {
        let lo = (byte & 0xF) as usize;
        let hi = ((byte >> 4) & 0xF) as usize;
        self.lo[lo] |= 1 << bucket;
        self.hi[hi] |= 1 << bucket;
    }
}
"#;

/// The minimal defect shape: an array literal mapped with
/// a closure that reads the element's second field. On the
/// base commit this stops with "read of uninitialized
/// place _2.1[0]" in the closure -- the closure received
/// the `ManuallyDrop` aggregate as the element, whose
/// field 1 does not exist.
#[test]
fn map_reads_second_field_of_literal_array() {
    let src = format!(
        r#"{ELEM}
fn main() {{
    let mut arr = [B::default(); 2];
    arr[0].add(0, 0x41);
    arr[0].add(1, 0x07);
    arr[1].add(0, 0x41);
    arr[1].add(1, 0x07);
    let out = arr.map(|b| b.hi[0] as usize + 7);
    println!("out={{}} {{}}", out[0], out[1]);
}}
"#
    );
    run_ok(
        "map-second-field-literal",
        "map_second_field_literal.rs",
        &src,
        "out=9 9\n",
    );
}

/// The census shape end to end: the pair arrives as a
/// `Vec`, is converted with `<[B; 2]>::try_from`, and is
/// mapped with a closure reading the second field.
#[test]
fn map_reads_second_field_after_try_from() {
    let src = format!(
        r#"{ELEM}
fn main() {{
    let mut v = vec![B::default(); 2];
    for b in v.iter_mut() {{
        b.add(0, 0x41);
        b.add(1, 0x07);
    }}
    let arr = <[B; 2]>::try_from(v).unwrap();
    let out = arr.map(|b| b.hi[0] as usize + 7);
    println!("out={{}} {{}}", out[0], out[1]);
}}
"#
    );
    run_ok(
        "map-second-field-try-from",
        "map_second_field_try_from.rs",
        &src,
        "out=9 9\n",
    );
}

/// The same hand-off read through the element's first
/// field: on the base commit the closure received the
/// array itself there, and the read stopped with a type
/// mismatch ("expected Uint(U8), found ADT value").
#[test]
fn map_reads_first_field_of_literal_array() {
    let src = format!(
        r#"{ELEM}
fn main() {{
    let mut arr = [B::default(); 2];
    arr[0].add(0, 0x41);
    arr[0].add(1, 0x07);
    arr[1].add(0, 0x41);
    arr[1].add(1, 0x07);
    let out = arr.map(|b| b.lo[0] as usize + 7);
    println!("out={{}} {{}}", out[0], out[1]);
}}
"#
    );
    run_ok(
        "map-first-field-literal",
        "map_first_field_literal.rs",
        &src,
        "out=7 7\n",
    );
}

/// Control: a genuinely uninitialised element handed
/// through the same `array::map` machinery still stops as
/// a read of an uninitialized place.
#[test]
fn map_over_genuinely_uninit_element_still_stops() {
    run_stops(
        "map-genuine-uninit-element",
        "map_genuine_uninit_element.rs",
        r#"use std::mem::MaybeUninit;

#[derive(Clone, Copy, Debug)]
struct B {
    lo: u32,
    hi: u32,
}

fn main() {
    let bad: B = unsafe { MaybeUninit::<B>::uninit().assume_init() };
    let arr = [B { lo: 1, hi: 2 }, bad];
    let out = arr.map(|b| b.lo + b.hi);
    println!("out={:?}", out);
}
"#,
        "read of uninitialized place",
    );
}

/// Control: a genuinely uninitialised field read outside
/// the map machinery still stops the same way.
#[test]
fn genuinely_uninit_field_read_still_stops() {
    run_stops(
        "genuine-uninit-field",
        "genuine_uninit_field.rs",
        r#"use std::mem::MaybeUninit;

#[derive(Clone, Copy, Debug)]
struct B {
    lo: u32,
    hi: u32,
}

fn main() {
    let m: MaybeUninit<B> = MaybeUninit::uninit();
    let b = unsafe { m.assume_init() };
    println!("hi={}", b.hi);
}
"#,
        "read of uninitialized place",
    );
}
