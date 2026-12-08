//! The mutable byte view of a string under the MIR
//! sysroot (phase 2, Issue #1163): census family
//! (b)-4's `StrAsBytesMut` and `StrMakeAsciiCase`,
//! retired where std's own bodies serve them exactly.
//!
//! The bodies share one step: `str::as_bytes_mut`
//! forms its result through a `*mut str as *mut [u8]`
//! pointer cast, and `make_ascii_uppercase` /
//! `make_ascii_lowercase` are the byte view's own
//! index loop over that result. The cast's conversion
//! passed the operand through unchanged, so the byte
//! view still denoted the abstract string form and an
//! index write through it was refused ("expected
//! array value, found string"); the read side was
//! already served, because an index read over a
//! string answers the byte at the index.
//!
//! The conversion now answers a mutable fat-pointer
//! cast from a `str` pointee to a `[u8]` pointee with
//! `Rvalue::StrToBytes`, whose evaluation
//! re-denominates the denoted storage in place into
//! the byte-element form -- the same rewrite the
//! modelled `str::as_bytes_mut` performs on the
//! receiver's cell before handing the same view out,
//! and the form the string readers coerce back to
//! text, so later reads through the string view of
//! the same storage are undisturbed. The rewrite
//! fires when the storage holds a string: the
//! abstract form as it stands, or a body-built
//! `String` value's real aggregate form, whose text
//! the string readers take from its buffer. Storage
//! in any other form (guest-memory byte storage
//! above all) keeps the operand unchanged, so the
//! cast introduces no failure of its own. A shared
//! (immutable) byte view needs no re-denomination:
//! its reads already compose over the string form.
//! Two neighbouring judgements the bodies rely on
//! once the view exists:
//!
//! - `PtrMetadata` over a reference denoting the
//!   byte-element form answers the element count
//!   (the form is a sequence of one-byte elements,
//!   as a tuple value's metadata is its item count);
//!   the case loop reads its bound that way when the
//!   receiver reaches it as a thin reference.
//! - A fat borrow of a place holding a `String` in
//!   its real aggregate form takes the wrapped
//!   vector's live length as its metadata, not the
//!   wrapper's field count -- the length the
//!   receiver of a body-built string's byte view is
//!   formed with.
//!
//! Scope, measured: the re-denomination belongs to
//! the pointer cast (and its reference form), which
//! is the crossing the bodies -- and a guest's own
//! `as` cast -- perform. A `mem::transmute` between
//! the same pointer types is converted by other
//! paths and keeps the pass-through behaviour in
//! both configurations, exactly as on the base
//! commit: a write through a transmuted reference
//! still stops at the string form. In the default
//! configuration the models serve both kinds as
//! before, and every shape below that runs there is
//! exact there; two shapes are pinned under the MIR
//! sysroot only because their `&mut str` comes from
//! `String::as_mut_str`, whose value the default
//! configuration's models write through a constant
//! aggregate target and refuse -- a stop that is
//! identical on the base commit and belongs to that
//! model's target shape, not to this family.
//!
//! The family's former siblings have both since
//! retired: `StrContains` with the pattern-surface
//! retirement (the `simd_contains` fast path runs
//! through the body under the MIR sysroot;
//! `driver_simd_splat`), and
//! `OsStringIntoBoxedOsStr` with the
//! unsized-transmute family (the conversion serves
//! the wrapper-chain identity under the MIR sysroot;
//! `driver_unsized_transmute`).
//!
//! Every expectation below is the native compiler's
//! own output for the same guest (exit code, stdout,
//! stderr), required in the default configuration
//! and under the MIR sysroot alike, except where a
//! note above says otherwise. The MIR sysroot is a
//! host artifact, not a repo one: the tests locate
//! it through `SPARAGMOS_MIR_SYSROOT`, falling back
//! to `~/sysroot-mir-1.100.0-rel`, and skip when it
//! is absent (CI has none, and its behaviour must
//! stay the default one). The default-configuration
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
        "sparagmos-driver-strcast-{}-{tag}",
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

/// Run `src` under the MIR sysroot only (skipped when
/// this host has none) and require the exact exit code
/// and stream contents.
fn assert_mir(tag: &str, src: &str, code: i32, stdout: &str) {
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
    assert_run(&format!("{tag}/mir"), &out, code, stdout, "");
}

#[test]
fn as_bytes_mut_index_writes() {
    assert_both(
        "abm-index",
        r#"fn main() {
    let mut s = String::from("abc xyz");
    unsafe {
        let b = s.as_bytes_mut();
        println!("len {}", b.len());
        b[0] = b'A';
        b[4] = b'X';
    }
    println!("{}", s);
    println!("{:?}", s.as_bytes());
    println!("{}", s.chars().count());
}
"#,
        0,
        "len 7\nAbc Xyz\n[65, 98, 99, 32, 88, 121, 122]\n7\n",
        "",
    );
}

#[test]
fn as_bytes_mut_iter_mut_boxed() {
    assert_both(
        "abm-iter",
        r#"fn main() {
    let mut boxed: Box<str> = "hello".into();
    unsafe {
        let b = boxed.as_bytes_mut();
        for c in b.iter_mut() { *c = c.to_ascii_uppercase(); }
    }
    println!("{}", boxed);
    let mut v = String::from_utf8(vec![b'a', b'B', b'c']).unwrap();
    unsafe { v.as_bytes_mut()[1] = b'x'; }
    println!("{}", v);
}
"#,
        0,
        "HELLO\naxc\n",
        "",
    );
}

/// The byte view over strings whose value the bodies
/// themselves built (`String::new`, the push shapes):
/// the storage is the real aggregate form, and the
/// view's length is the string's live length in
/// every shape, the empty string included.
#[test]
fn as_bytes_mut_built_strings() {
    assert_both(
        "abm-built",
        r#"fn main() {
    let mut a = String::new();
    unsafe { println!("new {}", a.as_bytes_mut().len()); }
    let mut b = String::from("");
    unsafe { println!("empty {}", b.as_bytes_mut().len()); }
    let mut c = String::new();
    c.push_str("xy");
    unsafe {
        let v = c.as_bytes_mut();
        println!("grown {}", v.len());
        v[0] = b'Z';
    }
    println!("{}", c);
    let mut d = String::new();
    d.push('q');
    unsafe { println!("push {}", d.as_bytes_mut().len()); }
}
"#,
        0,
        "new 0\nempty 0\ngrown 2\nZy\npush 1\n",
        "",
    );
}

#[test]
fn as_bytes_mut_long_string_tail_writes() {
    assert_both(
        "abm-long",
        r#"fn main() {
    let mut big = String::from("0123456789abcdefghijklmnopqrstuvwxyzABCD");
    unsafe {
        let b = big.as_bytes_mut();
        b[39] = b'!';
        b[36] = b'?';
        println!("len {}", b.len());
    }
    println!("{}", big);
}
"#,
        0,
        "len 40\n0123456789abcdefghijklmnopqrstuvwxyz?BC!\n",
        "",
    );
}

#[test]
fn make_ascii_case_strings() {
    assert_both(
        "mac-strings",
        r#"fn main() {
    let mut s = String::from("HeLLo");
    s.make_ascii_uppercase();
    println!("{}", s);
    s.make_ascii_lowercase();
    println!("{}", s);
    let mut grown = String::new();
    grown.push_str("aBc");
    grown.make_ascii_uppercase();
    println!("{}", grown);
    let mut e = String::new();
    e.make_ascii_uppercase();
    println!("[{}]", e);
}
"#,
        0,
        "HELLO\nhello\nABC\n[]\n",
        "",
    );
}

#[test]
fn make_ascii_case_receivers() {
    assert_both(
        "mac-receivers",
        r#"fn main() {
    let mut s = String::from("aBc");
    let m: &mut str = &mut s;
    m.make_ascii_uppercase();
    println!("{}", s);
    let mut b: Box<str> = "xYz".into();
    b.make_ascii_lowercase();
    println!("{}", b);
}
"#,
        0,
        "ABC\nxyz\n",
        "",
    );
}

/// The `as_mut_str` receiver shapes: exact under the
/// MIR sysroot through the bodies. In the default
/// configuration the same guests stop on the base
/// commit as well (see the module docs), so only the
/// MIR half is pinned.
#[test]
fn as_mut_str_receiver_shapes_mir() {
    assert_mir(
        "abm-asmutstr",
        r#"fn main() {
    let mut s = String::from("aBc");
    let m: &mut str = s.as_mut_str();
    unsafe {
        let b = m.as_bytes_mut();
        b[0] = b'X';
    }
    println!("{}", s);
}
"#,
        0,
        "XBc\n",
    );
    assert_mir(
        "mac-asmutstr",
        r#"fn main() {
    let mut s = String::from("aBc");
    let m: &mut str = s.as_mut_str();
    m.make_ascii_uppercase();
    println!("{}", s);
}
"#,
        0,
        "ABC\n",
    );
}

/// A guest's own `*mut str as *mut [u8]` cast: the
/// same re-denomination the bodies rely on, with the
/// writes read back through the string view.
#[test]
fn direct_str_to_byte_slice_cast() {
    assert_both(
        "direct-cast",
        r#"fn main() {
    let mut s = String::from("aBc");
    let m: &mut str = &mut s;
    unsafe {
        let b = m as *mut str as *mut [u8];
        (*b)[0] = b'X';
        (*b)[2] = b'Z';
    }
    println!("{}", s);
}
"#,
        0,
        "XBZ\n",
        "",
    );
}

/// A byte view over a substring: the writes land in
/// the range and the enclosing string stays
/// coherent. Under the MIR sysroot only: in the
/// default configuration the range `IndexMut` on a
/// `str` is not runtime-supported, a stop that
/// precedes this family on the base commit too.
#[test]
fn substring_byte_view_mir() {
    assert_mir(
        "substring",
        r#"fn main() {
    let mut s = String::from("0123456789");
    {
        let sub = &mut s[2..6];
        unsafe {
            let b = sub.as_bytes_mut();
            b[0] = b'X';
            b[3] = b'Y';
        }
        println!("sub={}", sub);
    }
    println!("{}", s);
    let mut t = String::from("hello");
    {
        let sub = &mut t[1..4];
        sub.make_ascii_uppercase();
    }
    println!("{}", t);
}
"#,
        0,
        "sub=X34Y\n01X34Y6789\nhELLo\n",
    );
}
