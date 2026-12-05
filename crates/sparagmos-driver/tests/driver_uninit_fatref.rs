//! Drop glue over an invalid fat reference: a value
//! `mem::uninitialized` leaves behind for a slice or
//! string reference type, returned through a generic
//! wrapper and dropped unread at the end of the call
//! statement.
//!
//! Without strict initialisation checks, producing an
//! uninitialised `&[u8]` or `&str` does not panic (the
//! shape `tests/ui/intrinsics/panic-uninitialized-zeroed.rs`
//! exercises in its default revision): the caller drops
//! the returned value, and the drop glue enumerates the
//! fat reference's elements to find the slice's own glue.
//! The value's two words are the uninitialised fill, so
//! neither word is a pointer or a count any construction
//! recorded.
//!
//! The storage-less slice reading (the elided-store
//! reading a fat pointer whose base denotes no storage
//! receives) took the length word as a count of
//! stored-nowhere elements for any bare address with no
//! storage behind it, and materialising that many slots
//! for the fill word's count (0x0101010101010101 elements)
//! aborted the host process. The reading now requires
//! the canonical dangling address -- the element
//! alignment itself, the address the memory model serves
//! every zero-sized allocation -- so an invalid fat
//! reference declines to the resolution error it
//! reported before, the glue finds nothing to run, and
//! the guest survives. The genuine storage-less buffer
//! (a macro-built zero-sized vector's snapshot) keeps
//! reading through the same arm; the last test pins it
//! from that side.
//!
//! The MIR sysroot is a host artifact, not a repo one:
//! the tests locate it through `SPARAGMOS_MIR_SYSROOT`,
//! falling back to `~/sysroot-mir-1.100.0-rel`, and skip
//! when it is absent (CI has none, and its behaviour
//! must stay the default one). The default-configuration
//! tests need no sysroot and always run.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

/// Fixture directories this test process created under
/// the system temp directory, removed when the process
/// exits.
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
        "sparagmos-driver-uninitfatref-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

/// The MIR sysroot to test against, when this host has
/// one.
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

fn run_driver(src: &Path, extra: &[&str], stdin_bytes: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .args(extra)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to run sparagmos-driver");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(stdin_bytes)
        .unwrap();
    drop(child.stdin.take());
    child.wait_with_output().expect("failed to run sparagmos-driver")
}

fn assert_run(tag: &str, out: &Output, code: i32, stdout: &str, stderr: &str) {
    assert_eq!(
        out.status.code(),
        Some(code),
        "guest {tag} exited wrong: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        stdout,
        "guest {tag} printed the wrong stdout"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        stderr,
        "guest {tag} printed the wrong stderr"
    );
}

/// Run `src` in the default configuration and require
/// the exact exit code and stream contents.
fn assert_default_run(tag: &str, src: &str, code: i32, stdout: &str, stderr: &str) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_run(tag, &out, code, stdout, stderr);
}

/// Run `src` under the MIR sysroot and require the exact
/// exit code and stream contents. Skips (returns) when
/// the host has no MIR sysroot.
fn assert_mir_run(tag: &str, src: &str, code: i32, stdout: &str, stderr: &str) {
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
        &[],
    );
    assert_run(tag, &out, code, stdout, stderr);
}

fn assert_both(tag: &str, src: &str, stdout: &str) {
    assert_default_run(tag, src, 0, stdout, "");
    assert_mir_run(tag, src, 0, stdout, "");
}


#[test]
fn uninit_slice_ref_return_dropped() {
    assert_both(
        "uninitfatref-slice",
        r#"fn run_op<T>(op: impl FnOnce() -> T) {
    op();
}
fn main() {
    unsafe {
        run_op(|| std::mem::uninitialized::<&[u8]>());
    }
    println!("survived");
}
"#,
        "survived\n",
    );
}

#[test]
fn uninit_str_ref_return_dropped() {
    assert_both(
        "uninitfatref-str",
        r#"fn run_op<T>(op: impl FnOnce() -> T) {
    op();
}
fn main() {
    unsafe {
        run_op(|| std::mem::uninitialized::<&str>());
    }
    println!("survived");
}
"#,
        "survived\n",
    );
}

#[test]
fn uninit_fat_refs_dropped_in_sequence() {
    assert_both(
        "uninitfatref-sequence",
        r#"fn run_op<T>(op: impl FnOnce() -> T) {
    op();
}
fn main() {
    unsafe {
        run_op(|| std::mem::uninitialized::<&[u8]>());
        run_op(|| std::mem::uninitialized::<&str>());
    }
    println!("survived");
}
"#,
        "survived\n",
    );
}

#[test]
fn storage_less_zst_slice_still_reads() {
    assert_both(
        "uninitfatref-genuine",
        r#"struct Z;
fn main() {
    let v = vec![Z, Z, Z, Z, Z];
    println!("slice len {}", v.as_slice().len());
    let w = vec![(); 4];
    println!("unit len {}", w.len());
    let b: Box<[Z]> = vec![Z, Z, Z].into_boxed_slice();
    println!("boxed len {}", b.len());
    drop(b);
    println!("done");
}
"#,
        "slice len 5\nunit len 4\nboxed len 3\ndone\n",
    );
}
