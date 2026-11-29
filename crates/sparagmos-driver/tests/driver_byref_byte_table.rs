//! Byte arrays in value position inside aggregate constants
//! (Issue #396): a `[u8; N]` array that is an element or field
//! of a larger constant decoded one scalar value per byte in
//! the driver's constant decoding, while the same array in
//! reference position -- and the same array past the
//! element-wise bound in value position -- materialised as the
//! one compact `Bytes` value. The value form of a byte-array
//! constant therefore depended on the position it was decoded
//! in. Byte arrays now materialise as `Bytes` at any count in
//! value position too, charged against the shared expansion
//! budget exactly as the element-wise decode's per-element
//! charges summed to (so a declared count the budget cannot
//! cover, and repeated copies of one shared byte array reached
//! through references, stay undecoded exactly as before).
//! These fixtures run end to end through `sparagmos-driver run`
//! and pin the exact stdout for byte arrays in the nested
//! positions: array element, struct field, tuple field, enum
//! payload, and a field past the element-wise bound.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Fixture directories this test process created under the
/// system temp directory, removed when the process exits.
/// Tests spawn the driver per case and used to leave every
/// fixture directory behind (#537); the registry keeps the
/// per-test `temp_dir` shape and sweeps at exit instead.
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
        .arg("--edition")
        .arg("2021")
        .output()
        .expect("failed to run sparagmos-driver")
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-byref-byte-table-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

fn run_ok(tag: &str, src: &str, expected_stdout: &str) {
    let dir = temp_dir(tag);
    let src = fixture(&dir, "prog.rs", src);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "program must run to completion; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected_stdout,
        "stdout must match the native run"
    );
}

const DISTINCT_TABLE_SRC: &str = r#"
const A: [[u8; 4]; 3] = [[1, 2, 3, 4], [5, 6, 7, 8], [9, 10, 11, 12]];
fn main() {
    println!("{:?} {}", A, A[2][3]);
}
"#;

#[test]
fn run_mode_value_nested_byte_arrays_distinct() {
    run_ok(
        "distinct-table",
        DISTINCT_TABLE_SRC,
        "[[1, 2, 3, 4], [5, 6, 7, 8], [9, 10, 11, 12]] 12\n",
    );
}

const BYTE_TABLE_SRC: &str = r#"
const A: &[[u8; 64]; 10000] = &[[1u8; 64]; 10000];
fn main() {
    println!("{} {}", A.len(), A[9999][63]);
}
"#;

#[test]
fn run_mode_byref_byte_table_of_byte_arrays() {
    run_ok("byte-table", BYTE_TABLE_SRC, "10000 1\n");
}

const STRUCT_FIELD_SRC: &str = r#"
struct S {
    a: [u8; 5],
    b: u8,
}
const V: &S = &S { a: [10, 20, 30, 40, 50], b: 9 };
fn main() {
    println!("{:?} {}", V.a, V.b);
}
"#;

#[test]
fn run_mode_byref_byte_array_struct_field() {
    run_ok("struct-field", STRUCT_FIELD_SRC, "[10, 20, 30, 40, 50] 9\n");
}

const TUPLE_FIELD_SRC: &str = r#"
const V: &([u8; 3], u16) = &([7, 8, 9], 1000);
fn main() {
    println!("{:?} {}", V.0, V.1);
}
"#;

#[test]
fn run_mode_byref_byte_array_tuple_field() {
    run_ok("tuple-field", TUPLE_FIELD_SRC, "[7, 8, 9] 1000\n");
}

const ENUM_PAYLOAD_SRC: &str = r#"
enum E {
    B([u8; 4]),
    N,
}
const V: &E = &E::B([1, 2, 3, 4]);
fn main() {
    match V {
        E::B(a) => println!("{:?}", a),
        E::N => println!("n"),
    }
}
"#;

#[test]
fn run_mode_byref_byte_array_enum_payload() {
    run_ok("enum-payload", ENUM_PAYLOAD_SRC, "[1, 2, 3, 4]\n");
}

const BIG_FIELD_SRC: &str = r#"
struct S {
    a: [u8; 5000],
    b: u8,
}
const V: &S = &S { a: [3u8; 5000], b: 4 };
fn main() {
    println!("{} {} {}", V.a.len(), V.a[4999], V.b);
}
"#;

#[test]
fn run_mode_byref_byte_array_field_past_element_bound() {
    run_ok("big-field", BIG_FIELD_SRC, "5000 3 4\n");
}

const SLICE_OF_TABLES_SRC: &str = r#"
const A: &[[u8; 16]; 1000] = &[[2u8; 16]; 1000];
fn main() {
    println!("{} {}", A.len(), A[999][15]);
}
"#;

#[test]
fn run_mode_byref_array_of_byte_arrays() {
    run_ok("array-of-byte-arrays", SLICE_OF_TABLES_SRC, "1000 2\n");
}
