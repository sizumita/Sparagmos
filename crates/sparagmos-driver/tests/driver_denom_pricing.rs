//! Sequence accesses whose element size differs from the
//! element block's own width (the denomination defect):
//! a byte-granularity sequence over a wider element block
//! (a `Vec<u64>` buffer read as bytes) was composed in the
//! block's element units, so its steps landed one block
//! element apart where they meant one access element --
//! the third byte of a `[u8; 8]` read over a two-element
//! buffer already stood past the buffer's end and read as
//! uninitialised. The shared judgement in
//! `seq_element_target` now prices such an access in
//! bytes outright when the block's stored elements can
//! serve the byte pricing (see `seq_byte_denom_storage`).
//!
//! These tests run under a MIR sysroot (`--mir-sysroot`),
//! where `ptr::read` and the copy intrinsics execute from
//! std's own MIR and reach the sequence machinery. The
//! MIR sysroot is a host artifact, not a repo one: the
//! tests locate it through `SPARAGMOS_MIR_SYSROOT`,
//! falling back to `~/sysroot-mir-1.100.0-rel`, and skip
//! when it is absent (CI has none, and its behaviour must
//! stay the default one).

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

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-denom-pricing-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

/// The MIR sysroot to test against, when this host has one.
fn mir_sysroot() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("SPARAGMOS_MIR_SYSROOT") {
        let path = PathBuf::from(path);
        if path.is_dir() {
            return Some(path);
        }
    }
    let home = std::env::var("HOME").ok()?;
    let path = PathBuf::from(home).join("sysroot-mir-1.100.0-rel");
    path.is_dir().then_some(path)
}

fn run_driver(src: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .args(extra)
        .output()
        .expect("failed to run sparagmos-driver")
}

/// Run `src` under the MIR sysroot and require success with
/// exactly `expected` on stdout. Skips (returns) when the
/// host has no MIR sysroot.
fn assert_mir_output(tag: &str, src: &str, expected: &str) {
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "guest {tag} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "guest {tag} printed the wrong text"
    );
}

/// The pin: a `[u8; 8]` read over a `Vec<u64>` buffer.
/// The byte sequence's third step stood at element index
/// 2 of a two-element buffer and the read stopped as
/// uninitialised; priced in bytes, the chunks are the
/// elements' little-endian images.
#[test]
fn byte_read_over_u64_buffer() {
    assert_mir_output(
        "byte-read-u64",
        r#"fn main() {
    let v: Vec<u64> = vec![10, 20];
    let read0: u64 = unsafe { std::ptr::read(v.as_ptr()) };
    println!("read0: {}", read0);
    let read1: u64 = unsafe { std::ptr::read(v.as_ptr().add(1)) };
    println!("read1: {}", read1);
    let p = v.as_ptr() as *const [u8; 8];
    let chunk: [u8; 8] = unsafe { std::ptr::read(p) };
    println!("chunk: {} {} {} {}", chunk[0], chunk[1], chunk[2], chunk[3]);
    let chunk2: [u8; 8] = unsafe { std::ptr::read(p.add(1)) };
    println!("chunk2: {} {}", chunk2[0], chunk2[1]);
    println!("vec: {} {}", v[0], v[1]);
}
"#,
        "read0: 10\nread1: 20\nchunk: 10 0 0 0\nchunk2: 20 0\nvec: 10 20\n",
    );
}

/// A byte copy over an `i32` buffer whose denomination a
/// typed element copy established first: the copy's byte
/// steps are priced in bytes, not in the buffer's
/// elements.
#[test]
fn byte_copy_over_i32_buffer() {
    assert_mir_output(
        "byte-copy-i32",
        r#"fn main() {
    let a: Vec<i32> = (0..100).collect();
    let mut c: Vec<i32> = vec![0; 100];
    unsafe {
        std::ptr::copy_nonoverlapping(a.as_ptr(), c.as_mut_ptr(), 100);
        std::ptr::copy_nonoverlapping(
            a.as_ptr() as *const u8,
            c.as_mut_ptr() as *mut u8,
            400,
        );
    }
    println!("c0={} c50={} c99={}", c[0], c[50], c[99]);
}
"#,
        "c0=0 c50=50 c99=99\n",
    );
}

/// The write side: bytes copied into a `u64` buffer land
/// at their byte positions, so the elements read back are
/// the values the bytes compose.
#[test]
fn byte_copy_into_u64_buffer() {
    assert_mir_output(
        "byte-copy-into-u64",
        r#"fn main() {
    let mut v: Vec<u64> = vec![0, 0];
    let bytes: [u8; 16] = [1, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0];
    unsafe {
        std::ptr::copy_nonoverlapping(v.as_ptr(), v.as_mut_ptr(), 2);
        std::ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            v.as_mut_ptr() as *mut u8,
            16,
        );
    }
    println!("v0={} v1={}", v[0], v[1]);
}
"#,
        "v0=1 v1=2\n",
    );
}

/// The wider direction: `u64` chunks copied over an `i32`
/// buffer keep the buffer's contents exactly (the typed
/// wide accesses the element paths price), guarding the
/// denomination judgement against re-denominating an
/// access the element paths already price correctly.
#[test]
fn wide_chunk_copy_over_i32_buffer() {
    assert_mir_output(
        "wide-chunk-i32",
        r#"fn main() {
    let a: Vec<i32> = (0..100).collect();
    let mut b: Vec<i32> = vec![0; 100];
    unsafe {
        std::ptr::copy_nonoverlapping(a.as_ptr(), b.as_mut_ptr(), 100);
        std::ptr::copy_nonoverlapping(
            a.as_ptr() as *const u64,
            b.as_mut_ptr() as *mut u64,
            50,
        );
    }
    println!("b0={} b1={} b50={} b99={}", b[0], b[1], b[50], b[99]);
}
"#,
        "b0=0 b1=1 b50=50 b99=99\n",
    );
}

/// The chunk walk over two `i32` buffers, end to end:
/// swapped chunks land at the positions they name.
#[test]
fn swap_chunk_shape_over_i32_buffers() {
    assert_mir_output(
        "swap-chunk-i32",
        r#"fn main() {
    let mut a: Vec<i32> = (1000..1100).collect();
    let mut b: Vec<i32> = (0..100).collect();
    unsafe {
        std::ptr::swap_nonoverlapping(a.as_mut_ptr(), b.as_mut_ptr(), 100);
    }
    println!("a0={} a50={} a99={}", a[0], a[50], a[99]);
    println!("b0={} b50={} b99={}", b[0], b[50], b[99]);
}
"#,
        "a0=0 a50=50 a99=99\nb0=1000 b50=1050 b99=1099\n",
    );
}
