//! Run-mode tests for value equality over an array element
//! that a `ptr::read` through a cast from `[MaybeUninit<T>; N]`
//! to `[T; N]` leaves in its `MaybeUninit` union form when `T`
//! is a reference (Issue #513): the element denotes the
//! reference the union holds, and comparing the array against
//! a plainly built one resolves that reference to its pointee,
//! exactly as it resolves the other side's. On the base tree
//! every program here stops with "type mismatch in value
//! equality: expected comparable values, found ADT value and
//! signed integer" (the shape
//! `tests/ui/mir/mir-inlining/ice-issue-77564.rs` pins).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-mureq-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

fn run_ok(tag: &str, src: &str, expected_stdout: &str) {
    let dir = temp_dir(tag);
    let src_path = fixture(&dir, "case.rs", src);
    let out = run_driver(&src_path);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "case {tag} must run to completion; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected_stdout,
        "case {tag} stdout mismatch; stderr={stderr}"
    );
}

#[test]
fn run_mode_maybeuninit_ref_array_read_equals_literal() {
    run_ok(
        "ref-array-eq",
        r#"
use std::mem::MaybeUninit;
fn main() {
    let mut result: [MaybeUninit<&i32>; 2] = unsafe { MaybeUninit::uninit().assume_init() };
    result[0] = MaybeUninit::new(&10);
    result[1] = MaybeUninit::new(&20);
    let p: *const [MaybeUninit<&i32>; 2] = &result;
    let arr: [&i32; 2] = unsafe { std::ptr::read(p as *const [&i32; 2]) };
    assert_eq!(arr, [&10, &20]);
    println!("ok");
}
"#,
        "ok\n",
    );
}

#[test]
fn run_mode_maybeuninit_ref_array_read_distinguishes_values() {
    // The same comparison must still decide *against* an
    // array whose pointees differ: the wrapper denotation is
    // a reading of the held reference, not a blanket verdict.
    run_ok(
        "ref-array-ne",
        r#"
use std::mem::MaybeUninit;
fn main() {
    let mut result: [MaybeUninit<&i32>; 2] = unsafe { MaybeUninit::uninit().assume_init() };
    result[0] = MaybeUninit::new(&10);
    result[1] = MaybeUninit::new(&20);
    let p: *const [MaybeUninit<&i32>; 2] = &result;
    let arr: [&i32; 2] = unsafe { std::ptr::read(p as *const [&i32; 2]) };
    assert!(arr != [&10, &21]);
    assert!(arr != [&11, &20]);
    println!("ok");
}
"#,
        "ok\n",
    );
}

#[test]
fn run_mode_collect_array_of_refs_equals_literal() {
    // The target record's own shape: two levels of the
    // `MaybeUninit` collect-array machinery over reference
    // elements, compared against a literal array of arrays.
    run_ok(
        "collect-array-refs",
        r#"
use std::mem::MaybeUninit;
const N: usize = 2;
trait CollectArray<A>: Iterator<Item = A> {
    fn inner_array(&mut self) -> [A; N];
    fn collect_array(&mut self) -> [A; N] {
        let result = self.inner_array();
        assert!(self.next().is_none());
        result
    }
}
impl<A, I: ?Sized> CollectArray<A> for I
where
    I: Iterator<Item = A>,
{
    fn inner_array(&mut self) -> [A; N] {
        let mut result: [MaybeUninit<A>; N] = unsafe { MaybeUninit::uninit().assume_init() };
        for (dest, item) in result.iter_mut().zip(self) {
            *dest = MaybeUninit::new(item);
        }
        let temp_ptr: *const [MaybeUninit<A>; N] = &result;
        unsafe { std::ptr::read(temp_ptr as *const [A; N]) }
    }
}
fn main() {
    assert_eq!(
        [[1, 2], [3, 4]]
            .iter()
            .map(|row| row.iter().collect_array())
            .collect_array(),
        [[&1, &2], [&3, &4]]
    );
    println!("ok");
}
"#,
        "ok\n",
    );
}
