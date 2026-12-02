//! Byte reads through `String::as_bytes` over a string
//! held in its aggregate form: the `String` value an
//! executed body builds by wrapping its vector
//! (`String { vec }`, the body `String::from_utf8_unchecked`
//! converts to). The string's text resolves correctly in
//! that form (printing, `len`, `bytes`, `chars` all read
//! it), but the byte view the `as_bytes` builtin formed
//! denoted the aggregate itself, so its elements were read
//! as the aggregate's field list: element 0 came back as
//! the vector value and every later index was out of
//! range. Iterating the view therefore summed only the
//! first byte's contribution (97 for `abcd`), indexing
//! stopped, and a copy out of the view carried the same
//! wrong elements. The checked formation was unaffected:
//! its builtin leaves the abstract string value, whose
//! bytes the view denotes directly.
//!
//! The fix is at the view's formation: when the receiver
//! denotes the aggregate form, the view's base is the
//! same reference projected into the vector field, whose
//! element sequence -- in either of the vector's own
//! forms -- is the byte sequence. The guests exercise
//! the formation over a literal vector, a pushed vector
//! and a copied vector, and read the result through
//! iteration, indexing, windows, equality, scans and
//! copies, with the string in a local, in a struct field,
//! in a box and in a vector. Expected outputs are the
//! native runs'.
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
        "sparagmos-driver-vec-string-bytes-{}-{tag}",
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

/// The target formation and every read route over the
/// byte view it returns.
const MAIN_GUEST: &str = r#"fn main() {
    let s = unsafe { String::from_utf8_unchecked(vec![97u8, 98, 99, 100]) };
    println!("print={}", s);
    println!("len={}", s.len());
    let b = s.as_bytes();
    println!("blen={}", b.len());
    println!("iter-sum={}", b.iter().map(|x| *x as u32).sum::<u32>());
    let mut forsum = 0u32;
    for x in b { forsum += *x as u32; }
    println!("for-sum={}", forsum);
    println!("idx={} {} {} {}", b[0], b[1], b[2], b[3]);
    println!("get={:?}", b.get(2));
    println!("window={}", &b[1..3] == [98u8, 99].as_slice());
    println!("eq={}", b == [97u8, 98, 99, 100].as_slice());
    println!("first={:?} last={:?}", b.first(), b.last());
    println!("contains={} starts={} ends={}", b.contains(&99), b.starts_with(&[97u8, 98]), b.ends_with(&[99u8, 100]));
    println!("bytes-sum={}", s.bytes().map(|x| x as u32).sum::<u32>());
    println!("chars={:?}", s.chars().collect::<Vec<char>>());
    let copy = b.to_vec();
    println!("tovec-sum={}", copy.iter().map(|x| *x as u32).sum::<u32>());
}
"#;

const MAIN_STDOUT: &str = "print=abcd\nlen=4\nblen=4\niter-sum=394\nfor-sum=394\nidx=97 98 99 100\nget=Some(99)\nwindow=true\neq=true\nfirst=Some(97) last=Some(100)\ncontains=true starts=true ends=true\nbytes-sum=394\nchars=['a', 'b', 'c', 'd']\ntovec-sum=394\n";

/// The formation's spellings: the vector built by a
/// literal, by pushes and by a copy; the checked control;
/// and the routes that re-derive a byte view from the
/// formed string (clone, `as_str`, deref, `into_bytes`,
/// `into_boxed_str`, `to_owned`).
const FORMS_GUEST: &str = r#"fn code(b: &[u8]) -> u32 {
    let mut acc = 0u32;
    for x in b.iter() {
        if *x == 97 { acc += 1; }
        if *x == 98 { acc += 10; }
        if *x == 99 { acc += 100; }
        if *x == 100 { acc += 1000; }
    }
    acc
}
fn main() {
    let lit = unsafe { String::from_utf8_unchecked(vec![97u8, 98, 99, 100]) };
    println!("literal={}", code(lit.as_bytes()));
    let mut vp: Vec<u8> = Vec::new();
    vp.push(97u8); vp.push(98u8); vp.push(99u8); vp.push(100u8);
    let pushed = unsafe { String::from_utf8_unchecked(vp) };
    println!("pushed={}", code(pushed.as_bytes()));
    let copied = unsafe { String::from_utf8_unchecked(b"abcd".to_vec()) };
    println!("copied={}", code(copied.as_bytes()));
    let checked = String::from_utf8(vec![97u8, 98, 99, 100]).unwrap();
    println!("checked={}", code(checked.as_bytes()));
    println!("clone={}", code(lit.clone().as_bytes()));
    println!("as-str={}", code(lit.as_str().as_bytes()));
    println!("deref={}", code((*lit).as_bytes()));
    let back = lit.clone().into_bytes();
    println!("into-bytes={}", code(&back));
    let boxed: Box<str> = lit.clone().into_boxed_str();
    println!("boxed-str={}", code(boxed.as_bytes()));
    let owned = "abcd".to_owned();
    println!("to-owned={}", code(owned.as_bytes()));
}
"#;

const FORMS_STDOUT: &str = "literal=1111\npushed=1111\ncopied=1111\nchecked=1111\nclone=1111\nas-str=1111\nderef=1111\ninto-bytes=1111\nboxed-str=1111\nto-owned=1111\n";

/// The formed string behind further projection steps:
/// a struct field, a box, and a vector element -- the
/// view's base composes over each.
const FIELD_GUEST: &str = r#"struct Holder { text: String, n: u32 }
fn code(b: &[u8]) -> u32 {
    let mut acc = 0u32;
    for x in b.iter() {
        if *x == 97 { acc += 1; }
        if *x == 98 { acc += 10; }
        if *x == 99 { acc += 100; }
        if *x == 100 { acc += 1000; }
    }
    acc
}
fn main() {
    let h = Holder { text: unsafe { String::from_utf8_unchecked(vec![97u8, 98, 99, 100]) }, n: 7 };
    println!("field={} n={}", code(h.text.as_bytes()), h.n);
    println!("field-idx={}", h.text.as_bytes()[2]);
    let bx = Box::new(unsafe { String::from_utf8_unchecked(vec![97u8, 98, 99, 100]) });
    println!("boxed={}", code(bx.as_bytes()));
    println!("boxed-idx={}", bx.as_bytes()[1]);
    let v = vec![unsafe { String::from_utf8_unchecked(vec![97u8, 98, 99, 100]) }];
    println!("in-vec={}", code(v[0].as_bytes()));
}
"#;

const FIELD_STDOUT: &str = "field=1111 n=7\nfield-idx=99\nboxed=1111\nboxed-idx=98\nin-vec=1111\n";

/// The boundary lengths and growth past the formation:
/// an empty vector, a one-byte vector (the aggregate
/// form the element form could be mistaken for), and a
/// string grown by `push_str` after its formation.
const EDGE_GUEST: &str = r#"fn main() {
    let empty = unsafe { String::from_utf8_unchecked(Vec::new()) };
    println!("empty len={} sum={}", empty.len(), empty.as_bytes().iter().map(|x| *x as u32).sum::<u32>());
    let one = unsafe { String::from_utf8_unchecked(vec![97u8]) };
    println!("one len={} idx={} sum={}", one.len(), one.as_bytes()[0], one.as_bytes().iter().map(|x| *x as u32).sum::<u32>());
    let mut grown = unsafe { String::from_utf8_unchecked(vec![97u8, 98]) };
    grown.push_str("cd");
    println!("grown={} sum={}", grown, grown.as_bytes().iter().map(|x| *x as u32).sum::<u32>());
}
"#;

const EDGE_STDOUT: &str = "empty len=0 sum=0\none len=1 idx=97 sum=97\ngrown=abcd sum=394\n";

/// A write through `as_mut_vec` rewrites the string's
/// storage into the byte-vector element form; the byte
/// view over that form denotes the elements at the base
/// itself and must not be projected into a field.
/// Default configuration only: under the MIR sysroot
/// the growth inside the real `as_mut_vec` route stops
/// earlier, on pristine main as well, at a `NonNull`
/// assignment in the vector growth path -- a separate
/// defect from this family.
const MUTVEC_GUEST: &str = r#"fn main() {
    let mut v = unsafe { String::from_utf8_unchecked(vec![97u8, 98, 99, 100]) };
    unsafe { v.as_mut_vec().push(101u8) };
    println!("mutvec={} sum={}", v, v.as_bytes().iter().map(|x| *x as u32).sum::<u32>());
}
"#;

const MUTVEC_STDOUT: &str = "mutvec=abcde sum=495\n";

#[test]
fn vec_string_bytes_default_config() {
    assert_default_run("main-default", MAIN_GUEST, 0, MAIN_STDOUT, "");
}

#[test]
fn vec_string_bytes_mir_sysroot() {
    assert_mir_run("main-mir", MAIN_GUEST, 0, MAIN_STDOUT, "");
}

#[test]
fn vec_string_bytes_forms_default_config() {
    assert_default_run("forms-default", FORMS_GUEST, 0, FORMS_STDOUT, "");
}

#[test]
fn vec_string_bytes_forms_mir_sysroot() {
    assert_mir_run("forms-mir", FORMS_GUEST, 0, FORMS_STDOUT, "");
}

#[test]
fn vec_string_bytes_field_default_config() {
    assert_default_run("field-default", FIELD_GUEST, 0, FIELD_STDOUT, "");
}

#[test]
fn vec_string_bytes_field_mir_sysroot() {
    assert_mir_run("field-mir", FIELD_GUEST, 0, FIELD_STDOUT, "");
}

#[test]
fn vec_string_bytes_edge_default_config() {
    assert_default_run("edge-default", EDGE_GUEST, 0, EDGE_STDOUT, "");
}

#[test]
fn vec_string_bytes_edge_mir_sysroot() {
    assert_mir_run("edge-mir", EDGE_GUEST, 0, EDGE_STDOUT, "");
}

#[test]
fn vec_string_bytes_mutvec_default_config() {
    assert_default_run("mutvec-default", MUTVEC_GUEST, 0, MUTVEC_STDOUT, "");
}
