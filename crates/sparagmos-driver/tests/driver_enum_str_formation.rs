//! String formation over a slice cast from a
//! `#[repr(u8)]` enum array, end to end: the elements of
//! such a slice are stored in their enum form, and the
//! string formed over it must carry the slice's length
//! and the elements' discriminant bytes -- natively, the
//! cast is a reinterpretation, so `from_utf8_unchecked`,
//! the checked `from_utf8`, `from_utf8_lossy` and (under
//! the MIR sysroot) `from_utf8_mut` all see the four
//! bytes `abcd`. Before the fix the formed string met its
//! consumers as the stored tuple and the run stopped with
//! a type mismatch (the checked form stopped inside the
//! byte-slice argument reading); the recorded symptom was
//! a zero-length string.
//!
//! The copy and comparison spellings exercise the same
//! stored form at the byte-denominated funnels around the
//! formation: a byte-denominated copy out of the slice
//! (`to_vec`, `extend_from_slice`) moves the bytes the
//! elements denote into the vector (whose own checked
//! formation then reads them), and the byte-range scan
//! (`starts_with`), the `memchr` scan (`contains`) and a
//! `Write` sink all read the slice's bytes at the
//! elements' storage positions.
//!
//! The union spelling is std's own shape:
//! `core::escape::EscapeDebug` keeps its piece in a
//! `#[repr(u8)]` enum array behind a union
//! (`MaybeEscapedCharacter`) and forms the string with
//! `<[ascii::Char]>::as_str`, which is
//! `from_utf8_unchecked` over exactly this cast. The
//! guests spell the enum locally because `std::ascii::Char`
//! is unstable for guests; the escape guest still drives
//! std's real `escape_debug` end to end.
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
        "sparagmos-driver-enum-str-{}-{tag}",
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

/// The plain and subslice spellings: the cast slice, the
/// unchecked and checked formations over the whole slice
/// and over a range window of it, and the lossy
/// formation, against a plain byte-string control.
const PLAIN_GUEST: &str = r#"#[repr(u8)]
#[derive(Clone, Copy)]
enum E {
    A = b'a',
    B = b'b',
    C = b'c',
    D = b'd',
}

fn byte_sum(b: &[u8]) -> u32 {
    let mut s = 0u32;
    for x in b {
        s += *x as u32;
    }
    s
}

fn main() {
    let plain: &[u8] = b"abcd";
    let ps = unsafe { std::str::from_utf8_unchecked(plain) };
    println!("plain={}/{}", ps.len(), byte_sum(ps.as_bytes()));
    let arr = [E::A, E::B, E::C, E::D];
    let bytes: &[u8] = unsafe { &*(&arr[..] as *const [E] as *const [u8]) };
    println!("bytes={}/{}", bytes.len(), byte_sum(bytes));
    let s = unsafe { std::str::from_utf8_unchecked(bytes) };
    println!("unchecked={}/{}", s.len(), byte_sum(s.as_bytes()));
    match std::str::from_utf8(bytes) {
        Ok(t) => println!("checked={}/{}", t.len(), byte_sum(t.as_bytes())),
        Err(_) => println!("checked=err"),
    }
    let sub = &bytes[1..3];
    let ss = unsafe { std::str::from_utf8_unchecked(sub) };
    println!("sub_unchecked={}/{}", ss.len(), byte_sum(ss.as_bytes()));
    match std::str::from_utf8(sub) {
        Ok(t) => println!("sub_checked={}/{}", t.len(), byte_sum(t.as_bytes())),
        Err(_) => println!("sub_checked=err"),
    }
    let lossy = String::from_utf8_lossy(bytes);
    println!("lossy={}/{}", lossy.len(), byte_sum(lossy.as_bytes()));
}
"#;

const PLAIN_STDOUT: &str = "plain=4/394\nbytes=4/394\nunchecked=4/394\nchecked=4/394\nsub_unchecked=2/197\nsub_checked=2/197\nlossy=4/394\n";

/// The union spelling: the array sits behind a union
/// field, as in std's `MaybeEscapedCharacter`, and the
/// formations run over the slice cast from the field.
const UNION_GUEST: &str = r#"#[repr(u8)]
#[derive(Clone, Copy)]
enum E {
    A = b'a',
    B = b'b',
    C = b'c',
    D = b'd',
}

fn byte_sum(b: &[u8]) -> u32 {
    let mut s = 0u32;
    for x in b {
        s += *x as u32;
    }
    s
}

fn main() {
    union U {
        seq: [E; 4],
        lit: u32,
    }
    let u = U { seq: [E::A, E::B, E::C, E::D] };
    let ub: &[u8] = unsafe { &*(std::ptr::addr_of!(u.seq) as *const [E] as *const [u8]) };
    let s = unsafe { std::str::from_utf8_unchecked(ub) };
    println!("union_unchecked={}", s.len());
    match std::str::from_utf8(ub) {
        Ok(t) => println!("union_checked={}", t.len()),
        Err(_) => println!("union_checked=err"),
    }
    let lossy = String::from_utf8_lossy(ub);
    println!("union_lossy={}", lossy.len());
    println!("union_sum={}", byte_sum(s.as_bytes()));
}
"#;

const UNION_STDOUT: &str = "union_unchecked=4\nunion_checked=4\nunion_lossy=4\nunion_sum=394\n";

/// std's own end-to-end shape: `escape_debug`'s Display
/// forms its piece over the union-held enum array, and
/// `{:?}` of a string with an escapable character walks
/// the same machinery.
const ESCAPE_GUEST: &str = r#"fn byte_sum(b: &[u8]) -> u32 {
    let mut s = 0u32;
    for x in b {
        s += *x as u32;
    }
    s
}

fn main() {
    let esc = format!("{}", '\n'.escape_debug());
    println!("esc={}/{}", esc.len(), byte_sum(esc.as_bytes()));
    let esc2 = format!("{}", 'a'.escape_debug());
    println!("esca={}/{}", esc2.len(), byte_sum(esc2.as_bytes()));
    let esc3 = format!("{:?}", "x\ny");
    println!("dbg={}/{}", esc3.len(), byte_sum(esc3.as_bytes()));
}
"#;

const ESCAPE_STDOUT: &str = "esc=2/202\nesca=1/97\ndbg=6/511\n";

/// The mutable formation over a mutable enum array cast.
/// Only the MIR configuration is exercised: in the
/// default configuration `std::str::from_utf8_mut` has
/// no converted body at all, a conversion-coverage gap
/// separate from this formation family.
const MUT_GUEST: &str = r#"#[repr(u8)]
#[derive(Clone, Copy)]
enum E {
    A = b'a',
    B = b'b',
    C = b'c',
    D = b'd',
}

fn byte_sum(b: &[u8]) -> u32 {
    let mut s = 0u32;
    for x in b {
        s += *x as u32;
    }
    s
}

fn main() {
    let mut marr = [E::A, E::B, E::C, E::D];
    let mbytes: &mut [u8] = unsafe { &mut *(&mut marr[..] as *mut [E] as *mut [u8]) };
    match std::str::from_utf8_mut(mbytes) {
        Ok(t) => println!("mut={}/{}", t.len(), byte_sum(t.as_bytes())),
        Err(_) => println!("mut=err"),
    }
}
"#;

const MUT_STDOUT: &str = "mut=4/394\n";

#[test]
fn enum_cast_str_formation_default_config() {
    assert_default_run("plain-default", PLAIN_GUEST, 0, PLAIN_STDOUT, "");
}

#[test]
fn enum_cast_str_formation_mir_sysroot() {
    assert_mir_run("plain-mir", PLAIN_GUEST, 0, PLAIN_STDOUT, "");
}

#[test]
fn enum_cast_str_union_default_config() {
    assert_default_run("union-default", UNION_GUEST, 0, UNION_STDOUT, "");
}

#[test]
fn enum_cast_str_union_mir_sysroot() {
    assert_mir_run("union-mir", UNION_GUEST, 0, UNION_STDOUT, "");
}

#[test]
fn escape_debug_formation_default_config() {
    assert_default_run("escape-default", ESCAPE_GUEST, 0, ESCAPE_STDOUT, "");
}

#[test]
fn escape_debug_formation_mir_sysroot() {
    assert_mir_run("escape-mir", ESCAPE_GUEST, 0, ESCAPE_STDOUT, "");
}

#[test]
fn enum_cast_str_mut_mir_sysroot() {
    assert_mir_run("mut-mir", MUT_GUEST, 0, MUT_STDOUT, "");
}

/// The byte-denominated copies out of the cast slice:
/// an iterator collect (whose per-element typed reads
/// convert at the read), `to_vec` and `extend_from_slice`
/// (bulk copies, which must move the denoted bytes, not
/// the stored values), the checked formation over each
/// copy, and the boxed formation mediated by the vector.
const VEC_GUEST: &str = r#"#[repr(u8)]
#[derive(Clone, Copy)]
enum E {
    A = b'a',
    B = b'b',
    C = b'c',
    D = b'd',
}

fn byte_sum(b: &[u8]) -> u32 {
    let mut s = 0u32;
    for x in b {
        s += *x as u32;
    }
    s
}

fn main() {
    let arr = [E::A, E::B, E::C, E::D];
    let bytes: &[u8] = unsafe { &*(&arr[..] as *const [E] as *const [u8]) };
    let collected: Vec<u8> = bytes.iter().copied().collect();
    match String::from_utf8(collected) {
        Ok(t) => println!("collect={}/{}", t.len(), byte_sum(t.as_bytes())),
        Err(_) => println!("collect=err"),
    }
    match String::from_utf8(bytes.to_vec()) {
        Ok(t) => println!("to_vec={}/{}", t.len(), byte_sum(t.as_bytes())),
        Err(_) => println!("to_vec=err"),
    }
    let mut extended: Vec<u8> = Vec::new();
    extended.extend_from_slice(bytes);
    match String::from_utf8(extended) {
        Ok(t) => println!("extend={}/{}", t.len(), byte_sum(t.as_bytes())),
        Err(_) => println!("extend=err"),
    }
    let boxed: Box<[u8]> = bytes.to_vec().into_boxed_slice();
    println!("boxed={}/{}", boxed.len(), byte_sum(&boxed));
}
"#;

const VEC_STDOUT: &str = "collect=4/394\nto_vec=4/394\nextend=4/394\nboxed=4/394\n";

/// The byte-denominated readings of the cast slice:
/// equality, the byte-range scan behind `starts_with`,
/// the `memchr` scan behind `contains`, and a `Write`
/// sink handed the slice itself.
const CMP_GUEST: &str = r#"#[repr(u8)]
#[derive(Clone, Copy)]
enum E {
    A = b'a',
    B = b'b',
    C = b'c',
    D = b'd',
}

fn main() {
    use std::io::Write as _;
    let arr = [E::A, E::B, E::C, E::D];
    let bytes: &[u8] = unsafe { &*(&arr[..] as *const [E] as *const [u8]) };
    println!("eq={}", bytes == b"abcd".as_slice());
    println!("starts={}", bytes.starts_with(b"ab"));
    println!("contains={}", bytes.contains(&99u8));
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(bytes);
    let _ = out.write_all(b"\n");
    let _ = out.flush();
}
"#;

const CMP_STDOUT: &str = "eq=true\nstarts=true\ncontains=true\nabcd\n";

#[test]
fn enum_cast_vec_copies_default_config() {
    assert_default_run("vec-default", VEC_GUEST, 0, VEC_STDOUT, "");
}

#[test]
fn enum_cast_vec_copies_mir_sysroot() {
    assert_mir_run("vec-mir", VEC_GUEST, 0, VEC_STDOUT, "");
}

#[test]
fn enum_cast_slice_readings_default_config() {
    assert_default_run("cmp-default", CMP_GUEST, 0, CMP_STDOUT, "");
}

#[test]
fn enum_cast_slice_readings_mir_sysroot() {
    assert_mir_run("cmp-mir", CMP_GUEST, 0, CMP_STDOUT, "");
}
