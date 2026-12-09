//! The `From` / `Into` reference-source family: the
//! conversion-level `From::from` model's source shapes,
//! re-measured on the current main (the tranche-3
//! verdict table of the core value family, and the
//! C-string family's specialization entry).
//!
//! The defect this battery pins the cure of: the
//! `From::from` model served a `Vec` target only from
//! a tuple / aggregate source, so every conversion
//! whose source is a *reference* -- `Vec::from(&v[..])`,
//! `Vec::from(&arr)`, `Vec::from(&arr[..])`,
//! `Vec::<u8>::from(&b"abc"[..])`, and the `Into`
//! spellings of the same -- stopped with the model's
//! type mismatch ("expected array value, found slice
//! reference" / "found bytes") in BOTH configurations.
//! The shape is std's most common conversion route: it
//! gated the `From` / `Into` family's own verdict, the
//! `CString::new` specialization entry (whose default
//! body routes its input through this conversion), and
//! every guest `Vec::from(&slice)` besides.
//!
//! The model now composes the slice readers for a
//! reference source, exactly as its own slice-to-`Vec`
//! conversion does: the elements of the denoted slice,
//! byte-copied for a `u8` / `i8` element, cloned
//! element-wise under the element's drop glue
//! otherwise. Two neighbouring source shapes of the
//! same family ride along:
//!
//! - a `Cow<'_, [T]>` source for a `Vec<T>` target and
//!   a `Cow<'_, str>` source for a `String` target
//!   unwrap to the held value first (the borrowed
//!   variant's field is the reference, the owned
//!   variant's field is the value itself -- the
//!   `into_owned` reading the `OsString` / `PathBuf`
//!   Cow arms already used), where both stopped before
//!   (the slice case with the sequence misread below,
//!   the string case at the model's fallthrough);
//! - `CString::new`'s specialization entry, whose
//!   model reads its argument as bytes, unwraps a
//!   `Cow<'_, [u8]>` argument the same way (the
//!   aggregate was read as a one-element sequence of
//!   its field, and the byte reader stopped on the
//!   field's slice reference).
//!
//! Verdicts for the four kinds the family names,
//! re-measured again after this battery landed (the
//! body-built-product consumption tranche):
//!
//! - `FromFrom` / `IntoInto` stay claimed. The
//!   bodies stopped on the shared body-form
//!   judgements -- the clone-element route of
//!   `Vec::from(&[String])` hitting a transmute type
//!   mismatch over an ADT value, a body-built
//!   `String`-to-`Vec<u8>` conversion's real-aggregate
//!   vector stopping the byte readers -- and those
//!   judgements are now fixed (a consumer's fat
//!   pointer into an element's bytes, formed as a
//!   place inside the header aggregate with an
//!   element index appended, is priced through the
//!   buffer the header's pointer field names; the
//!   slice element read of a bare collection value
//!   sees through the collection's one-field wrapper
//!   to its vector). What keeps the claims is the
//!   composition past this family: the slice
//!   conversions for the reference-counted targets
//!   (`Rc<[u8]>` / `Arc<[u8]>` from a byte slice)
//!   produce the real aggregate under the bodies,
//!   and the kept `Rc` / `Arc` handle model answers
//!   it `expected a reference-counted handle, found
//!   ADT value` (the boxed enum-cast battery's
//!   surface). The battery below pins the model's
//!   surface, exact in both configurations.
//! - `ToOwned` retires: the `Debug` bodies over the
//!   body-built products were downstream of the same
//!   reading, and the products under `Debug` below
//!   are exact in both configurations now.
//! - `CStringSpecNewImpl` stays claimed. The bodies
//!   run native-identical for every direct consumer
//!   (the `Debug` stop over the body-built product
//!   was the same formatting-walk length, cured by
//!   the pointer-cast conversion keeping `ByteStr`
//!   casts fat), but the composition with the retired
//!   `into_boxed_c_str` still stops over the
//!   specialization-built buffer, so the entry stays
//!   claimed and this battery pins the model's
//!   service, which now covers the reference inputs.
//!
//! One model remainder of the family stays pinned
//! below, in the default configuration only: an
//! array receiver's `to_owned` (`&[i32; 2]` ->
//! `[i32; 2]`) returns an ADT value where the
//! destination place holds the array form, and the
//! model's assignment refuses it -- under the MIR
//! sysroot the retired body serves the conversion
//! and it completes.
//!
//! Every expectation below is the native compiler's
//! own output for the same guest (exit code, stdout,
//! and stderr) unless a note above says otherwise.
//! The MIR sysroot is a host artifact, not a repo one:
//! the tests locate it through `SPARAGMOS_MIR_SYSROOT`,
//! falling back to `~/sysroot-mir-1.100.0-rel`, and
//! skip when it is absent (CI has none, and its
//! behaviour must stay the default one). The
//! default-configuration tests need no sysroot and
//! always run.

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
        "sparagmos-driver-fromref-{}-{tag}",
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

/// A guest that stops in both configurations with the
/// given diagnostic on stderr.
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

/// The reference-source conversions themselves: every
/// shape stopped in both configurations before the
/// model's reference arm, on the model's type
/// mismatch.
#[test]
fn vec_from_reference_sources() {
    assert_both(
        "vecfromref",
        r#"fn main() {
    let v: Vec<i32> = vec![1, 2, 3, 4];
    let a: Vec<i32> = Vec::from(&v[..]);
    println!("from slice {:?} {}", a, a.len());
    let b: Vec<i32> = (&v[..]).into();
    println!("into slice {:?}", b);
    let c: &[i32] = a.as_slice();
    println!("as_slice {:?}", c);
    let arr: [i32; 3] = [5, 6, 7];
    let d: Vec<i32> = Vec::from(&arr[..]);
    println!("arr slice {:?}", d);
    let e: Vec<i32> = Vec::from(&arr);
    println!("arr ref {:?}", e);
    let f: Vec<u8> = Vec::from(&b"abc"[..]);
    println!("bytes {:?}", f);
    let g: Vec<String> = Vec::from(&[String::from("ab"), String::from("cde")][..]);
    println!("strings {:?}", g);
    let h: Vec<u8> = Vec::from(&[97u8, 0, 98]);
    println!("nul {:?}", h);
    println!("done");
}
"#,
        0,
        "from slice [1, 2, 3, 4] 4\n\
         into slice [1, 2, 3, 4]\n\
         as_slice [1, 2, 3, 4]\n\
         arr slice [5, 6, 7]\n\
         arr ref [5, 6, 7]\n\
         bytes [97, 98, 99]\n\
         strings [\"ab\", \"cde\"]\n\
         nul [97, 0, 98]\n\
         done\n",
        "",
    );
}

/// The `Into` spellings, the generic-consumer route,
/// and the miscellany of `From` shapes around them.
#[test]
fn into_and_generic_consumers() {
    assert_both(
        "intogeneric",
        r#"fn own_it<T, U>(v: T) -> U
where
    U: From<T>,
{
    U::from(v)
}
fn main() {
    let a: Vec<u8> = Vec::from("bytes");
    println!("bytes {:?}", a);
    let s = String::from("hi");
    let b: Vec<u8> = Vec::from(&*s);
    println!("from str deref {:?}", b);
    let i: i64 = i64::from(42i32);
    println!("int {}", i);
    let owned = String::from("plain");
    let via: String = "via into".into();
    println!("into {:?} {:?}", owned, via);
    let gv: Vec<u8> = own_it(&[9u8, 8][..]);
    println!("generic vec {:?}", gv);
    let gs: String = own_it("generic");
    println!("generic {}", gs);
    println!("done");
}
"#,
        0,
        "bytes [98, 121, 116, 101, 115]\n\
         from str deref [104, 105]\n\
         int 42\n\
         into \"plain\" \"via into\"\n\
         generic vec [9, 8]\n\
         generic generic\n\
         done\n",
        "",
    );
}

/// `Cow` sources: the borrowed and owned variants for
/// a `Vec` target, a `Cow<str>` for a `String` target,
/// and a `Cow<[u8]>` into `CString::new` (the
/// specialization entry's byte reader).
#[test]
fn cow_source_conversions() {
    assert_both(
        "cowsources",
        r#"use std::borrow::Cow;
use std::ffi::CString;
fn main() {
    let c1: Vec<i32> = Vec::from(Cow::Borrowed(&[7, 8, 9][..]));
    println!("vec cow borrowed {:?}", c1);
    let c2: Vec<i32> = Vec::from(Cow::Owned(vec![7, 8, 9]));
    println!("vec cow owned {:?}", c2);
    let text: String = String::from(Cow::Borrowed("cowtext"));
    println!("string cow {:?}", text);
    let text2: String = String::from(Cow::Owned(String::from("ownedcow")));
    println!("string cow owned {:?}", text2);
    let cb: Cow<'_, [u8]> = Cow::Borrowed(&[100u8, 101][..]);
    let cstr = CString::new(cb).unwrap();
    println!("cstr cow {}", cstr.to_bytes().len());
    println!("done");
}
"#,
        0,
        "vec cow borrowed [7, 8, 9]\n\
         vec cow owned [7, 8, 9]\n\
         string cow \"cowtext\"\n\
         string cow owned \"ownedcow\"\n\
         cstr cow 2\n\
         done\n",
        "",
    );
}

/// `CString::new` over the reference inputs, through
/// the specialization entry: byte consumers and the
/// `NulError` path agree in both configurations.
#[test]
fn cstring_new_reference_inputs() {
    assert_both(
        "cstrnewref",
        r#"use std::ffi::CString;
fn main() {
    let c1 = CString::new("text").unwrap();
    println!("str {}", c1.to_bytes().len());
    let arr = [97u8, 98];
    let c2 = CString::new(&arr).unwrap();
    println!("refarr {}", c2.to_bytes().len());
    let c3 = CString::new(&b"xy"[..]).unwrap();
    println!("refslice {}", c3.to_bytes().len());
    let c4 = CString::new(vec![99u8]).unwrap();
    println!("vec {}", c4.to_bytes().len());
    let c5 = CString::new(String::from("owned")).unwrap();
    println!("string {}", c5.to_bytes().len());
    let bad = CString::new(&[97u8, 0, 98][..]);
    match bad {
        Ok(_) => println!("bad ok"),
        Err(e) => println!("bad err pos {} vec {:?}", e.nul_position(), e.into_vec()),
    }
    println!("done");
}
"#,
        0,
        "str 4\n\
         refarr 2\n\
         refslice 2\n\
         vec 1\n\
         string 5\n\
         bad err pos 1 vec [97, 0, 98]\n\
         done\n",
        "",
    );
}

/// The function-item shapes of the family's traits
/// over reference sources.
#[test]
fn from_fn_items() {
    assert_both(
        "fromfnitems",
        r#"fn main() {
    let f = <Vec<u8> as From<&[u8]>>::from;
    let v = f(&[5, 6]);
    println!("from fn {:?}", v);
    let g = <&str as std::convert::Into<String>>::into;
    let s = g("fn into");
    println!("into fn {:?}", s);
    println!("done");
}
"#,
        0,
        "from fn [5, 6]\n\
         into fn \"fn into\"\n\
         done\n",
        "",
    );
}

/// `ToOwned` products consumed by value: exact in
/// both configurations, under the model before and
/// under the retired claim's body now.
#[test]
fn to_owned_value_consumers() {
    assert_both(
        "toownedvalues",
        r#"use std::borrow::ToOwned;
use std::ffi::{CStr, CString};
fn main() {
    let cs = CString::new("cstr text").unwrap();
    let c: &CStr = &cs;
    let owned: CString = c.to_owned();
    println!("cstr len {} eq {}", owned.to_bytes().len(), owned == cs);
    let v: Vec<String> = vec![String::from("x"), String::from("yy")];
    let sl: &[String] = &v;
    let owned_v: Vec<String> = sl.to_owned();
    println!("slice len {} second {}", owned_v.len(), owned_v[1].len());
    let s: &str = "hello";
    let owned_s: String = s.to_owned();
    println!("str len {}", owned_s.len());
    let bytes: &[u8] = &[65, 66];
    let owned_b: Vec<u8> = bytes.to_owned();
    println!("bytes sum {}", owned_b.iter().sum::<u8>());
    println!("done");
}
"#,
        0,
        "cstr len 9 eq true\n\
         slice len 2 second 2\n\
         str len 5\n\
         bytes sum 131\n\
         done\n",
        "",
    );
}

/// `ToOwned` products under `Debug`: exact in both
/// configurations. (The MIR half's `CStr` line once
/// carried the trailing NUL -- the C-string family's
/// remainder for model-built values; the product here
/// is body-built, and renders exact.)
#[test]
fn to_owned_debug_forms() {
    let src = r#"use std::borrow::ToOwned;
use std::ffi::{CStr, CString};
fn main() {
    let cs = CString::new("cstr text").unwrap();
    let c: &CStr = &cs;
    let owned = c.to_owned();
    println!("cstr {:?}", owned);
    let ss: &[String] = &[String::from("e1"), String::from("e2")];
    let sv: Vec<String> = ss.to_owned();
    println!("strs {:?}", sv);
    println!("done");
}
"#;
    let dir = temp_dir("toowneddbg");
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_run(
        "toowneddbg/default",
        &out,
        0,
        "cstr \"cstr text\"\n\
         strs [\"e1\", \"e2\"]\n\
         done\n",
        "",
    );
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_run(
        "toowneddbg/mir",
        &out,
        0,
        "cstr \"cstr text\"\n\
         strs [\"e1\", \"e2\"]\n\
         done\n",
        "",
    );
}

/// An array receiver's `to_owned`: the default
/// configuration's model produces an ADT value for an
/// array-typed place and the assignment refuses it;
/// under the MIR sysroot the retired claim's body
/// serves the conversion and it completes exact.
#[test]
fn to_owned_array_receiver() {
    let src = r#"use std::borrow::ToOwned;
fn main() {
    let arr: &[i32; 2] = &[9, 10];
    let v: [i32; 2] = arr.to_owned();
    println!("arr {:?}", v);
    println!("done");
}
"#;
    let dir = temp_dir("toownedarray");
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_stop(
        "toownedarray/default",
        &out,
        "type mismatch in assignment: expected Array(Int(I32), 2), found ADT value",
    );
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_run("toownedarray/mir", &out, 0, "arr [9, 10]\ndone\n", "");
}
