//! Array-read-at-vector-storage tests: build small fixture
//! programs in a temp dir, execute them with
//! `sparagmos-driver run`, and check the exit-code contract
//! (0 = normal termination, 101 = guest panic, 2 = could not
//! convert/execute, with the reason on stderr). The fixtures
//! cover whole-array reads at the base of a modelled vector's
//! storage: the `ptr::read` at the heart of
//! `<[T; N] as TryFrom<Vec<T>>>::try_from`, and direct casts
//! of the vector's buffer pointer to an array pointer, denote
//! the vector's element sequence in array form, whatever the
//! element type (a scalar, a `Vec`, a `String`). Before the
//! fix, such a read answered with the storage's own form (the
//! element-fields aggregate itself, or its first element
//! under the buffer pointer's carried element step), and
//! normalising that form to the declared array type stopped
//! the run. The controls pin the neighbouring shapes the
//! judgement must not touch: a single-element `ptr::read`
//! through the same buffer pointer, a whole-array read over
//! an array local, and ordinary indexing of the vector.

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
        .output()
        .expect("failed to run sparagmos-driver")
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-vec-array-read-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

fn run_ok(tag: &str, name: &str, src: &str) -> String {
    let dir = temp_dir(tag);
    let path = fixture(&dir, name, src);
    let out = run_driver(&path);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "fixture must run to completion; stderr={stderr}"
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The pin shape with an ADT element: converting a
/// `Vec<Vec<u32>>` into `[Vec<u32>; 8]` reads the whole
/// array out of the vector's storage.
#[test]
fn vec_of_vec_try_into_array() {
    let stdout = run_ok(
        "vec-of-vec",
        "vec_of_vec.rs",
        r#"fn main() {
    let v: Vec<Vec<u32>> = (0..8).map(|i| vec![i as u32]).collect();
    let arr: [Vec<u32>; 8] = v.try_into().unwrap();
    for i in 0..8 { print!("{} ", arr[i][0]); }
    println!("done");
}
"#,
    );
    assert_eq!(stdout, "0 1 2 3 4 5 6 7 done\n");
}

/// The same conversion with a scalar element type.
#[test]
fn vec_scalar_try_into_array() {
    let stdout = run_ok(
        "vec-scalar",
        "vec_scalar.rs",
        r#"fn main() {
    let v: Vec<u32> = (0..8).map(|i| (i * 10) as u32).collect();
    let arr: [u32; 8] = v.try_into().unwrap();
    println!("scalar {} {}", arr[0], arr[7]);
    println!("done");
}
"#,
    );
    assert_eq!(stdout, "scalar 0 70\ndone\n");
}

/// The same conversion with a `String` element type.
#[test]
fn vec_string_try_into_array() {
    let stdout = run_ok(
        "vec-string",
        "vec_string.rs",
        r#"fn main() {
    let v: Vec<String> = vec![
        "a".to_string(),
        "bb".to_string(),
        "ccc".to_string(),
        "dddd".to_string(),
    ];
    let arr: [String; 4] = v.try_into().unwrap();
    for s in &arr { print!("{} ", s.len()); }
    println!("done");
}
"#,
    );
    assert_eq!(stdout, "1 2 3 4 done\n");
}

/// A direct `ptr::read` of the array through the vector's
/// buffer pointer, without the `TryFrom` wrapper.
#[test]
fn ptr_read_array_from_vec_buffer() {
    let stdout = run_ok(
        "ptr-read-array",
        "ptr_read_array.rs",
        r#"fn main() {
    let v: Vec<Vec<u32>> = (0..8).map(|i| vec![(i * 3) as u32]).collect();
    let arr: [Vec<u32>; 8] =
        unsafe { std::ptr::read(v.as_ptr() as *const [Vec<u32>; 8]) };
    std::mem::forget(v);
    for i in 0..8 { print!("{} ", arr[i][0]); }
    println!("done");
}
"#,
    );
    assert_eq!(stdout, "0 3 6 9 12 15 18 21 done\n");
}

/// Control: a single-element `ptr::read` through the same
/// buffer pointer names the first element, not the array.
#[test]
fn ptr_read_single_vec_element_control() {
    let stdout = run_ok(
        "ptr-read-single",
        "ptr_read_single.rs",
        r#"fn main() {
    let v: Vec<Vec<u32>> = vec![vec![1], vec![2]];
    let x: Vec<u32> = unsafe { std::ptr::read(v.as_ptr()) };
    std::mem::forget(v);
    println!("x {}", x.len());
    println!("done");
}
"#,
    );
    assert_eq!(stdout, "x 1\ndone\n");
}

/// Control: a whole-array `ptr::read` over an array local
/// keeps the ordinary read.
#[test]
fn array_local_ptr_read_control() {
    let stdout = run_ok(
        "array-local",
        "array_local.rs",
        r#"fn main() {
    let a: [u32; 8] = [10, 20, 30, 40, 50, 60, 70, 80];
    let b: [u32; 8] = unsafe { std::ptr::read(a.as_ptr() as *const [u32; 8]) };
    println!("b {} {}", b[0], b[7]);
    println!("done");
}
"#,
    );
    assert_eq!(stdout, "b 10 80\ndone\n");
}

/// Control: ordinary indexing and slicing of the vector are
/// untouched by the array judgement.
#[test]
fn vec_index_and_slice_control() {
    let stdout = run_ok(
        "vec-index",
        "vec_index.rs",
        r#"fn main() {
    let v: Vec<Vec<u32>> = vec![vec![1], vec![2]];
    println!("idx {} {}", v[0].len(), v[1][0]);
    let s: &[Vec<u32>] = &v;
    println!("slice {}", s.len());
    println!("done");
}
"#,
    );
    assert_eq!(stdout, "idx 1 2\nslice 2\ndone\n");
}
