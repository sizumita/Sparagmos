//! The body-built-product consumption family under
//! the MIR sysroot (phase 2, Issue #1163): the
//! `From::from` / `Into::into` / `ToOwned::to_owned`
//! conversion claims and `DerefMut::deref_mut`,
//! re-measured with their builtin claims
//! experimentally lifted so std's own bodies serve
//! them, on the strength of the judgements that
//! price a body-built value's consumption.
//! `ToOwned` and `DerefMut` retire on those
//! judgements; `From` / `Into` retire on the
//! counted-handle consumption judgements recorded
//! below.
//!
//! The conversions' production side was already
//! served (the `From` model's reference-source arms,
//! the `driver_from_ref` battery); what stopped the
//! bodies was the consumption of their products. A
//! body-built product carries its elements in the
//! real aggregate form (a `Vec` is the layered
//! `RawVec` aggregate a converted body builds), and a
//! consumer's fat pointer into an element's bytes --
//! the byte slice behind a `String` element, above
//! all -- is formed as a place inside the header
//! aggregate with an element index appended, which
//! the value walk priced as field access over the
//! header and landed on the header's own inner
//! aggregate. Two shared judgements now price such
//! an index through the buffer the header's pointer
//! field names (see `header_buffer_ptr` in the
//! projection code): the shaped scalar load (the
//! `str` `Debug` walk's byte scan over an element),
//! and the slice element read (the byte copies and
//! comparisons over the same elements). With them,
//! the `Debug` bodies, the byte readers and the
//! equality walks over the products run
//! native-identical.
//!
//! `DerefMut` retires on the same judgements: its
//! recorded blocker was a downstream std body
//! (`str::make_ascii_uppercase`) consuming the
//! body-served `deref_mut` result and panicking in
//! the runtime's cleanup, downstream of the same
//! mispriced reading.
//!
//! `From` / `Into` stayed claimed past that
//! measurement, for the composition it exposed:
//! the slice conversions for the reference-counted
//! targets (`Rc<[u8]>` / `Arc<[u8]>` from a byte
//! slice, the boxed enum-cast battery's surface)
//! produce the real aggregate, and consuming a
//! body-built counted handle stopped -- the
//! downgrade / upgrade walk's read through a
//! pointer displaced -16 bytes from a value
//! boundary above all. That consumption family is
//! closed by the counted-handle judgements (the
//! DST descriptors pricing the inner aggregate's
//! fields for the `from_raw` rebase, the root
//! type a slot-step field write records, the
//! packed-scalar evidence guard on bulk copies,
//! the DST field count a field-built aggregate
//! carries, the unwritten tail's empty-sequence
//! read, and the `ArcInner` descriptors'
//! recording), recorded at
//! `mir_std_deref_convert_kind` in the runtime.
//! The `From` shapes below now pin the surface in
//! both configurations -- the model's service in
//! the default configuration, the bodies' under
//! the MIR sysroot -- exact in each; the one shape
//! the model itself has no arm for
//! (`String::from(&String)`) still stops in the
//! default configuration and runs exact under the
//! MIR sysroot, pinned in `from_string_reference`.
//!
//! `CString::new`'s specialization entry
//! (`CStringSpecNewImpl`) has since retired: the
//! specialized bodies run native-identical for every
//! direct consumer (the `CString` `Debug` shapes
//! below included -- their one stop was the
//! formatting walk's first length, where
//! `ByteStr::from_bytes`' cast `*const [u8]` to
//! `*const ByteStr` was priced a thin cast because
//! the pointer-cast conversion's byte-string-DST
//! judgement did not name `ByteStr`; it now names it
//! beside `CStr` / `OsStr` / `Path`, and the cast
//! keeps the fat value whole), and the composition
//! with the retired `into_boxed_c_str` -- recorded
//! as stopping over the specialization-built buffer
//! -- no longer reproduces, its displaced reads
//! pricing through the byte view's compositions
//! over byte-denominated element blocks (the
//! `driver_withcap_buffer` battery pins them). The
//! `Debug` shapes below now render exact in both
//! configurations.
//!
//! Measured remainders on this family's surface:
//!
//! - A `CStr` borrowed straight from a byte-string
//!   constant renders its terminator in `Debug`
//!   under the MIR sysroot (the field reborrow
//!   recovers the backing string's full length in
//!   place of the `to_bytes` length); the default
//!   configuration is exact. Pinned in
//!   `cstr_constant_debug_remainder`.
//! - An array receiver's `to_owned` completes under
//!   the MIR sysroot (the body serves it), and a
//!   nested-collection `to_owned` as well; the
//!   default configuration keeps the model's stop
//!   for the array shape, whose product is an ADT
//!   value for an array-typed place. Pinned in
//!   `to_owned_array_receiver` and
//!   `to_owned_nested_vec`.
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
        "sparagmos-driver-bodyform-{}-{tag}",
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

/// A guest the driver refuses (exit code 2) with
/// `fragment` in its report.
fn assert_stop(tag: &str, out: &Output, fragment: &str) {
    assert_eq!(
        out.status.code(),
        Some(2),
        "guest {tag} should stop: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(fragment),
        "guest {tag} stop should name {fragment:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Run `src` in both configurations and require the
/// same refusal in each.
fn assert_stop_both(tag: &str, src: &str, fragment: &str) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_stop(&format!("{tag}/default"), &out, fragment);
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_stop(&format!("{tag}/mir"), &out, fragment);
}

#[test]
fn from_slice_of_strings() {
    assert_both(
        "from-slice-strings",
        r#"fn main() {
    let v: Vec<String> = vec!["aa".to_string(), "b".to_string()];
    let w: Vec<String> = Vec::from(&v[..]);
    println!("{} {}", w.len(), w[1]);
    let x: Vec<String> = (&v[..]).into();
    println!("{:?}", x);
    println!("done");
}
"#,
        0,
        "2 b\n\
         [\"aa\", \"b\"]\n\
         done\n",
        "",
    );
}

#[test]
fn from_string_to_bytes() {
    assert_both(
        "from-string-bytes",
        r#"fn main() {
    let v: Vec<u8> = Vec::from(String::from("hello"));
    println!("{} {}", v.len(), v[1]);
    println!("{:?}", v);
    println!("done");
}
"#,
        0,
        "5 101\n\
         [104, 101, 108, 108, 111]\n\
         done\n",
        "",
    );
}

#[test]
fn from_cow_sources() {
    assert_both(
        "from-cow",
        r#"use std::borrow::Cow;
fn main() {
    let c: Cow<[u8]> = Cow::Borrowed(&[1u8, 2, 3][..]);
    let v: Vec<u8> = Vec::from(c);
    println!("{} {}", v.len(), v[2]);
    let c2: Cow<str> = Cow::Owned("hi".to_string());
    let s: String = String::from(c2);
    println!("{}", s);
    println!("done");
}
"#,
        0,
        "3 3\n\
         hi\n\
         done\n",
        "",
    );
}

#[test]
fn from_heap_and_array() {
    assert_both(
        "from-heap-array",
        r#"use std::collections::BinaryHeap;
fn main() {
    let mut h: BinaryHeap<i32> = BinaryHeap::from(vec![3, 1, 4, 1, 5]);
    println!("{}", h.pop().unwrap());
    let v: Vec<i32> = Vec::from([7, 8, 9]);
    println!("{:?}", v);
    println!("done");
}
"#,
        0,
        "5\n\
         [7, 8, 9]\n\
         done\n",
        "",
    );
}

/// `String::from(&String)`: the `From` model has no
/// arm for a `String` reference source, so the
/// default configuration stops on the model's
/// refusal; under the MIR sysroot the claim is
/// retired and the body serves the conversion
/// exactly.
#[test]
fn from_string_reference() {
    let src = r#"fn main() {
    let s: String = String::from(&"fg".to_string());
    println!("{}", s);
    println!("done");
}
"#;
    let dir = temp_dir("from-string-ref");
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_stop(
        "from-string-ref/default",
        &out,
        "From::from from &std::string::String to std::string::String is not runtime-supported",
    );
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_run(
        "from-string-ref/mir",
        &out,
        0,
        "fg\ndone\n",
        "",
    );
}

#[test]
fn to_owned_slice_of_strings() {
    assert_both(
        "toowned-slice-strings",
        r#"fn main() {
    let src: &[String] = &["aa".to_string(), "b".to_string()];
    let v: Vec<String> = src.to_owned();
    println!("{:?}", v);
    println!("len {}", v.len());
    let s = format!("{:?}", v);
    assert_eq!(s, "[\"aa\", \"b\"]");
    println!("asserted");
    println!("done");
}
"#,
        0,
        "[\"aa\", \"b\"]\n\
         len 2\n\
         asserted\n\
         done\n",
        "",
    );
}

#[test]
fn to_owned_str_and_cow() {
    assert_both(
        "toowned-str-cow",
        r#"use std::borrow::Cow;
fn main() {
    let s: String = "abc".to_owned();
    println!("{:?}", s);
    let c: Cow<str> = Cow::Borrowed("xy");
    let owned: String = c.into_owned();
    println!("{}", owned);
    println!("done");
}
"#,
        0,
        "\"abc\"\n\
         xy\n\
         done\n",
        "",
    );
}

#[test]
fn to_owned_boxed_str() {
    assert_both(
        "toowned-boxed",
        r#"fn main() {
    let b: Box<str> = "hello".to_string().into_boxed_str();
    let s: Box<str> = b.to_owned();
    println!("{}", s);
    println!("done");
}
"#,
        0,
        "hello\n\
         done\n",
        "",
    );
}

#[test]
fn to_owned_nested_vec() {
    assert_both(
        "toowned-nested",
        r#"fn main() {
    let v: Vec<Vec<u8>> = vec![vec![1, 2], vec![3]];
    let w: Vec<Vec<u8>> = v.to_owned();
    println!("{} {}", w.len(), w[1][0]);
    println!("done");
}
"#,
        0,
        "2 3\n\
         done\n",
        "",
    );
}

/// The array receiver's `to_owned`: the default
/// configuration's model stops (its product is an ADT
/// value for an array-typed place); the MIR half
/// serves the body and completes exact.
#[test]
fn to_owned_array_receiver() {
    let src = r#"fn main() {
    let arr: [String; 2] = ["x".to_string(), "yy".to_string()];
    let owned: [String; 2] = arr.to_owned();
    println!("{:?}", owned);
}
"#;
    let dir = temp_dir("toowned-array");
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_stop(
        "toowned-array/default",
        &out,
        "type mismatch in assignment: expected Array(Adt(\"std::string::String\"), 2), found ADT value",
    );
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_run("toowned-array/mir", &out, 0, "[\"x\", \"yy\"]\n", "");
}

/// The `CString` consumers over the body-served
/// production (the specialization entry retired):
/// the byte consumers and the `Debug` bodies are
/// exact in both configurations. While the entry
/// stayed claimed, the MIR half pinned the
/// model-built value's terminator-showing rendering
/// here.
#[test]
fn cstring_debug_consumption() {
    let src = r#"use std::ffi::CString;
fn main() {
    let c = CString::new("xy").unwrap();
    println!("{:?}", c);
    println!("{} {}", c.to_bytes().len(), c.to_str().unwrap());
    let v = CString::new(vec![97u8, 98]).unwrap();
    println!("{:?}", v);
    println!("done");
}
"#;
    let dir = temp_dir("cstring-debug");
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_run(
        "cstring-debug/default",
        &out,
        0,
        "\"xy\"\n2 xy\n\"ab\"\ndone\n",
        "",
    );
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_run(
        "cstring-debug/mir",
        &out,
        0,
        "\"xy\"\n2 xy\n\"ab\"\ndone\n",
        "",
    );
}

/// The constant-backed `CStr` `Debug` remainder: the
/// MIR half renders the terminator, the default half
/// is exact.
#[test]
fn cstr_constant_debug_remainder() {
    let src = r#"use std::ffi::CStr;
fn main() {
    let c = CStr::from_bytes_with_nul(b"xy\0").unwrap();
    println!("{:?}", c);
}
"#;
    let dir = temp_dir("cstr-const-debug");
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_run("cstr-const/default", &out, 0, "\"xy\"\n", "");
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_run("cstr-const/mir", &out, 0, "\"xy\\0\"\n", "");
}

#[test]
fn derefmut_string_consumer() {
    assert_both(
        "derefmut-consumer",
        r#"fn main() {
    let mut s = String::from("hello");
    s.make_ascii_uppercase();
    println!("ascii {}", s);
    let mut bs = Box::new(String::from("inbox"));
    bs.make_ascii_uppercase();
    println!("box ascii {}", bs);
    println!("done");
}
"#,
        0,
        "ascii HELLO\n\
         box ascii INBOX\n\
         done\n",
        "",
    );
}

#[test]
fn derefmut_generic_asmut() {
    assert_both(
        "derefmut-generic",
        r#"fn shout<S: AsMut<str>>(mut s: S) {
    s.as_mut().make_ascii_uppercase();
}
fn main() {
    let mut owned = String::from("loud");
    shout(owned.clone());
    let m: &mut str = owned.as_mut();
    m.make_ascii_uppercase();
    println!("owned {}", owned);
    println!("done");
}
"#,
        0,
        "owned LOUD\n\
         done\n",
        "",
    );
}
