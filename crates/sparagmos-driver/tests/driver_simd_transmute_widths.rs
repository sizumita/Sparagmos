//! The `Simd<T, N>` <-> arch-vector transmute family: a
//! `core::core_arch::simd::Simd` value and the arch vector
//! type that wraps the same lanes (`__m128i`, `__m256i`,
//! and their siblings) transmute into each other inside
//! `std::arch` (`Simd::as_m256i`, `__m256i::as_i8x32`, and
//! the rest of the `as_*` cross pairs), and a guest that
//! uses two lane counts of one element type in one program
//! -- the shape the `aho_corasick` teddy search presents,
//! through which six run-make recipes stopped.
//!
//! The defect this battery pins the cure of has one root
//! in two consumers. The instance tables key an ADT
//! instance by its rendered tag, and the rendering carries
//! the type arguments only: the const generic lane count
//! of a `Simd<T, N>` is nowhere in the tag, so two lane
//! counts of one element type share one record, and
//! whichever sibling was recorded stands for both.
//!
//! * Conversion priced the pair from that record: the
//!   16-lane instance read as a 32-lane array (or the
//!   reverse) disagreed in width with the arch vector's
//!   own concrete field, and conversion declined the cast
//!   as an unsupported `Cast Transmute`. The cure is a
//!   judgement in the stream regrouping: when both sides
//!   are one-field array wrappers whose widths disagree
//!   and exactly one side's declared storage field is an
//!   array whose length the type representation does not
//!   carry, that side's count is re-derived from the
//!   other side's width -- the pair is size-equal by the
//!   transmute's own validity, and the carried side's
//!   count is concrete.
//! * The `simd_splat` model priced its lane count from
//!   the same program-wide record, so a splat for the
//!   sibling whose record lost built a vector of the
//!   wrong length, and the (now correctly shaped)
//!   transmute's flattening rejected it. The cure takes
//!   the count first from the executing function's own
//!   recorded instance name -- a `Simd::splat` frame
//!   collected as an instance names the vector itself as
//!   its Self type -- and from the executing body's
//!   recorded instance name for the definition, keeping
//!   the layout reading as the fallback it was.
//!
//! Every expectation below is the native compiler's own
//! output for the same guest (exit code, stdout, and
//! stderr). The MIR sysroot is a host artifact, not a
//! repo one: the tests locate it through
//! `SPARAGMOS_MIR_SYSROOT`, falling back to
//! `~/sysroot-mir-1.100.0-rel`, and skip when it is
//! absent (CI has none, and its behaviour must stay the
//! default one). The default-configuration tests need
//! no sysroot and always run. The guests use the
//! `portable_simd` feature gate, so the driver runs
//! with `RUSTC_BOOTSTRAP=1`.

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
        "sparagmos-driver-simdxmute-{}-{tag}",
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
        .env("RUSTC_BOOTSTRAP", "1")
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

fn run_mir(src: &Path) -> Option<Output> {
    mir_sysroot().map(|sysroot| {
        run_driver(
            src,
            &["--mir-sysroot", sysroot.to_str().unwrap()],
            &[],
        )
    })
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

/// Run `src` in both configurations and require the
/// exact exit code and stream contents; `stderr` names
/// the guest file with the placeholder `{path}`.
fn assert_both(
    tag: &str,
    src: &str,
    code: i32,
    stdout: &str,
    stderr: &str,
) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let stderr = stderr.replace("{path}", &guest.display().to_string());
    let out = run_driver(&guest, &[], &[]);
    assert_run(&format!("{tag}/default"), &out, code, stdout, &stderr);
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_run(&format!("{tag}/mir"), &out, code, stdout, &stderr);
}

/// Both lane counts of one element type in one program,
/// the vectors built from arrays: the `as_m256i` /
/// `as_i8x32` and `as_m128i` / `as_i8x16` transmute pairs
/// convert and run, where conversion used to decline one
/// sibling's pair over the shared instance record.
#[test]
fn simd_arch_transmute_both_widths() {
    assert_both(
        "both-widths-arrays",
        r#"#![feature(portable_simd)]
use std::arch::x86_64::*;
fn main() {
    unsafe {
        let a: __m256i = core::mem::transmute([7i8; 32]);
        let b: __m256i = core::mem::transmute([7i8; 32]);
        let eq = _mm256_cmpeq_epi8(a, b);
        let lanes: [u64; 4] = core::mem::transmute(eq);
        println!("lane0={:x}", lanes[0]);
        let x: __m128i = core::mem::transmute([3i8; 16]);
        let y: __m128i = core::mem::transmute([3i8; 16]);
        let eq128 = _mm_cmpeq_epi8(x, y);
        let l128: [u64; 2] = core::mem::transmute(eq128);
        println!("lane128={:x}", l128[0]);
    }
}
"#,
        0,
        "lane0=ffffffffffffffff\nlane128=ffffffffffffffff\n",
        "",
    );
}

/// The same two widths with the vectors built by the
/// arch `set1` operations, whose `simd_splat` builds the
/// lane tuple: each splat must build its own width's
/// vector, whichever sibling the program-wide record
/// holds. Both orders are pinned, because which sibling
/// loses the record depends on which is priced first.
#[test]
fn simd_splat_both_widths() {
    assert_both(
        "splat-256-first",
        r#"#![feature(portable_simd)]
use std::arch::x86_64::*;
fn main() {
    unsafe {
        let a = _mm256_set1_epi8(5);
        let b = _mm256_set1_epi8(5);
        let eq = _mm256_cmpeq_epi8(a, b);
        let lanes: [u64; 4] = core::mem::transmute(eq);
        println!("lane0={:x}", lanes[0]);
        let x = _mm_set1_epi8(9);
        let y = _mm_set1_epi8(9);
        let eq128 = _mm_cmpeq_epi8(x, y);
        let l128: [u64; 2] = core::mem::transmute(eq128);
        println!("lane128={:x}", l128[0]);
    }
}
"#,
        0,
        "lane0=ffffffffffffffff\nlane128=ffffffffffffffff\n",
        "",
    );
    assert_both(
        "splat-128-first",
        r#"#![feature(portable_simd)]
use std::arch::x86_64::*;
fn main() {
    unsafe {
        let x = _mm_set1_epi8(9);
        let y = _mm_set1_epi8(9);
        let eq128 = _mm_cmpeq_epi8(x, y);
        let l128: [u64; 2] = core::mem::transmute(eq128);
        println!("lane128={:x}", l128[0]);
        let a = _mm256_set1_epi8(5);
        let b = _mm256_set1_epi8(5);
        let eq = _mm256_cmpeq_epi8(a, b);
        let lanes: [u64; 4] = core::mem::transmute(eq);
        println!("lane0={:x}", lanes[0]);
    }
}
"#,
        0,
        "lane128=ffffffffffffffff\nlane0=ffffffffffffffff\n",
        "",
    );
}
