//! The C string family under the MIR sysroot (phase 2,
//! Issue #1163): the `CStr` constructors and conversions
//! and the `CString` conversion surface, retired from
//! their builtin claims so std's own bodies serve them.
//!
//! Retired by this family:
//!
//! - `CStr::from_bytes_with_nul` and
//!   `CStr::from_bytes_until_nul`: the validation walks
//!   produce the real error values (`InteriorNul` with
//!   its position, `NotNulTerminated`, the until-nul
//!   error) from std's own MIR.
//! - `CStr::to_str`: the UTF-8 validation is
//!   `str::from_utf8`'s own body over the C string's
//!   bytes, its `Utf8Error` exact.
//! - `CStr::to_string_lossy`: the lossy conversion
//!   body, its replacement placement exact.
//! - `CString::from_vec_unchecked`: the trailing-NUL
//!   append and the owned-box build are the real body.
//! - `CString::from_raw`: the length recomputation
//!   (which bottoms out in the runtime `strlen` leaf,
//!   still claimed at the shim boundary) and the
//!   owned-box rebuild are the real body.
//! - `CString::into_string`: the UTF-8 validation is
//!   the real body; its error hands the string back in
//!   the real aggregate form.
//!
//! Two shared judgements the retirement required,
//! because a body-built `CString` is stored in the real
//! aggregate form (the layered wrapper aggregate a
//! converted body builds for its `Box<[u8]>`) while the
//! family's kept models store their own box form:
//!
//! - The deref reader (`c_string_deref`) accepts the
//!   layered wrapper form: the wrapper chain's bottom
//!   is the fat reference over the buffer. Every reader
//!   behind it (the `Deref` model, the
//!   `into_boxed_c_str` model, `as_c_str`) serves a
//!   body-built value from then on.
//! - `CString` comparisons (`PartialEq` / `PartialCmp`
//!   / `Ord` / the relational operators) judge by the
//!   owned buffer's bytes read through that reader,
//!   recognised by the call's type tags (or, for a call
//!   kept in generic form, by both operands' shape and
//!   content): a body-built value and a model-built one
//!   compare as the bytes they hold, where the
//!   structural comparison judged the two stored forms
//!   different values (and the ordering comparison
//!   stopped on the pair).
//!
//! One family member stays claimed in every
//! configuration, blocked outside the family:
//!
//! - `CString::new`'s specialization entry: the
//!   specialized bodies (for `&str` and `&[u8]`) and
//!   the `Vec<u8>` / `String` inputs run
//!   native-identical from std's own MIR, and the
//!   default specialization's body routes every other
//!   input through its `Into<Vec<u8>>` conversion,
//!   which the `From::from` model now serves for
//!   reference sources as well (the `driver_from_ref`
//!   battery). What keeps the entry claimed is the
//!   composition with `into_boxed_c_str` below: over
//!   the specialization-built buffer, the boxed
//!   value's byte-slice iteration reads through a
//!   pointer displaced one byte from a value boundary
//!   (the body-built buffer stays in value form, and
//!   displaced reads over a value-form base are the
//!   Path family's recorded remainder). With the
//!   claim kept, the model-built buffer composes
//!   exact, as `into_boxed_c_str_bytes` pins.
//!
//! `CString::into_boxed_c_str` has since retired:
//! the conversion serves the body's box rebuild --
//! the fat-pointer identity through the
//! pointer-wrapper chain, judged under this
//! configuration -- so the real body runs (the
//! `driver_unsized_transmute` battery pins the
//! guest-level cast's split: the default
//! configuration keeps the stop, the MIR sysroot
//! runs it exact).
//!
//! Measured limits that ride on other machinery:
//!
//! - Under the MIR sysroot, the body-served `Debug`
//!   for `CStr` / `CString` walks the stored fat
//!   slice's full length, so the terminator shows in
//!   the rendering (`"byte\0"` where native writes
//!   `"byte"`) for a model-built value; the
//!   body-served production renders exact (its one
//!   stop was the formatting walk's first length,
//!   through `ByteStr::from_bytes`' cast, which the
//!   pointer-cast conversion now keeps fat for
//!   `ByteStr` as for `CStr` -- the
//!   `driver_bodyform_retire` battery records the
//!   split). The default configuration's structural
//!   rendering is exact. The battery pins both halves
//!   as they stand; the shape is unchanged by this
//!   family (it is identical with the claims kept).
//! - In the default configuration, a guest that
//!   Display-formats one of the family's error values
//!   stops: the error types' `Display` impls live in
//!   unconverted code there. Under the MIR sysroot the
//!   same guests are native-exact, `Display` included.
//!   The battery pins the stop and the exact MIR half.
//! - The `Result::unwrap` model's structural renderer
//!   renders the family's error values without their
//!   field names (`variant 0 (1)` for the interior-NUL
//!   error, and likewise for the others) in the
//!   default configuration. Under the MIR sysroot the
//!   unwrap claim has since retired with the core
//!   value family (the comparison / `Option` /
//!   `Result` leaf tranche), so the collected body
//!   produces the native renderings there. The battery
//!   pins both halves as they stand.
//!
//! Every expectation below is the native compiler's
//! own output for the same guest (exit code, stdout,
//! and the panic report on stderr) unless a limit
//! above says otherwise. The MIR sysroot is a host
//! artifact, not a repo one: the tests locate it
//! through `SPARAGMOS_MIR_SYSROOT`, falling back to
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
        "sparagmos-driver-cstrretire-{}-{tag}",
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

/// A failing guest: exit code 101, empty stdout, and
/// the panic report on stderr, with the report's
/// rendering differing by configuration — the
/// `Result::unwrap` model's structural rendering in
/// the default configuration, the native rendering
/// under the MIR sysroot, where the collected unwrap
/// body runs since the core value family's tranche.
fn assert_unwrap_split(
    tag: &str,
    src: &str,
    location: &str,
    default_report: &str,
    mir_report: &str,
) {
    let stderr = |report: &str| {
        format!(
            "\nthread 'main' (1) panicked at {{path}}:{location}:\n{report}\n\
             note: run with `RUST_BACKTRACE=1` environment variable \
             to display a backtrace\n"
        )
    };
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_run(
        &format!("{tag}/default"),
        &out,
        101,
        "",
        &stderr(default_report)
            .replace("{path}", &guest.display().to_string()),
    );
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
        &[],
    );
    assert_run(
        &format!("{tag}/mir"),
        &out,
        101,
        "",
        &stderr(mir_report).replace("{path}", &guest.display().to_string()),
    );
}

/// A guest the conversion stops in both
/// configurations: exit code 2, empty stdout, and a
/// stderr whose first line names `needle`.
fn assert_stop_both(tag: &str, src: &str, needle: &str) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    for (label, extra) in [
        ("default", Vec::new()),
        (
            "mir",
            mir_sysroot()
                .map(|s| vec!["--mir-sysroot".to_string(), s.display().to_string()])
                .unwrap_or_default(),
        ),
    ] {
        if label == "mir" && extra.is_empty() {
            continue;
        }
        let extra_refs: Vec<&str> = extra.iter().map(|s| s.as_str()).collect();
        let out = run_driver(&guest, &extra_refs, &[]);
        assert_eq!(
            out.status.code(),
            Some(2),
            "guest {tag}/{label} exited wrong: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "",
            "guest {tag}/{label} printed on stdout"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(needle),
            "guest {tag}/{label} stderr lacks {needle:?}: {stderr}"
        );
    }
}

#[test]
fn from_bytes_with_nul_values_and_errors() {
    assert_both(
        "withnul",
        r#"use std::ffi::CStr;

fn show(bytes: &[u8]) {
    match CStr::from_bytes_with_nul(bytes) {
        Ok(c) => println!(
            "ok len={} bytes={:?}",
            c.to_bytes_with_nul().len(),
            c.to_bytes_with_nul()
        ),
        Err(e) => println!("err dbg={:?}", e),
    }
}

fn main() {
    show(b"hello\0");
    show(b"he\0llo\0");
    show(b"hello");
    show(b"");
    show(b"\0");
    show(b"\0\0");
}
"#,
        0,
        "ok len=6 bytes=[104, 101, 108, 108, 111, 0]\n\
         err dbg=InteriorNul { position: 2 }\n\
         err dbg=NotNulTerminated\n\
         err dbg=NotNulTerminated\n\
         ok len=1 bytes=[0]\n\
         err dbg=InteriorNul { position: 0 }\n",
        "",
    );
}

#[test]
fn from_bytes_until_nul_values_and_error() {
    assert_both(
        "untilnul",
        r#"use std::ffi::CStr;

fn show(bytes: &[u8]) {
    match CStr::from_bytes_until_nul(bytes) {
        Ok(c) => println!("ok bytes={:?}", c.to_bytes_with_nul()),
        Err(e) => println!("err dbg={:?}", e),
    }
}

fn main() {
    show(b"hello\0world");
    show(b"hello");
    show(b"\0abc");
    show(b"");
    show(b"ab\0");
    show(b"\xff\xfe\0zz");
}
"#,
        0,
        "ok bytes=[104, 101, 108, 108, 111, 0]\n\
         err dbg=FromBytesUntilNulError(())\n\
         ok bytes=[0]\n\
         err dbg=FromBytesUntilNulError(())\n\
         ok bytes=[97, 98, 0]\n\
         ok bytes=[255, 254, 0]\n",
        "",
    );
}

#[test]
fn to_str_utf8_errors() {
    assert_both(
        "tostr",
        r#"use std::ffi::CStr;

fn show(bytes: &[u8]) {
    let c = CStr::from_bytes_with_nul(bytes).unwrap();
    match c.to_str() {
        Ok(s) => println!("ok {:?}", s),
        Err(e) => println!(
            "err up_to={} len={:?} dbg={:?}",
            e.valid_up_to(),
            e.error_len(),
            e
        ),
    }
}

fn main() {
    show(b"hello\0");
    show("h\u{e9}llo\0".as_bytes());
    show(b"\xff\xfe\0");
    show(b"a\xe2\x82\0");
    show(b"\xc3\0");
    show(b"ab\xffcd\0");
    show(b"\0");
}
"#,
        0,
        "ok \"hello\"\n\
         ok \"h\u{e9}llo\"\n\
         err up_to=0 len=Some(1) dbg=Utf8Error { valid_up_to: 0, error_len: Some(1) }\n\
         err up_to=1 len=None dbg=Utf8Error { valid_up_to: 1, error_len: None }\n\
         err up_to=0 len=None dbg=Utf8Error { valid_up_to: 0, error_len: None }\n\
         err up_to=2 len=Some(1) dbg=Utf8Error { valid_up_to: 2, error_len: Some(1) }\n\
         ok \"\"\n",
        "",
    );
}

#[test]
fn to_string_lossy_replacements() {
    assert_both(
        "lossy",
        r#"use std::ffi::CStr;

fn show(bytes: &[u8]) {
    let c = CStr::from_bytes_with_nul(bytes).unwrap();
    let lossy = c.to_string_lossy();
    let owned = matches!(lossy, std::borrow::Cow::Owned(_));
    println!("lossy {:?} owned={}", lossy, owned);
}

fn main() {
    show(b"hello\0");
    show(b"a\xffb\0");
    show(b"\xff\0");
    show(b"\xc3\0");
    show(b"\xff\xfe\0");
    show("a\u{e9}b\0".as_bytes());
    show(b"\0");
}
"#,
        0,
        "lossy \"hello\" owned=false\n\
         lossy \"a\u{FFFD}b\" owned=true\n\
         lossy \"\u{FFFD}\" owned=true\n\
         lossy \"\u{FFFD}\" owned=true\n\
         lossy \"\u{FFFD}\u{FFFD}\" owned=true\n\
         lossy \"a\u{e9}b\" owned=false\n\
         lossy \"\" owned=false\n",
        "",
    );
}

/// The error types' `Display` impls: native-exact
/// under the MIR sysroot; in the default configuration
/// the guest stops at the first formatting, the
/// impls living in unconverted code there (a limit
/// the module docs record).
#[test]
fn error_display_mir_only() {
    let src = r#"use std::ffi::CStr;

fn main() {
    let e1 = CStr::from_bytes_with_nul(b"he\0llo\0").unwrap_err();
    println!("disp={}", e1);
    let e2 = CStr::from_bytes_until_nul(b"nope").unwrap_err();
    println!("disp={}", e2);
    let e3 = std::ffi::CString::new("a\0b").unwrap_err();
    println!("disp={}", e3);
}
"#;
    let dir = temp_dir("errdisp");
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_eq!(
        out.status.code(),
        Some(2),
        "default run exited wrong: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("Display formatting for an ADT value"),
        "default stderr lacks the stop: {stderr}"
    );
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
        &[],
    );
    assert_run(
        "errdisp/mir",
        &out,
        0,
        "disp=data provided contains an interior nul byte at byte position 2\n\
         disp=data provided does not contain a nul\n\
         disp=nul byte found in provided data at position: 1\n",
        "",
    );
}

#[test]
fn cstring_new_shapes() {
    assert_both(
        "new",
        r#"use std::ffi::CString;

fn report(r: Result<CString, std::ffi::NulError>) {
    match r {
        Ok(c) => println!("ok {:?}", c.as_bytes_with_nul()),
        Err(e) => {
            let pos = e.nul_position();
            let dbg = format!("{:?}", e);
            let vec = e.into_vec();
            println!("err pos={} dbg={} vec={:?}", pos, dbg, vec);
        }
    }
}

fn main() {
    report(CString::new("hello"));
    report(CString::new("he\0llo"));
    report(CString::new(vec![104u8, 105]));
    report(CString::new(vec![0u8]));
    report(CString::new(&b"bytes"[..]));
    report(CString::new(""));
    report(CString::new(String::from("owned")));
    report(CString::new(b"raw array"));
}
"#,
        0,
        "ok [104, 101, 108, 108, 111, 0]\n\
         err pos=2 dbg=NulError(2, [104, 101, 0, 108, 108, 111]) vec=[104, 101, 0, 108, 108, 111]\n\
         ok [104, 105, 0]\n\
         err pos=0 dbg=NulError(0, [0]) vec=[0]\n\
         ok [98, 121, 116, 101, 115, 0]\n\
         ok [0]\n\
         ok [111, 119, 110, 101, 100, 0]\n\
         ok [114, 97, 119, 32, 97, 114, 114, 97, 121, 0]\n",
        "",
    );
}

#[test]
fn from_vec_unchecked_appends_nul() {
    assert_both(
        "unchecked",
        r#"use std::ffi::CString;

fn main() {
    let a = unsafe { CString::from_vec_unchecked(vec![104, 105]) };
    println!("{:?}", a.as_bytes_with_nul());
    let b = unsafe { CString::from_vec_unchecked(vec![]) };
    println!("{:?}", b.as_bytes_with_nul());
    let c = unsafe { CString::from_vec_unchecked(vec![65]) };
    println!("{:?} len={}", c.as_bytes_with_nul(), c.as_bytes().len());
    let d = unsafe { CString::from_vec_unchecked(vec![0xff, 0xfe]) };
    println!("{:?}", d.as_bytes_with_nul());
}
"#,
        0,
        "[104, 105, 0]\n[0]\n[65, 0] len=1\n[255, 254, 0]\n",
        "",
    );
}

#[test]
fn from_raw_round_trip() {
    assert_both(
        "fromraw",
        r#"use std::ffi::CString;

fn main() {
    let c = CString::new("round trip").unwrap();
    let raw = c.into_raw();
    let back = unsafe { CString::from_raw(raw) };
    println!("{:?}", back.as_bytes_with_nul());
    let empty = CString::new("").unwrap();
    let back2 = unsafe { CString::from_raw(empty.into_raw()) };
    println!("{:?}", back2.as_bytes_with_nul());
    let manual = unsafe { CString::from_vec_unchecked(vec![97, 98]) };
    let back3 = unsafe { CString::from_raw(manual.into_raw()) };
    println!("{:?}", back3.as_bytes_with_nul());
    let _ = back.into_raw();
}
"#,
        0,
        "[114, 111, 117, 110, 100, 32, 116, 114, 105, 112, 0]\n\
         [0]\n\
         [97, 98, 0]\n",
        "",
    );
}

#[test]
fn into_string_error_hands_back() {
    assert_both(
        "intostring",
        r#"use std::ffi::CString;

fn main() {
    let c = CString::new("valid").unwrap();
    match c.into_string() {
        Ok(s) => println!("ok {:?}", s),
        Err(e) => println!("err {:?}", e),
    }
    let empty = CString::new("").unwrap();
    match empty.into_string() {
        Ok(s) => println!("ok {:?}", s),
        Err(e) => println!("err {:?}", e),
    }
    let bad = unsafe { CString::from_vec_unchecked(vec![0xff, 0x61, 0xfe]) };
    match bad.into_string() {
        Ok(s) => println!("ok {:?}", s),
        Err(e) => {
            let ue = e.utf8_error();
            println!("err up_to={} len={:?}", ue.valid_up_to(), ue.error_len());
            let back = e.into_cstring();
            println!("back {:?}", back.as_bytes_with_nul());
        }
    }
    let bad2 = unsafe { CString::from_vec_unchecked(vec![0x61, 0xe2, 0x82]) };
    match bad2.into_string() {
        Ok(s) => println!("ok {:?}", s),
        Err(e) => {
            let ue = e.utf8_error();
            println!("err up_to={} len={:?}", ue.valid_up_to(), ue.error_len());
            let back = e.into_cstring();
            println!("back {:?}", back.as_bytes_with_nul());
        }
    }
}
"#,
        0,
        "ok \"valid\"\n\
         ok \"\"\n\
         err up_to=0 len=Some(1)\n\
         back [255, 97, 254, 0]\n\
         err up_to=1 len=None\n\
         back [97, 226, 130, 0]\n",
        "",
    );
}

#[test]
fn into_boxed_c_str_bytes() {
    assert_both(
        "boxed",
        r#"use std::ffi::{CStr, CString};

fn main() {
    let c = CString::new("boxed").unwrap();
    let b = c.into_boxed_c_str();
    println!("{:?}", b.to_bytes_with_nul());
    println!(
        "eq={}",
        &*b == CStr::from_bytes_with_nul(b"boxed\0").unwrap()
    );
    let back = CString::from(b);
    println!("back {:?}", back.as_bytes_with_nul());
    let e = CString::new("").unwrap().into_boxed_c_str();
    println!("empty {:?}", e.to_bytes_with_nul());
    let nb = unsafe { CString::from_vec_unchecked(vec![0xff]) }.into_boxed_c_str();
    println!("nonutf {:?}", nb.to_bytes_with_nul());
}
"#,
        0,
        "[98, 111, 120, 101, 100, 0]\n\
         eq=true\n\
         back [98, 111, 120, 101, 100, 0]\n\
         empty [0]\n\
         nonutf [255, 0]\n",
        "",
    );
}

/// The deref reader over a body-built value: under
/// the MIR sysroot the unchecked constructor's body
/// builds the real aggregate form, and every reader
/// behind the deref serves it.
#[test]
fn body_built_consumers() {
    assert_both(
        "consumers",
        r#"use std::ffi::CString;

fn main() {
    let c = unsafe { CString::from_vec_unchecked(vec![98, 121, 116, 101]) };
    println!("deref {:?}", c.to_bytes_with_nul());
    println!("as_c_str {:?}", c.as_c_str().to_bytes_with_nul());
    println!("eq {}", c == CString::new("byte").unwrap());
    let cloned = c.clone();
    println!("clone {:?}", cloned.as_bytes_with_nul());
}
"#,
        0,
        "deref [98, 121, 116, 101, 0]\n\
         as_c_str [98, 121, 116, 101, 0]\n\
         eq true\n\
         clone [98, 121, 116, 101, 0]\n",
        "",
    );
}

#[test]
fn from_vec_unchecked_into_boxed_c_str() {
    assert_both(
        "uncheckedboxed",
        r#"use std::ffi::CString;

fn main() {
    let c = unsafe { CString::from_vec_unchecked(vec![98, 121, 116, 101]) };
    let b = c.into_boxed_c_str();
    println!("{:?}", b.to_bytes_with_nul());
}
"#,
        0,
        "[98, 121, 116, 101, 0]\n",
        "",
    );
}

#[test]
fn from_raw_into_boxed_c_str() {
    assert_both(
        "rawboxed",
        r#"use std::ffi::CString;

fn main() {
    let c = CString::new("raw built").unwrap();
    let back = unsafe { CString::from_raw(c.into_raw()) };
    let b = back.into_boxed_c_str();
    println!("{:?}", b.to_bytes_with_nul());
}
"#,
        0,
        "[114, 97, 119, 32, 98, 117, 105, 108, 116, 0]\n",
        "",
    );
}

/// Comparisons across the two stored forms: a
/// body-built `CString` (under the MIR sysroot) and a
/// model-built one judge by the bytes they hold, for
/// equality, ordering, and the derived operations
/// built on them.
#[test]
fn mixed_form_comparisons() {
    assert_both(
        "mixedcmp",
        r#"use std::ffi::CString;

fn model() -> CString {
    CString::new("byte").unwrap()
}

fn body() -> CString {
    unsafe { CString::from_vec_unchecked(vec![98, 121, 116, 101]) }
}

fn main() {
    println!("model_model {}", model() == model());
    println!("body_body {}", body() == body());
    println!("body_model {}", body() == model());
    println!("model_body {}", model() == body());
    println!("cmp_body_model {:?}", body().cmp(&model()));
    println!(
        "bytes_eq {}",
        body().as_bytes_with_nul() == model().as_bytes_with_nul()
    );
}
"#,
        0,
        "model_model true\n\
         body_body true\n\
         body_model true\n\
         model_body true\n\
         cmp_body_model Equal\n\
         bytes_eq true\n",
        "",
    );
}

#[test]
fn mixed_form_hash_and_sort() {
    assert_both(
        "mixedhash",
        r#"use std::collections::HashSet;
use std::ffi::CString;

fn main() {
    let mut set = HashSet::new();
    set.insert(CString::new("alpha").unwrap());
    set.insert(unsafe { CString::from_vec_unchecked(b"beta".to_vec()) });
    println!("contains model {}", set.contains(&CString::new("alpha").unwrap()));
    println!(
        "contains body {}",
        set.contains(&unsafe { CString::from_vec_unchecked(b"beta".to_vec()) })
    );
    println!(
        "cross {}",
        set.contains(&unsafe { CString::from_vec_unchecked(b"alpha".to_vec()) })
    );
    println!("len {}", set.len());
    let mut v = vec![
        unsafe { CString::from_vec_unchecked(b"delta".to_vec()) },
        CString::new("charlie").unwrap(),
        unsafe { CString::from_vec_unchecked(b"echo".to_vec()) },
    ];
    v.sort();
    for c in &v {
        println!("sorted {:?}", c.as_bytes());
    }
}
"#,
        0,
        "contains model true\n\
         contains body true\n\
         cross true\n\
         len 2\n\
         sorted [99, 104, 97, 114, 108, 105, 101]\n\
         sorted [100, 101, 108, 116, 97]\n\
         sorted [101, 99, 104, 111]\n",
        "",
    );
}

/// `Debug` for the family: exact in the default
/// configuration; under the MIR sysroot the
/// body-served rendering walks the stored slice's
/// full length and shows the terminator. Both halves
/// pinned as they stand (the module docs record the
/// limit; it is identical with the claims kept).
#[test]
fn cstr_debug_forms() {
    let src = r#"use std::ffi::CString;

fn main() {
    println!("dbg {:?}", CString::new("hi").unwrap().into_boxed_c_str());
    println!("dbg2 {:?}", CString::new("byte").unwrap());
}
"#;
    let dir = temp_dir("dbgforms");
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_run(
        "dbgforms/default",
        &out,
        0,
        "dbg \"hi\"\ndbg2 \"byte\"\n",
        "",
    );
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
        &[],
    );
    assert_run(
        "dbgforms/mir",
        &out,
        0,
        "dbg \"hi\\0\"\ndbg2 \"byte\\0\"\n",
        "",
    );
}

/// The reference-source conversion the specialization
/// entry's default body routes through: the `From::from`
/// model once had no arm for a reference source, so the
/// bare conversion stopped in both configurations. The
/// model now composes the slice readers for a reference
/// source (the `driver_from_ref` battery), and the bare
/// conversion runs in both configurations.
/// (`CString::new(&[u8; N])` inputs staying served is
/// pinned by `cstring_new_shapes`, whose byte-array
/// literal case runs in both configurations.)
#[test]
fn cstring_new_array_ref_conversion() {
    assert_both(
        "newrefconv",
        r#"fn main() {
    let v = Vec::from(&[97u8, 0, 98]);
    println!("{:?}", v);
}
"#,
        0,
        "[97, 0, 98]\n",
        "",
    );
}

/// The guest-level cast the `into_boxed_c_str`
/// body's rebuild collapses to: a transmute between
/// the byte-slice box and the `CStr` box. The
/// conversion serves it under the MIR sysroot (the
/// fat-pointer identity through the pointer-wrapper
/// chain), where the retired body runs it; the
/// default configuration keeps the stop, exactly as
/// on the base commit -- its models store
/// form-specific box contents their readers
/// distinguish, so the cross-form identity is not
/// judged there. Both halves pinned.
#[test]
fn into_boxed_c_str_transmute_split() {
    let src = r#"use std::ffi::CStr;

fn main() {
    let boxed: Box<[u8]> = vec![98, 0].into_boxed_slice();
    let cstr_box: Box<CStr> = unsafe { std::mem::transmute(boxed) };
    println!("{:?}", cstr_box.to_bytes_with_nul());
}
"#;
    let dir = temp_dir("boxedblocker");
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_eq!(
        out.status.code(),
        Some(2),
        "guest boxedblocker/default exited wrong: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "");
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .lines()
            .next()
            .unwrap_or("")
            .contains("unsupported rvalue: Cast Transmute"),
        "guest boxedblocker/default stopped wrong: {}",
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
    assert_run("boxedblocker/mir", &out, 0, "[98, 0]\n", "");
}

/// Controls for the `Result::unwrap` renderings over
/// the family's error values: native locations in
/// both configurations; the default configuration
/// shows the method model's structural rendering
/// (its field-name gap is the core family's
/// remainder, recorded in the module docs), and
/// under the MIR sysroot the retired unwrap body
/// produces the native renderings.
#[test]
fn unwrap_from_bytes_with_nul_rendering() {
    assert_unwrap_split(
        "unwrapwithnul",
        r#"use std::ffi::CStr;

fn main() {
    let _c = CStr::from_bytes_with_nul(b"a\0b\0").unwrap();
    println!("unreachable");
}
"#,
        "4:51",
        "called `Result::unwrap()` on an `Err` value: variant 0 (1)",
        "called `Result::unwrap()` on an `Err` value: \
         InteriorNul { position: 1 }",
    );
}

#[test]
fn unwrap_cstring_new_rendering() {
    assert_unwrap_split(
        "unwrapnew",
        r#"fn main() {
    let _c = std::ffi::CString::new("a\0b").unwrap();
    println!("unreachable");
}
"#,
        "2:45",
        "called `Result::unwrap()` on an `Err` value: \
         variant 0 (1, variant 0 (97, 0, 98))",
        "called `Result::unwrap()` on an `Err` value: \
         NulError(1, [97, 0, 98])",
    );
}

#[test]
fn unwrap_from_bytes_until_nul_rendering() {
    assert_unwrap_split(
        "unwrapuntilnul",
        r#"use std::ffi::CStr;

fn main() {
    let _c = CStr::from_bytes_until_nul(b"nope").unwrap();
    println!("unreachable");
}
"#,
        "4:50",
        "called `Result::unwrap()` on an `Err` value: variant 0 (())",
        "called `Result::unwrap()` on an `Err` value: \
         FromBytesUntilNulError(())",
    );
}
