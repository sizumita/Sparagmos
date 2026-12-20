//! The std/sys leaf claims, end to end in the default
//! configuration: leaves of the std/sys layer (and one
//! libc leaf reached through a support crate's
//! re-export) whose bodies the shipped rlibs do not
//! encode -- a non-generic, non-`#[inline]` library
//! function has no MIR in the rmeta -- so no converted
//! body can be collected for them, while the
//! runtime-support registry's claim families for their
//! own modules covered their sibling leaves
//! (`std::sys::fs::metadata` and the FsSys family,
//! `core::slice::memchr::memchr` / `memrchr`, the
//! `libc::*` descriptor family) and not them. Each
//! leaf is now served by its family's claim with the
//! leaf's own semantics:
//!
//! - `std::sys::fs::exists` joins the FsSys family:
//!   the host metadata judged by kind (a success is
//!   `true`, a `NotFound` failure is `false`, any
//!   other failure is the error itself), which is the
//!   leaf's own body over `fs::metadata`.
//! - `core::slice::memchr::memrchr_aligned`, the
//!   non-`#[inline]` delegate `memrchr` itself calls,
//!   carries the `Memchr` claim: the same linear scan
//!   with the same signature and result.
//! - `std::sys::pipe::unix::pipe` is claimed: a host
//!   pipe whose ends enter the file table, answered
//!   as the sys layer's `FileDesc` pair over the
//!   table ids, the shape `std::io::pipe`'s collected
//!   body wraps into `PipeReader` / `PipeWriter`.
//! - `libc::umask` joins the libc sys family: the
//!   host process's mask is set and the previous mask
//!   answered, the mask being process state the
//!   guest's children inherit from the process that
//!   starts them. The guest reaches it through a
//!   support crate's `libc` module, the re-export
//!   spelling under which run-make recipes name it
//!   (`run_make_support::libc::umask`); the registry's
//!   qualified lookup strips the leading segment, so
//!   the plain `libc::umask` registration serves it.
//!
//! The guests pin the demand (each stops with
//! `Call to <leaf> (no converted body)` without its
//! claim) and the guest-visible behaviour of each
//! served leaf.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-stdsys-leaf-{}-{}",
        std::process::id(),
        tag
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

fn fixture(dir: &Path, name: &str, src: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, src).unwrap();
    path
}

/// Run the driver in run mode on `src` with the
/// scratch directory as working directory, in the
/// default configuration (a MIR sysroot from the
/// environment is removed: these pins judge the
/// default configuration's claims).
fn run_driver(cwd: &Path, src: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .args(extra)
        .current_dir(cwd)
        .env_remove("SPARAGMOS_MIR_SYSROOT")
        .output()
        .expect("failed to run sparagmos-driver")
}

fn assert_guest_output(tag: &str, src: &str, extra: &[&str], expected: &str) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&dir, &guest, extra);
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

const EXISTS_GUEST: &str = r#"
fn main() {
    std::fs::write("present.txt", b"x").unwrap();
    println!("fs-exists-present: {:?}", std::fs::exists("present.txt"));
    println!("fs-exists-missing: {:?}", std::fs::exists("missing.txt"));
    println!(
        "try-present: {:?}",
        std::path::Path::new("present.txt").try_exists()
    );
    println!(
        "try-missing: {:?}",
        std::path::Path::new("missing.txt").try_exists()
    );
    // A path through a regular file: the metadata
    // call fails with ENOTDIR, whose kind is not
    // NotFound, so both spellings surface the error
    // rather than answering false -- the leaf's own
    // judgement, not a blanket false.
    println!(
        "fs-exists-notdir: {:?}",
        std::fs::exists("present.txt/child").map_err(|e| e.kind())
    );
    println!(
        "try-notdir: {:?}",
        std::path::Path::new("present.txt/child")
            .try_exists()
            .map_err(|e| e.kind())
    );
}
"#;

#[test]
fn stdsys_leaf_fs_exists() {
    assert_guest_output(
        "exists",
        EXISTS_GUEST,
        &[],
        "fs-exists-present: Ok(true)\n\
         fs-exists-missing: Ok(false)\n\
         try-present: Ok(true)\n\
         try-missing: Ok(false)\n\
         fs-exists-notdir: Err(NotADirectory)\n\
         try-notdir: Err(NotADirectory)\n",
    );
}

const MEMCHR_GUEST: &str = r#"
fn naive_rfind(hay: &[u8], needle: u8) -> Option<usize> {
    let mut i = hay.len();
    while i > 0 {
        i -= 1;
        if hay[i] == needle {
            return Some(i);
        }
    }
    None
}

fn main() {
    // A haystack long enough that the aligned scan
    // engages, with the needle at the start of a
    // word, inside a middle word, in the tail, and
    // absent. The char searcher's backward step is
    // the caller of `memrchr_aligned`; every answer
    // is checked against the naive scan.
    let text = "0123456789abcdef0123456789abcdef0123456789";
    for needle in [b'0', b'5', b'd', b'9', b'z'] {
        let expected = naive_rfind(text.as_bytes(), needle);
        let got = text.rfind(needle as char);
        assert_eq!(got, expected, "rfind {needle}");
        println!("rfind-{}: {:?}", needle as char, got);
    }
    let s = "abcabcabc";
    println!("rfind-char: {:?}", s.rfind('b'));
    println!("rsplit-char: {:?}", s.rsplit('b').collect::<Vec<_>>());
    println!("memchr-ok");
}
"#;

#[test]
fn stdsys_leaf_memrchr_aligned() {
    assert_guest_output(
        "memchr",
        MEMCHR_GUEST,
        &[],
        "rfind-0: Some(32)\n\
         rfind-5: Some(37)\n\
         rfind-d: Some(29)\n\
         rfind-9: Some(41)\n\
         rfind-z: None\n\
         rfind-char: Some(7)\n\
         rsplit-char: [\"c\", \"ca\", \"ca\", \"a\"]\n\
         memchr-ok\n",
    );
}

const PIPE_GUEST: &str = r#"
fn main() {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    drop(writer);
    // A second pair dropped in the opposite order:
    // both ends' drops run the descriptor close over
    // the table ids the claim registered.
    let (reader2, writer2) = std::io::pipe().unwrap();
    drop(writer2);
    drop(reader2);
    println!("pipe-ok");
}
"#;

#[test]
fn stdsys_leaf_sys_pipe() {
    assert_guest_output("pipe", PIPE_GUEST, &[], "pipe-ok\n");
}

const UMASK_SUPPORT: &str = r#"
pub mod libc {
    extern "C" {
        pub fn umask(mask: u32) -> u32;
    }
}
"#;

const UMASK_GUEST: &str = r#"
extern crate support;
use std::os::unix::fs::PermissionsExt;

fn mode(path: &str) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn main() {
    // Set a known mask first so the previous-mask
    // answer of the second call is pinned, then
    // check the mask's effect on the guest's own
    // file creations: 0o666 & !0o077 and 0o666 &
    // !0o022, the host creations the mask governs.
    unsafe { support::libc::umask(0o077) };
    std::fs::write("masked.txt", b"x").unwrap();
    let prev = unsafe { support::libc::umask(0o022) };
    std::fs::write("plain.txt", b"x").unwrap();
    println!("prev: {prev:o}");
    println!("masked: {:o}", mode("masked.txt"));
    println!("plain: {:o}", mode("plain.txt"));
}
"#;

#[test]
fn stdsys_leaf_libc_umask() {
    let dir = temp_dir("umask");
    let support = fixture(&dir, "support.rs", UMASK_SUPPORT);
    let guest = fixture(&dir, "guest.rs", UMASK_GUEST);
    let aux = format!("support={}", support.display());
    let out = run_driver(&dir, &guest, &["--aux", &aux]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "guest umask failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "prev: 77\nmasked: 600\nplain: 644\n",
        "guest umask printed the wrong text"
    );
}
