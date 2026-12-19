//! `ptr_offset_from` between pointers into different
//! allocations: build small fixture programs in a temp dir,
//! execute them with `sparagmos-driver run`, and check the
//! exit-code contract (0 = normal termination, 101 = guest
//! panic, 2 = could not convert/execute, with the reason on
//! stderr).
//!
//! Two pointers that share no base reading -- pointers into
//! two separately allocated buffers are the shape libtest's
//! harness and the teddy mask builders measure -- have no
//! structural distance, but both carry the canonical address
//! the address model assigns their storage, and the guest's
//! own address arithmetic (the casts to `usize`) observes
//! exactly those addresses. The distance is therefore the
//! address difference in element units, the arithmetic the
//! native execution performs for any two pointers the guest
//! forms.
//!
//! The controls pin the fallback's edges: a distance to or
//! from the null pointer is never served (the operand's
//! dereference faults as a guest memory fault, exactly as
//! on the base build), and a byte difference that is not a
//! whole number of elements still stops rather than
//! truncating.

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
        "sparagmos-driver-ptr-offset-from-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

fn run_ok(tag: &str, name: &str, src: &str) {
    let dir = temp_dir(tag);
    let path = fixture(&dir, name, src);
    let out = run_driver(&path);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "fixture must run to completion; stderr={stderr}"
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

/// The cross-allocation distance: two separately allocated
/// buffers share no base reading, so before the fix the run
/// stopped with "ptr_offset_from between unrelated pointers
/// is not runtime-supported". The guest checks the served
/// distance against the address difference it computes
/// itself from the pointers' own integer casts, in both
/// directions and in the unsigned form.
#[test]
fn offset_from_across_allocations_matches_the_address_difference() {
    run_ok(
        "across-allocations",
        "across_allocations.rs",
        r#"fn main() {
    let a = vec![10u32, 20, 30, 40];
    let b = vec![50u32, 60, 70, 80];
    let pa = a.as_ptr();
    let pb = b.as_ptr();
    // The signed distance is the address difference in
    // element units, in whichever direction it is taken.
    let bytes = (pb as usize).wrapping_sub(pa as usize);
    let d = unsafe { pb.offset_from(pa) };
    assert_eq!(d, (bytes as isize) / 4);
    let back = unsafe { pa.offset_from(pb) };
    assert_eq!(back, -d);
    // The unsigned form agrees on the ordered pair.
    let (hi, lo) = if (pb as usize) >= (pa as usize) {
        (pb, pa)
    } else {
        (pa, pb)
    };
    let u = unsafe { hi.offset_from_unsigned(lo) };
    assert_eq!(u, ((hi as usize) - (lo as usize)) / 4);
}
"#,
    );
}

/// Control: a distance within one allocation keeps its
/// exact structural reading.
#[test]
fn offset_from_within_one_allocation_stays_exact() {
    run_ok(
        "within-allocation",
        "within_allocation.rs",
        r#"fn main() {
    let a = [10u32, 20, 30, 40, 50];
    let base = a.as_ptr();
    let third = unsafe { base.add(2) };
    assert_eq!(unsafe { third.offset_from(base) }, 2);
    assert_eq!(unsafe { third.offset_from_unsigned(base) }, 2);
    assert_eq!(unsafe { base.offset_from(third) }, -2);
}
"#,
    );
}

/// Control: a distance to or from the null pointer is
/// never served a number. The builtin resolves its operands
/// through their targets, and the null target's resolution
/// is a guest memory fault -- the native outcome -- so the
/// run dies as a guest crash, exactly as it does on the
/// base build; the address fallback never sees the operand.
#[test]
fn offset_from_null_still_faults() {
    let dir = temp_dir("null-distance");
    let path = fixture(
        &dir,
        "null_distance.rs",
        r#"fn main() {
    let a = [1u32, 2, 3];
    let p = a.as_ptr();
    let n: *const u32 = std::ptr::null();
    let d = unsafe { p.offset_from(n) };
    println!("{d}");
}
"#,
    );
    let out = run_driver(&path);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(139),
        "fixture must die as a guest crash; stderr={stderr}"
    );
    assert!(
        stderr.contains("segfault"),
        "the crash must be the null dereference fault; stderr={stderr}"
    );
}

/// Control: a byte difference that is not a whole number
/// of elements denotes no element distance and still
/// stops, rather than truncating. One pointer is displaced
/// one byte into its own allocation, so the difference of
/// the two addresses is one byte off an element boundary
/// however the allocations are placed.
#[test]
fn offset_from_non_element_multiple_still_stops() {
    run_stops(
        "non-element-multiple",
        "non_element_multiple.rs",
        r#"fn main() {
    let a = vec![1u32, 2, 3];
    let b = vec![4u32, 5, 6];
    let pa = a.as_ptr();
    let pb = (b.as_ptr() as *const u8).wrapping_add(1) as *const u32;
    let d = unsafe { pb.offset_from(pa) };
    println!("{d}");
}
"#,
        "ptr_offset_from between unrelated pointers is not runtime-supported",
    );
}
