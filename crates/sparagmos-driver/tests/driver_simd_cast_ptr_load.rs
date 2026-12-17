//! Regression battery: SIMD vector loads and stores
//! through a pointer cast from a byte array's element
//! pointer -- the shape `aho_corasick`'s teddy search
//! presents (`SearcherT::find` loads its masks through
//! `_mm256_load_si256` over a `*const u8` cast to
//! `*const __m256i`), through which the
//! `crate-loading-multiple-candidates` and
//! `duplicate-dependency` run-make recipes stopped.
//!
//! The load's dereference place carries the stored
//! projection `[Index(0), View(__m256i)]` over the
//! `[u8; 32]` birth storage: the element step that formed
//! the pointer, then the denomination step the cast to
//! the vector pointer recorded. Two declines compounded:
//!
//! * The foreign byte view's span pricing declined any
//!   stored projection carrying a denomination step, so
//!   the view never served the access and the ordinary
//!   structural read applied the element step alone,
//!   returning element 0 -- an unsigned integer where the
//!   assignment expects the vector ADT. The cure admits
//!   the one denomination step that prices itself: a
//!   trailing step naming the accessing type, which
//!   contributes no offset and names the access's own
//!   extent, so the prefix prices through the birth type
//!   and the fit check prices the pointee. A denomination
//!   step anywhere else, or naming any other type, keeps
//!   the decline -- the out-of-extent guest below pins
//!   that the fit check still refuses a read the birth
//!   storage cannot hold.
//! * With the span priced, the byte construction spliced
//!   the gathered bytes into the vector skeleton, whose
//!   single field is an array held unwritten, and the
//!   splice declined an unwritten aggregate. The cure
//!   gives an unwritten slot under a sequence or field
//!   layout the layout's element form, every element
//!   unwritten -- the aggregate form of the zero-storage
//!   convention the scalar splice already keeps.
//! * Over a haystack carried as a value (a `&str`
//!   argument's data), the load's target is the value
//!   itself, and the view refused value targets at every
//!   gate: no birth type, no span, no root value. The
//!   cure denominates a fat reference's base when it is
//!   a tuple of plain byte scalars -- the byte array of
//!   its length, the denomination an element block of
//!   plain byte scalars already takes -- prices the
//!   target's projection like any other target kind's,
//!   and reads the root from the base value itself.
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
        "sparagmos-driver-simdcastptr-{}-{tag}",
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

/// Run `src` in both configurations and require the
/// driver's stop: exit code 2, empty stdout, and stderr
/// opening with the stop line.
fn assert_stop_both(tag: &str, src: &str, stop_prefix: &str) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let check = |label: &str, out: &Output| {
        assert_eq!(
            out.status.code(),
            Some(2),
            "guest {label} exited wrong: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "",
            "guest {label} printed on stdout"
        );
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(
            stderr.starts_with(stop_prefix),
            "guest {label} changed its stop: {stderr}"
        );
    };
    let out = run_driver(&guest, &[], &[]);
    check(&format!("{tag}/default"), &out);
    let Some(out) = run_mir(&guest) else {
        return;
    };
    check(&format!("{tag}/mir"), &out);
}

/// The aligned and unaligned 256-bit loads through a
/// pointer cast from a byte array's element pointer:
/// both read the whole array as the vector, where the
/// read used to return element 0 and stop the assignment
/// that stores the loaded vector.
#[test]
fn simd_load_through_byte_ptr_cast() {
    assert_both(
        "load-through-cast",
        r#"#![feature(portable_simd)]
use std::arch::x86_64::*;
fn main() {
    unsafe {
        let mut b = [0u8; 32];
        for i in 0..32 {
            b[i] = (i + 1) as u8;
        }
        let v = _mm256_load_si256(b.as_ptr() as *const __m256i);
        let mut out = [0u8; 32];
        _mm256_storeu_si256(out.as_mut_ptr() as *mut __m256i, v);
        let aligned: u32 = out.iter().map(|x| *x as u32).sum();
        println!("aligned: {aligned}");
        let w = _mm256_loadu_si256(b.as_ptr() as *const __m256i);
        let mut out2 = [0u8; 32];
        _mm256_storeu_si256(out2.as_mut_ptr() as *mut __m256i, w);
        let unaligned: u32 = out2.iter().map(|x| *x as u32).sum();
        println!("unaligned: {unaligned}");
    }
}
"#,
        0,
        "aligned: 528\nunaligned: 528\n",
        "",
    );
}

/// The write side of the same shape: a vector stored
/// through a pointer cast from a byte array's element
/// pointer lands in the array's bytes, at both the
/// 256-bit and the 128-bit widths.
#[test]
fn simd_store_through_byte_ptr_cast() {
    assert_both(
        "store-through-cast",
        r#"#![feature(portable_simd)]
use std::arch::x86_64::*;
fn main() {
    unsafe {
        let mut out = [0u8; 32];
        let v = _mm256_set1_epi8(9);
        _mm256_store_si256(out.as_mut_ptr() as *mut __m256i, v);
        let sum: u32 = out.iter().map(|b| *b as u32).sum();
        println!("{sum}");
        let b: [u8; 16] = [3; 16];
        let w = _mm_load_si128(b.as_ptr() as *const __m128i);
        let mut ob = [0u8; 16];
        _mm_store_si128(ob.as_mut_ptr() as *mut __m128i, w);
        let s2: u32 = ob.iter().map(|x| *x as u32).sum();
        println!("{s2}");
    }
}
"#,
        0,
        "288\n48\n",
        "",
    );
}

/// Run `src` in the default configuration only and
/// require the exact exit code and stream contents.
fn assert_default(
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
}

/// The same load over a haystack carried as a value: a
/// `&str` argument's data is a fat reference whose
/// pointee is the string's own byte value, and the load
/// at a displaced position inside it resolves to that
/// value as its target. The byte view serves it from
/// the value itself, denominated as the byte array of
/// its length -- the shape a pattern search over a
/// string presents (the teddy search inside the
/// recipes' stderr matching). Default configuration
/// only: under the MIR sysroot the executing bodies
/// are std's own, the string's buffer is an allocation
/// rather than a carried value, and the load presents
/// through the allocation model instead -- a different
/// shape this battery does not pin.
#[test]
fn simd_load_through_value_carried_str() {
    assert_default(
        "load-value-carried-str",
        r#"#![feature(portable_simd)]
use std::arch::x86_64::*;
unsafe fn scan(hay: &str) -> u32 {
    unsafe {
        let b = hay.as_bytes();
        let p = b.as_ptr().add(32) as *const __m256i;
        let v = _mm256_load_si256(p);
        let mut out = [0u8; 32];
        _mm256_storeu_si256(out.as_mut_ptr() as *mut __m256i, v);
        out.iter().map(|x| *x as u32).sum()
    }
}
fn main() {
    let s = String::from("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef");
    println!("{}", unsafe { scan(&s) });
}
"#,
        0,
        "2244\n",
        "",
    );
}

/// A vector read the birth storage cannot hold -- a
/// 32-byte vector at offset 16 of a 32-byte array -- is
/// not the byte view's to serve: the fit check declines,
/// the ordinary path judges the read, and the run stops
/// as it did before the trailing denomination step was
/// admitted.
#[test]
fn simd_load_past_extent_still_stops() {
    assert_stop_both(
        "load-past-extent",
        r#"#![feature(portable_simd)]
use std::arch::x86_64::*;
fn main() {
    unsafe {
        let b: [u8; 32] = [7; 32];
        let p = b.as_ptr().add(16) as *const __m256i;
        let v = _mm256_load_si256(p);
        let mut out = [0u8; 32];
        _mm256_storeu_si256(out.as_mut_ptr() as *mut __m256i, v);
        println!("{}", out[0]);
    }
}
"#,
        "sparagmos-driver run: unsupported: type mismatch in assignment: \
         expected Adt(\"std::arch::x86_64::__m256i\"), found unsigned integer\n",
    );
}
