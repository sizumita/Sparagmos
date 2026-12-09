//! The with-capacity buffer family under a MIR sysroot,
//! end to end: `Path::with_extension`
//! (`PathWithExtension`) and `CString::new`'s
//! specialization entry (`CStringSpecNewImpl`) -- the
//! last claimed kinds of census families (b)-3 and
//! (b)-8 -- serve from std's own MIR, over the buffer
//! form both constructions share: an allocation made
//! with capacity and filled by a bulk copy
//! (`extend_from_slice_unchecked` for the path body,
//! the specialization's own buffer build for the
//! C string). Three shared judgements carry the
//! displaced reads over that form:
//!
//! * The stem end's address: the buffer's stored data
//!   pointer spells its target through the
//!   position-zero wrapper chain (an element-0 step
//!   and the field-0 entries), which the element-block
//!   translation leaves structural; a target whose
//!   translated projection is wholly position-zero
//!   steps prices at the block's own base address
//!   (the `Alloc` arm of `target_address`), where the
//!   generic walks declined and the pointer fell back
//!   to the constant region -- so `_set_extension`'s
//!   truncate length (stem end minus buffer start)
//!   read as the buffer's whole length and the new
//!   extension appended instead of replacing.
//! * The `== b".."` guard's two-byte load over the
//!   file name sliced out of the buffer: an
//!   array-typed place over a byte-denominated
//!   element block composes the consecutive bytes at
//!   the position its steps denote -- index steps and
//!   byte displacements summing, one-field wrapper
//!   steps transparent -- from the block's stored
//!   value, or, for a block whose storage never took
//!   a value form (the bulk-copied buffer itself),
//!   from guest memory under the recorded width-1
//!   denomination and the allocator's recorded layout
//!   (`byte_view_indexed_array_load`). The ordinary
//!   projection answered the one byte at the position.
//! * The same guard's comparison route: a sequence
//!   element read over a sub-slice target composes
//!   the window's own offset into the element step
//!   (the window arm of `seq_element_target`), as the
//!   trailing-index composition composes its start;
//!   the bare index read the buffer's head bytes
//!   where the window's bytes belong.
//!
//! The C string composition the (b)-8 record kept --
//! the specialization-built value composed with the
//! retired `into_boxed_c_str`, its byte-slice
//! iteration and displaced index reads over the
//! body-built buffer -- runs native-identical through
//! the same compositions, and the `Debug` bodies over
//! the body-built production render exact (the
//! model-built production's terminator-showing
//! rendering was the kept claim's, pinned until now
//! by the `driver_cstr_retire` and
//! `driver_bodyform_retire` batteries).
//!
//! Census effect: families (b)-3 and (b)-8 both
//! close; the retireable backlog falls from 46 to 44.
//!
//! Every expectation below is the native compiler's
//! own output for the same guest (exit code, stdout,
//! stderr), in both configurations. On the base
//! commit every guest below was already exact in the
//! default configuration (the models serve the two
//! entries there, and the shared judgements' shapes
//! do not arise), and the judgements move only
//! MIR-configuration shapes: the with-capacity
//! `set_extension` mispriced (`a/bb.txt.rs` for
//! `a/bb.rs`), the sub-slice guard misjudged, and
//! the C string `Debug` bodies rendered the
//! model-built terminator.
//!
//! The MIR sysroot is a host artifact, not a repo one:
//! the tests locate it through `SPARAGMOS_MIR_SYSROOT`,
//! falling back to `~/sysroot-mir-1.100.0-rel`, and skip
//! when it is absent (CI has none, and its behaviour
//! must stay the default one). The default-configuration
//! tests need no sysroot and always run. Guest
//! arguments are runtime values (`std::hint::black_box`
//! keeps rustc from folding the operations into
//! constants).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Fixture directories this test process created under the
/// system temp directory, removed when the process exits.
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
        "sparagmos-driver-withcap-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

/// The MIR sysroot to test against, when this host has one.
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

fn run_driver(src: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .args(extra)
        .output()
        .expect("failed to run sparagmos-driver")
}

/// Run `src` under the MIR sysroot and require success with
/// exactly `expected` on stdout. Skips (returns) when the
/// host has no MIR sysroot.
fn assert_mir_output(tag: &str, src: &str, expected: &str) {
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "guest {tag} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "guest {tag} printed the wrong stdout"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "",
        "guest {tag} printed on stderr"
    );
}

/// Run `src` in the default configuration and require
/// success with exactly `expected` on stdout.
fn assert_default_output(tag: &str, src: &str, expected: &str) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "guest {tag} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "guest {tag} printed the wrong stdout"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "",
        "guest {tag} printed on stderr"
    );
}

const WITH_EXT_GUEST: &str = r#"
use std::path::Path;
fn show(tag: &str, p: &str, ext: &str) {
    let q = Path::new(std::hint::black_box(p)).with_extension(std::hint::black_box(ext));
    println!("{}={}", tag, q.display());
}
fn main() {
    show("n2a", "a/b.", "rs");
    show("n2b", "a/..", "rs");
    show("n2c", "a/.x", "rs");
    show("n3", "a/b.x", "rs");
    show("n4", "ab/cd.e", "rs");
    show("std", "a/b.txt", "rs");
    show("empty", "a/b.txt", "");
    show("noext", "dir/name", "tar.gz");
    show("deep", "a/b/c/d.txt", "md");
    show("long", "a/longfilename.txt", "rs");
    println!("done");
}
"#;
const WITH_EXT_EXPECTED: &str = r#"n2a=a/b.rs
n2b=a/..
n2c=a/.x.rs
n3=a/b.rs
n4=ab/cd.rs
std=a/b.rs
empty=a/b
noext=dir/name.tar.gz
deep=a/b/c/d.md
long=a/longfilename.rs
done
"#;
#[test]
fn with_extension_forms_run_std_mir() {
    assert_mir_output("with_extension_forms", WITH_EXT_GUEST, WITH_EXT_EXPECTED);
}

#[test]
fn with_extension_forms_default_config() {
    assert_default_output(
        "with_extension_forms-default",
        WITH_EXT_GUEST,
        WITH_EXT_EXPECTED,
    );
}

const WITHCAP_PUSH_GUEST: &str = r#"
use std::path::PathBuf;
fn main() {
    let mut b = PathBuf::with_capacity(16);
    b.push(std::hint::black_box("a/bb.txt"));
    println!("built={}", b.display());
    let ok = b.set_extension(std::hint::black_box("rs"));
    println!("ok={} now={}", ok, b.display());
    let mut c = PathBuf::with_capacity(16);
    c.push(std::hint::black_box("a/b.txt"));
    let ok2 = c.set_extension(std::hint::black_box("rs"));
    println!("ok2={} now={}", ok2, c.display());
    let mut d = PathBuf::with_capacity(4);
    d.push(std::hint::black_box("x.y"));
    let ok3 = d.set_extension(std::hint::black_box("z"));
    println!("ok3={} now={}", ok3, d.display());
    println!("done");
}
"#;
const WITHCAP_PUSH_EXPECTED: &str = r#"built=a/bb.txt
ok=true now=a/bb.rs
ok2=true now=a/b.rs
ok3=true now=x.z
done
"#;
#[test]
fn withcap_push_set_extension_run_std_mir() {
    assert_mir_output(
        "withcap_push_set_extension",
        WITHCAP_PUSH_GUEST,
        WITHCAP_PUSH_EXPECTED,
    );
}

#[test]
fn withcap_push_set_extension_default_config() {
    assert_default_output(
        "withcap_push_set_extension-default",
        WITHCAP_PUSH_GUEST,
        WITHCAP_PUSH_EXPECTED,
    );
}

const GUARD_GUEST: &str = r#"
fn check(tag: &str, buf: &[u8], from: usize) {
    let name = &buf[from..];
    let eq = name == b"..";
    let w: u16 = if name.len() == 2 {
        u16::from_le_bytes(name.try_into().unwrap())
    } else {
        0
    };
    println!("{} eq={} w={:#x}", tag, eq, w);
}
fn main() {
    let mut v: Vec<u8> = Vec::with_capacity(16);
    v.extend_from_slice(std::hint::black_box(b"a/b."));
    check("extend", &v, 2);
    let mut w: Vec<u8> = Vec::new();
    w.extend_from_slice(std::hint::black_box(b"xy.."));
    check("dotdot", &w, 2);
    let u = std::hint::black_box(b"a/b.txt".to_vec());
    check("tovec", &u, 2);
    println!("done");
}
"#;
const GUARD_EXPECTED: &str = r#"extend eq=false w=0x2e62
dotdot eq=true w=0x2e2e
tovec eq=false w=0x0
done
"#;
#[test]
fn subslice_dotdot_guard_run_std_mir() {
    assert_mir_output("subslice_dotdot_guard", GUARD_GUEST, GUARD_EXPECTED);
}

#[test]
fn subslice_dotdot_guard_default_config() {
    assert_default_output(
        "subslice_dotdot_guard-default",
        GUARD_GUEST,
        GUARD_EXPECTED,
    );
}

const CSTRING_COMPOSITION_GUEST: &str = r#"
use std::ffi::CString;
fn main() {
    let c = CString::new(std::hint::black_box("boxed")).unwrap();
    let b = c.into_boxed_c_str();
    let bytes = b.to_bytes_with_nul();
    let sum: u32 = bytes.iter().map(|x| *x as u32).sum();
    println!("sum={} b1={}", sum, bytes[1]);
    println!("dbg {:?}", b);
    let v = CString::new(std::hint::black_box(vec![98u8, 111, 120, 101, 100])).unwrap();
    println!("vdbg {:?}", v);
    println!("vbytes {:?}", v.to_bytes());
    let s = CString::new(std::hint::black_box(&b"xy"[..])).unwrap();
    println!("sdbg {:?}", s);
    let back = CString::from(b);
    println!("back={}", back.to_str().unwrap());
    println!("done");
}
"#;
const CSTRING_COMPOSITION_EXPECTED: &str = r#"sum=530 b1=111
dbg "boxed"
vdbg "boxed"
vbytes [98, 111, 120, 101, 100]
sdbg "xy"
back=boxed
done
"#;
#[test]
fn cstring_spec_composition_run_std_mir() {
    assert_mir_output(
        "cstring_spec_composition",
        CSTRING_COMPOSITION_GUEST,
        CSTRING_COMPOSITION_EXPECTED,
    );
}

#[test]
fn cstring_spec_composition_default_config() {
    assert_default_output(
        "cstring_spec_composition-default",
        CSTRING_COMPOSITION_GUEST,
        CSTRING_COMPOSITION_EXPECTED,
    );
}

const CSTRING_LONG_GUEST: &str = r#"
use std::ffi::{CStr, CString};
fn main() {
    let s = CString::new(std::hint::black_box("abcdefghijklmnopqrstuvwxyz12")).unwrap();
    let sum: u32 = s.to_bytes().iter().map(|x| *x as u32).sum();
    println!("sum={} len={}", sum, s.to_bytes().len());
    let k = CStr::from_bytes_with_nul(b"boxed\0").unwrap();
    println!("eq={}", s.as_c_str() == k);
    let t = CString::new(std::hint::black_box("boxed")).unwrap();
    println!("eq2={}", t.as_c_str() == k);
    println!("done");
}
"#;
const CSTRING_LONG_EXPECTED: &str = r#"sum=2946 len=28
eq=false
eq2=true
done
"#;
#[test]
fn cstring_spec_long_run_std_mir() {
    assert_mir_output("cstring_spec_long", CSTRING_LONG_GUEST, CSTRING_LONG_EXPECTED);
}

#[test]
fn cstring_spec_long_default_config() {
    assert_default_output(
        "cstring_spec_long-default",
        CSTRING_LONG_GUEST,
        CSTRING_LONG_EXPECTED,
    );
}
