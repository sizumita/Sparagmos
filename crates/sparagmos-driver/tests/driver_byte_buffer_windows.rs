//! Regression coverage for the slice readings of a dense
//! read buffer (the `Value::ByteVec` form a byte vector
//! takes when it crosses a call return boundary, the shape
//! a converted `fs::read` wrapper's result takes):
//!
//! - the buffer wrapper chain a `Vec::as_slice` field walk
//!   enters (`Vec` -> `RawVec` -> `Unique` -> `NonNull`)
//!   completes over the dense form: the walk's materialised
//!   judgement named only the aggregate and sparse forms, so
//!   the first field step fell through to the byte form's
//!   element projection and the `NonNull` local received the
//!   buffer's first byte as a bare integer (the
//!   `repr128-dwarf` stop: "type mismatch in assignment:
//!   expected Adt("std::ptr::NonNull"), found unsigned
//!   integer").
//!
//! - a fat pointer formed by `slice::from_raw_parts` over a
//!   byte-advanced buffer pointer (the base target ends in a
//!   `ByteOffset` step over the buffer's allocation) denotes
//!   the span from the displaced position on: the reference
//!   resolution followed the base as a thin pointer and
//!   handed consumers the single byte sitting there (the
//!   counted-slice `From::from` stop on the same record),
//!   because the displaced-entry judgement had no element
//!   size evidence for an allocation root -- its stored byte
//!   form is that evidence.
//!
//! A direct constant-index read through such a window at a
//! deep offset still stops in the place projection (a
//! sibling gap, present before this change); the span's
//! elements are pinned here through the counted-handle
//! conversion the record itself uses.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-byte-buffer-windows-{}-{tag}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_driver(src: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .output()
        .expect("failed to run sparagmos-driver")
}

fn pattern_byte(i: usize) -> u8 {
    ((i as u64).wrapping_mul(0x9E3779B97F4A7C15) >> 56) as u8
}

fn write_pattern(dir: &Path, len: usize) -> PathBuf {
    let data_path = dir.join("data.bin");
    let mut data = Vec::with_capacity(len);
    for i in 0..len {
        data.push(pattern_byte(i));
    }
    std::fs::File::create(&data_path)
        .unwrap()
        .write_all(&data)
        .unwrap();
    data_path
}

#[test]
fn dense_read_buffer_as_slice_walks_the_wrapper_chain() {
    let dir = temp_dir("as-slice");
    let len = 100_003usize;
    let data_path = write_pattern(&dir, len);

    let src = format!(
        r#"
use std::rc::Rc;

fn pattern(i: usize) -> u8 {{
    ((i as u64).wrapping_mul(0x9E3779B97F4A7C15) >> 56) as u8
}}

fn read_all() -> Vec<u8> {{
    std::fs::read({path:?}).unwrap()
}}

fn main() {{
    let buf = read_all();
    let s = buf.as_slice();
    assert_eq!(s.len(), {len});
    assert_eq!(s[0], pattern(0));
    assert_eq!(s[50_001], pattern(50_001));
    assert_eq!(s[{last}], pattern({last}));
    let rc: Rc<[u8]> = Rc::from(s);
    assert_eq!(rc.len(), {len});
    assert_eq!(rc[99_999], pattern(99_999));
    println!("dense as_slice ok");
}}
"#,
        path = data_path,
        len = len,
        last = len - 1,
    );
    let src_path = dir.join("guest.rs");
    std::fs::write(&src_path, src).unwrap();
    let out = run_driver(&src_path);
    assert!(
        out.status.success(),
        "driver failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("dense as_slice ok"),
        "guest did not complete: {stdout}"
    );
}

#[test]
fn raw_parts_window_over_read_buffer_resolves_as_span() {
    let dir = temp_dir("raw-parts");
    let len = 100_003usize;
    let data_path = write_pattern(&dir, len);

    let src = format!(
        r#"
use std::rc::Rc;

fn pattern(i: usize) -> u8 {{
    ((i as u64).wrapping_mul(0x9E3779B97F4A7C15) >> 56) as u8
}}

fn read_all() -> Vec<u8> {{
    std::fs::read({path:?}).unwrap()
}}

fn main() {{
    let buf = read_all();
    let s = buf.as_slice();
    let window = unsafe {{ std::slice::from_raw_parts(s.as_ptr().add(100), 200) }};
    assert_eq!(window.len(), 200);
    assert_eq!(window[0], pattern(100));
    let rc: Rc<[u8]> = Rc::from(window);
    assert_eq!(rc.len(), 200);
    assert_eq!(rc[0], pattern(100));
    assert_eq!(rc[57], pattern(157));
    assert_eq!(rc[199], pattern(299));
    println!("raw parts window ok");
}}
"#,
        path = data_path,
    );
    let src_path = dir.join("guest.rs");
    std::fs::write(&src_path, src).unwrap();
    let out = run_driver(&src_path);
    assert!(
        out.status.success(),
        "driver failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("raw parts window ok"),
        "guest did not complete: {stdout}"
    );
}
