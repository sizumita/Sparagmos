//! Phase 2 (issue #1163), the unsized-transmute
//! family: the `Box` rebuilds inside
//! `CString::into_boxed_c_str` and
//! `OsString::into_boxed_os_str`.
//!
//! Each body hands a `Box<[u8]>` to the destination
//! box type -- `Box<CStr>`, `Box<OsStr>` -- through
//! what the source writes as an `into_raw` / cast /
//! `from_raw` round trip. In the sysroot's MIR the
//! pair collapses to `mem::transmute` casts: between
//! the two box types, and between the bare slice
//! pointer and the one-field `Unique` layer. The
//! conversion stopped on those casts in every
//! configuration (`unsupported rvalue: Cast
//! Transmute`), so both kinds stayed claimed.
//!
//! The conversion now judges the identity for any
//! pair of sides that denote a fat pointer with the
//! same metadata kind, where a side denotes one if it
//! is a bare fat pointer or a pointer-wrapper chain
//! (every layer a struct with exactly one non-fill
//! field: `Box` / `Unique` / `NonNull` and their kin)
//! bottoming out at one: the wrapper layering adds no
//! representation of its own, the metadata half
//! travels with the value, and the pointee type lives
//! in the destination's declared type. A pointer to
//! a DST-wrapper struct (`CStr`, `OsStr`, `Path`)
//! flattens as a thin pointer in the shape arms, which
//! is why the pair was misread before.
//!
//! The identity is judged only under the MIR sysroot
//! configuration. There the bodies build the boxes
//! themselves and every reader reads the one memory
//! form. In the default configuration the tier-2
//! models store form-specific box contents (a `Bytes`
//! value for an `OsStr` box, an element tuple for a
//! slice box) and their readers distinguish those
//! forms -- a byte reader over the element tuple
//! prices each element at its slot width, so a
//! guest-level transmute served there would read
//! back silently wrong -- so the cast stays
//! unsupported in the default configuration, exactly
//! as on the base commit, and the claims' models
//! serve the two methods there. The battery pins the
//! split on the guest-level casts and the exactness
//! of the two methods in both configurations.
//!
//! Both kinds retire under the MIR sysroot:
//! `CStringIntoBoxedCStr` joins the C string family
//! and `OsStringIntoBoxedOsStr` the str surface
//! family. Census effect: family (b)-4's remainder
//! falls to one kind (`StrContains`) and family
//! (b)-8's to one (`CStringSpecNewImpl`); the
//! retireable backlog falls from 62 to 60.
//!
//! Every expectation below is the native compiler's
//! own output for the same guest (exit code, stdout,
//! stderr), except the default-configuration stops,
//! which are the base commit's behaviour preserved.
//! The MIR sysroot is a host artifact, not a repo
//! one: the tests locate it through
//! `SPARAGMOS_MIR_SYSROOT`, falling back to
//! `~/sysroot-mir-1.100.0-rel`, and skip when it is
//! absent (CI has none, and its behaviour must stay
//! the default one). The default-configuration tests
//! need no sysroot and always run.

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
        "sparagmos-driver-unsizedtransmute-{}-{tag}",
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
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
        &[],
    );
    assert_run(&format!("{tag}/mir"), &out, code, stdout, &stderr);
}

/// The unsized-transmute split: the default
/// configuration stops on the cast (exit code 2, the
/// stop on stderr's first line -- the base commit's
/// behaviour), and under the MIR sysroot the same
/// guest runs native-exact.
fn assert_transmute_split(tag: &str, src: &str, mir_stdout: &str) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_eq!(
        out.status.code(),
        Some(2),
        "guest {tag}/default exited wrong: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "");
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .lines()
            .next()
            .unwrap_or("")
            .contains("unsupported rvalue: Cast Transmute"),
        "guest {tag}/default stopped wrong: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
        &[],
    );
    assert_run(&format!("{tag}/mir"), &out, 0, mir_stdout, "");
}

/// The `Box<[u8]>` -> `Box<CStr>` guest transmute:
/// the shape `into_boxed_c_str`'s rebuild collapses
/// to inside the body.
#[test]
fn box_slice_to_cstr_transmute_split() {
    assert_transmute_split(
        "boxtocstr",
        r#"use std::ffi::CStr;

fn main() {
    let boxed: Box<[u8]> = vec![98, 0].into_boxed_slice();
    let cstr_box: Box<CStr> = unsafe { std::mem::transmute(boxed) };
    println!("{:?}", cstr_box.to_bytes_with_nul());
}
"#,
        "[98, 0]\n",
    );
}

/// The `Box<[u8]>` -> `Box<OsStr>` guest transmute:
/// the `into_boxed_os_str` sibling shape.
#[test]
fn box_slice_to_os_str_transmute_split() {
    assert_transmute_split(
        "boxtoosstr",
        r#"use std::ffi::OsStr;

fn main() {
    let boxed: Box<[u8]> = vec![98, 99].into_boxed_slice();
    let os_box: Box<OsStr> = unsafe { std::mem::transmute(boxed) };
    println!("{:?}", os_box.as_encoded_bytes());
}
"#,
        "[98, 99]\n",
    );
}

/// The `Box<[u8]>` -> `Box<Path>` guest transmute:
/// the same identity for the third DST-wrapper
/// sibling (no claim rides on this one; it pins the
/// judgement's generality).
#[test]
fn box_slice_to_path_transmute_split() {
    assert_transmute_split(
        "boxtopath",
        r#"use std::path::Path;

fn main() {
    let boxed: Box<[u8]> = vec![98, 99].into_boxed_slice();
    let path_box: Box<Path> = unsafe { std::mem::transmute(boxed) };
    println!("{:?}", path_box.as_os_str().as_encoded_bytes());
}
"#,
        "[98, 99]\n",
    );
}

/// Control: the `Box<str>` <-> `Box<[u8]>` transmutes
/// were already served in both configurations (the
/// pointer-identity arm, whose pointee is a plain
/// slice / `str` on both sides) and stay exact.
#[test]
fn box_str_transmute_control() {
    assert_both(
        "boxstr",
        r#"fn main() {
    let s: Box<str> = "boxed".into();
    let bytes: Box<[u8]> = unsafe { std::mem::transmute(s) };
    println!("{:?}", &*bytes);
    let back: Box<str> = unsafe { std::mem::transmute(bytes) };
    println!("{}", &*back);
}
"#,
        0,
        "[98, 111, 120, 101, 100]\nboxed\n",
        "",
    );
}

/// `CString::into_boxed_c_str`, retired: exact
/// through the model in the default configuration
/// and through the real body under the MIR sysroot,
/// across the constructor sources and the box's
/// readers (bytes, text, equality, the back
/// conversion, drop).
#[test]
fn into_boxed_c_str_body_shapes() {
    assert_both(
        "cstrbody",
        r#"use std::ffi::{CStr, CString};

fn main() {
    let b = CString::new("hello").unwrap().into_boxed_c_str();
    println!("bytes {:?}", b.to_bytes_with_nul());
    println!("str {}", b.to_str().unwrap());
    println!("eq {}", &*b == CStr::from_bytes_with_nul(b"hello\0").unwrap());
    let back = CString::from(b);
    println!("back {:?}", back.as_bytes_with_nul());
    let e = CString::new("").unwrap().into_boxed_c_str();
    println!("empty {:?} {}", e.to_bytes_with_nul(), e.to_bytes().len());
    let nb = unsafe { CString::from_vec_unchecked(vec![0xff, 0xfe]) }.into_boxed_c_str();
    println!("nonutf {:?}", nb.to_bytes_with_nul());
    let raw = CString::new("raw built").unwrap();
    let back2 = unsafe { CString::from_raw(raw.into_raw()) };
    println!("raw {:?}", back2.into_boxed_c_str().to_bytes_with_nul());
    println!("done");
}
"#,
        0,
        "bytes [104, 101, 108, 108, 111, 0]\n\
         str hello\n\
         eq true\n\
         back [104, 101, 108, 108, 111, 0]\n\
         empty [0] 0\n\
         nonutf [255, 254, 0]\n\
         raw [114, 97, 119, 32, 98, 117, 105, 108, 116, 0]\n\
         done\n",
        "",
    );
}

/// `OsString::into_boxed_os_str`, retired: exact
/// through the model in the default configuration
/// and through the real body under the MIR sysroot,
/// across the box's readers (length, encoded bytes,
/// text, `Debug`, the back conversion, drop).
#[test]
fn into_boxed_os_str_body_shapes() {
    assert_both(
        "osstrbody",
        r#"use std::ffi::OsString;

fn main() {
    let ob = OsString::from("boxed os string").into_boxed_os_str();
    println!("olen {} enc {:?}", ob.len(), ob.as_encoded_bytes());
    println!("ostr {}", ob.to_str().unwrap());
    println!("odbg {:?}", ob);
    let back = ob.to_os_string();
    println!("oback {}", back.len());
    let oe = OsString::new().into_boxed_os_str();
    println!("oempty {} {}", oe.len(), oe.is_empty());
    let ou = OsString::from("日本").into_boxed_os_str();
    println!("ouni {:?} {}", ou.as_encoded_bytes(), ou.to_str().unwrap());
    println!("done");
}
"#,
        0,
        "olen 15 enc [98, 111, 120, 101, 100, 32, 111, 115, 32, 115, 116, 114, 105, 110, 103]\n\
         ostr boxed os string\n\
         odbg \"boxed os string\"\n\
         oback 15\n\
         oempty 0 true\n\
         ouni [230, 151, 165, 230, 156, 172] 日本\n\
         done\n",
        "",
    );
}
