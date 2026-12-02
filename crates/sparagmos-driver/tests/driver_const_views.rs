//! Partial views of value-tree constants, end to end:
//! a partial view of a constant aggregate (a subslice of
//! a byte-string constant, an element reference into it,
//! an element reference into an array constant) denotes
//! a position in the parent value, so a pointer formed
//! over the view prices as the parent's address plus the
//! displacement -- natively, the whole and the part are
//! one allocation. The guests print address differences
//! against the whole constant's data pointer, which a
//! native run fixes at the element offsets; the driver
//! must print the same differences.
//!
//! A range window over an array constant is the same
//! family one form over: a byte-array constant
//! materialises as its bare `Bytes` value, and the
//! modelled `Index` claim hands that value over with no
//! reference form around it, so the window's base is the
//! value itself entered by the subslice step. The
//! element-reference spellings over a slice constant
//! formed through std's real `Index` body under the MIR
//! sysroot belong here too: they price through the same
//! address resolution the claim path uses.
//!
//! The second surface is a byte-string constant reaching
//! an operation in its bare `Bytes` form: `read_line`
//! over a `BufReader<Cursor<&[u8]>>` whose cursor type is
//! spelled out (so the byte string arrives as a constant
//! of the annotated type) asks for the pointee metadata
//! of the constant before any claim is consulted, and
//! the metadata of a byte value is its length.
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
        "sparagmos-driver-const-views-{}-{tag}",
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

/// The subslice spellings over a byte-string slice
/// constant: every window's data pointer against the
/// whole constant's, plus the window's bytes read back
/// through the view.
const SUBSLICE_GUEST: &str = r#"const S: &[u8] = b"0123456789abcdef";
fn main() {
    let w = S.as_ptr() as i64;
    println!("full={}", S[0..16].as_ptr() as i64 - w);
    println!("from0={}", S[0..9].as_ptr() as i64 - w);
    println!("part={}", S[7..9].as_ptr() as i64 - w);
    println!("add7={}", unsafe { S.as_ptr().add(7) } as i64 - w);
    println!("bytes={:?}", &S[7..9]);
}
"#;

const SUBSLICE_STDOUT: &str = "full=0\nfrom0=0\npart=7\nadd7=7\nbytes=[55, 56]\n";

/// The element-reference spellings over the same
/// constant, through the modelled `Index` claim.
const ELEMENT_GUEST: &str = r#"const S: &[u8] = b"0123456789abcdef";
fn main() {
    let w = S.as_ptr() as i64;
    println!("elem0={}", &S[0] as *const u8 as i64 - w);
    println!("elem7={}", &S[7] as *const u8 as i64 - w);
    println!("index={}", S[7..9].as_ptr() as i64 - w);
}
"#;

const ELEMENT_STDOUT: &str = "elem0=0\nelem7=7\nindex=7\n";

/// Element references into an array constant: the place
/// projection path, in both configurations.
const ARRAY_GUEST: &str = r#"const A: [u8; 16] = *b"0123456789abcdef";
fn main() {
    let w = A.as_ptr() as i64;
    println!("aelem0={}", &A[0] as *const u8 as i64 - w);
    println!("aelem7={}", &A[7] as *const u8 as i64 - w);
}
"#;

const ARRAY_STDOUT: &str = "aelem0=0\naelem7=7\n";

/// The range-window spellings over an array constant:
/// every window's data pointer against the whole
/// constant's, plus the window's bytes read back through
/// the view. The constant materialises as its bare byte
/// value, so the window's base is that value itself.
const ARRAY_SUBSLICE_GUEST: &str = r#"const A: [u8; 16] = *b"0123456789abcdef";
fn main() {
    let w = A.as_ptr() as i64;
    println!("full={}", A[0..16].as_ptr() as i64 - w);
    println!("from0={}", A[0..9].as_ptr() as i64 - w);
    println!("sub={}", A[7..9].as_ptr() as i64 - w);
    println!("bytes={:?}", &A[7..9]);
}
"#;

const ARRAY_SUBSLICE_STDOUT: &str = "full=0\nfrom0=0\nsub=7\nbytes=[55, 56]\n";

/// The annotated-cursor `read_line`: the byte-string
/// constant reaches the read machinery as a bare byte
/// value whose metadata the run needs before any claim.
const READLINE_GUEST: &str = r#"use std::io::{BufRead, BufReader};
fn main() {
    let annotated: std::io::Cursor<&[u8]> = std::io::Cursor::new(b"annot\nated\n");
    let mut r = BufReader::new(annotated);
    let mut line = String::new();
    let n = r.read_line(&mut line).unwrap();
    println!("n={} {:?}", n, line);
    let mut line2 = String::new();
    let n2 = r.read_line(&mut line2).unwrap();
    println!("n={} {:?}", n2, line2);
}
"#;

const READLINE_STDOUT: &str = "n=6 \"annot\\n\"\nn=5 \"ated\\n\"\n";

#[test]
fn const_subslice_addresses_default_config() {
    assert_default_run("subslice-default", SUBSLICE_GUEST, 0, SUBSLICE_STDOUT, "");
}

#[test]
fn const_subslice_addresses_mir_sysroot() {
    assert_mir_run("subslice-mir", SUBSLICE_GUEST, 0, SUBSLICE_STDOUT, "");
}

#[test]
fn const_element_addresses_default_config() {
    assert_default_run("element-default", ELEMENT_GUEST, 0, ELEMENT_STDOUT, "");
}

#[test]
fn const_element_addresses_mir_sysroot() {
    assert_mir_run("element-mir", ELEMENT_GUEST, 0, ELEMENT_STDOUT, "");
}

#[test]
fn const_array_subslice_addresses_default_config() {
    assert_default_run(
        "array-subslice-default",
        ARRAY_SUBSLICE_GUEST,
        0,
        ARRAY_SUBSLICE_STDOUT,
        "",
    );
}

#[test]
fn const_array_subslice_addresses_mir_sysroot() {
    assert_mir_run(
        "array-subslice-mir",
        ARRAY_SUBSLICE_GUEST,
        0,
        ARRAY_SUBSLICE_STDOUT,
        "",
    );
}

#[test]
fn const_array_element_addresses_default_config() {
    assert_default_run("array-default", ARRAY_GUEST, 0, ARRAY_STDOUT, "");
}

#[test]
fn const_array_element_addresses_mir_sysroot() {
    assert_mir_run("array-mir", ARRAY_GUEST, 0, ARRAY_STDOUT, "");
}

#[test]
fn byte_const_read_line_default_config() {
    assert_default_run("readline-default", READLINE_GUEST, 0, READLINE_STDOUT, "");
}

#[test]
fn byte_const_read_line_mir_sysroot() {
    assert_mir_run("readline-mir", READLINE_GUEST, 0, READLINE_STDOUT, "");
}
