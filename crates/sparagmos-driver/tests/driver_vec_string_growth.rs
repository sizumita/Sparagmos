//! Growth of a string through the vector `String::as_mut_vec`
//! returns, and the reads of the grown string that follow.
//!
//! `String::as_mut_vec` rewrites the receiver storage into
//! the byte vector element form and returns the receiver
//! reference itself: the storage then holds the vector value
//! bare, with no `String` aggregate around it, and vector
//! operations mutate that form in place (a growth replaces
//! it with the sparse form). The string readers coerce the
//! bare form back to text, and the growth itself completes,
//! but a structural walk over the string -- the deref-and-
//! field chain an executed `Display::fmt` body performs,
//! `(*self).vec.buf.ptr` -- judged the wrapper first field
//! step by the aggregate reading: it stepped into the bare
//! vector element 0, and the byte there was then assigned
//! to the buffer pointer local, which the assignment
//! rejected (`expected Adt("std::ptr::NonNull"), found
//! unsigned integer`). Under the MIR sysroot, where the
//! formatting bodies execute, printing a string grown (or
//! merely viewed) through `as_mut_vec` therefore stopped,
//! for every formation: the unchecked wrap, the checked
//! conversion and `String::from` all leave a storage the
//! view rewrites the same way. Growth through `push_str`
//! was unaffected: it never leaves the bare form behind.
//!
//! The fix is in the place walk: a field-0 step at a
//! position whose declared type is a one-field wrapper
//! over a `Vec`, where the storage holds a vector value
//! that is not the wrapper aggregate (whose single field
//! would itself be a vector value), denotes the stored
//! vector itself -- the step does not move, and the type
//! tracking advances to the field type so the following
//! steps enter the vector buffer chain and length slot as
//! they do for an aggregate-held vector. The guests grow
//! strings through `as_mut_vec` by push, by reserve and
//! within spare capacity, across the formations, then read
//! the result back by printing and by byte sums; the
//! one-byte and empty guests pin the element-list shapes
//! the aggregate is told apart by. Expected outputs are
//! the native runs.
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
        "sparagmos-driver-vec-string-growth-{}-{tag}",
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

/// The recorded failure: an unchecked formation grown by
/// one push through `as_mut_vec` (the vector is at
/// capacity, so the push takes the real growth path),
/// then printed and summed.
const MUTVEC_GUEST: &str = r#"fn main() {
    let mut v = unsafe { String::from_utf8_unchecked(vec![97u8, 98, 99, 100]) };
    unsafe { v.as_mut_vec().push(101) };
    let b = v.as_bytes();
    println!("mutvec={} sum={}", v, b.iter().map(|x| *x as u32).sum::<u32>());
}
"#;

const MUTVEC_STDOUT: &str = "mutvec=abcde sum=495\n";

/// The checked formation leaves the abstract string
/// value; the `as_mut_vec` view rewrites it into the
/// same bare form, and the growth stops the same way.
const CHECKED_GUEST: &str = r#"fn main() {
    let mut v = String::from_utf8(vec![97u8, 98, 99, 100]).unwrap();
    unsafe { v.as_mut_vec().push(101) };
    let b = v.as_bytes();
    println!("checked={} sum={}", v, b.iter().map(|x| *x as u32).sum::<u32>());
}
"#;

const CHECKED_STDOUT: &str = "checked=abcde sum=495\n";

/// `String::from` over a byte slice, grown the same way.
const FROM_GUEST: &str = r#"fn main() {
    let mut v = String::from("abcd");
    unsafe { v.as_mut_vec().push(101) };
    let b = v.as_bytes();
    println!("from={} sum={}", v, b.iter().map(|x| *x as u32).sum::<u32>());
}
"#;

const FROM_STDOUT: &str = "from=abcde sum=495\n";

/// A reserve through the view, with no element written:
/// the capacity write alone leaves the sparse form in
/// the storage, and printing already stopped.
const RESERVE_GUEST: &str = r#"fn main() {
    let mut v = unsafe { String::from_utf8_unchecked(vec![97u8, 98, 99, 100]) };
    unsafe { v.as_mut_vec().reserve(10) };
    let b = v.as_bytes();
    println!("reserved-print={} sum={}", v, b.iter().map(|x| *x as u32).sum::<u32>());
}
"#;

const RESERVE_STDOUT: &str = "reserved-print=abcd sum=394\n";

/// A push that fits in spare capacity: no growth runs,
/// only the length write rebuilds the storage form.
const SPARE_GUEST: &str = r#"fn main() {
    let mut bytes = Vec::new();
    bytes.reserve(16);
    bytes.extend_from_slice(&[97u8, 98, 99, 100]);
    let mut v = unsafe { String::from_utf8_unchecked(bytes) };
    unsafe { v.as_mut_vec().push(101) };
    let b = v.as_bytes();
    println!("spare-print={} sum={}", v, b.iter().map(|x| *x as u32).sum::<u32>());
}
"#;

const SPARE_STDOUT: &str = "spare-print=abcde sum=495\n";

/// The view taken and dropped without any mutation: the
/// storage rewrite alone, with the element form still in
/// place, is enough to stop the print.
const VIEW_GUEST: &str = r#"fn main() {
    let mut v = unsafe { String::from_utf8_unchecked(vec![97u8, 98, 99, 100]) };
    let _r = unsafe { v.as_mut_vec() };
    let b = v.as_bytes();
    println!("view={} sum={}", v, b.iter().map(|x| *x as u32).sum::<u32>());
}
"#;

const VIEW_STDOUT: &str = "view=abcd sum=394\n";

/// The one-byte string: the bare element list has a
/// single element, the shape closest to the wrapper
/// aggregate (whose single field is a vector value; a
/// byte element is not).
const ONE_GUEST: &str = r#"fn main() {
    let mut v = unsafe { String::from_utf8_unchecked(vec![120u8]) };
    unsafe { v.as_mut_vec().push(121) };
    let b = v.as_bytes();
    println!("one={} sum={}", v, b.iter().map(|x| *x as u32).sum::<u32>());
}
"#;

const ONE_STDOUT: &str = "one=xy sum=241\n";

/// Growth from the empty string through the view.
const EMPTY_GUEST: &str = r#"fn main() {
    let mut v = String::new();
    unsafe { v.as_mut_vec().push(122) };
    let b = v.as_bytes();
    println!("empty={} sum={}", v, b.iter().map(|x| *x as u32).sum::<u32>());
}
"#;

const EMPTY_STDOUT: &str = "empty=z sum=122\n";

/// Repeated growth through the view, with an indexed
/// read of the grown bytes afterwards.
const MULTI_GUEST: &str = r#"fn main() {
    let mut v = unsafe { String::from_utf8_unchecked(vec![97u8]) };
    for i in 0..10u8 { unsafe { v.as_mut_vec().push(98 + i) }; }
    let b = v.as_bytes();
    println!("multi={} sum={} idx5={}", v, b.iter().map(|x| *x as u32).sum::<u32>(), b[5]);
}
"#;

const MULTI_STDOUT: &str = "multi=abcdefghijk sum=1122 idx5=102\n";

/// The control: growth through `push_str` never leaves
/// the bare form behind and printed correctly before.
const PUSHSTR_GUEST: &str = r#"fn main() {
    let mut v = unsafe { String::from_utf8_unchecked(vec![97u8, 98, 99, 100]) };
    v.push_str("e");
    let b = v.as_bytes();
    println!("pushstr={} sum={}", v, b.iter().map(|x| *x as u32).sum::<u32>());
}
"#;

const PUSHSTR_STDOUT: &str = "pushstr=abcde sum=495\n";

#[test]
fn mutvec_growth_prints_in_both_configurations() {
    assert_default_run("mutvec", MUTVEC_GUEST, 0, MUTVEC_STDOUT, "");
    assert_mir_run("mutvec", MUTVEC_GUEST, 0, MUTVEC_STDOUT, "");
}

#[test]
fn checked_formation_growth_prints_in_both_configurations() {
    assert_default_run("checked", CHECKED_GUEST, 0, CHECKED_STDOUT, "");
    assert_mir_run("checked", CHECKED_GUEST, 0, CHECKED_STDOUT, "");
}

#[test]
fn from_formation_growth_prints_in_both_configurations() {
    assert_default_run("from", FROM_GUEST, 0, FROM_STDOUT, "");
    assert_mir_run("from", FROM_GUEST, 0, FROM_STDOUT, "");
}

#[test]
fn reserve_through_view_prints_in_both_configurations() {
    assert_default_run("reserve", RESERVE_GUEST, 0, RESERVE_STDOUT, "");
    assert_mir_run("reserve", RESERVE_GUEST, 0, RESERVE_STDOUT, "");
}

#[test]
fn spare_capacity_push_prints_in_both_configurations() {
    assert_default_run("spare", SPARE_GUEST, 0, SPARE_STDOUT, "");
    assert_mir_run("spare", SPARE_GUEST, 0, SPARE_STDOUT, "");
}

#[test]
fn view_without_mutation_prints_in_both_configurations() {
    assert_default_run("view", VIEW_GUEST, 0, VIEW_STDOUT, "");
    assert_mir_run("view", VIEW_GUEST, 0, VIEW_STDOUT, "");
}

#[test]
fn one_byte_growth_prints_in_both_configurations() {
    assert_default_run("one", ONE_GUEST, 0, ONE_STDOUT, "");
    assert_mir_run("one", ONE_GUEST, 0, ONE_STDOUT, "");
}

#[test]
fn empty_growth_prints_in_both_configurations() {
    assert_default_run("empty", EMPTY_GUEST, 0, EMPTY_STDOUT, "");
    assert_mir_run("empty", EMPTY_GUEST, 0, EMPTY_STDOUT, "");
}

#[test]
fn repeated_growth_prints_in_both_configurations() {
    assert_default_run("multi", MULTI_GUEST, 0, MULTI_STDOUT, "");
    assert_mir_run("multi", MULTI_GUEST, 0, MULTI_STDOUT, "");
}

#[test]
fn push_str_control_prints_in_both_configurations() {
    assert_default_run("pushstr", PUSHSTR_GUEST, 0, PUSHSTR_STDOUT, "");
    assert_mir_run("pushstr", PUSHSTR_GUEST, 0, PUSHSTR_STDOUT, "");
}
