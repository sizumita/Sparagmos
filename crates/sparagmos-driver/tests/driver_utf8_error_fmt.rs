//! Core error-type formatting through collected bodies:
//! `core::str::Utf8Error`'s `Display`, the `Utf8Chunks`
//! iterator's `Debug`, and the neighbouring collected
//! `Display` bodies that share the formatting path.
//!
//! The mechanism this lane fixes sits in the pointer-offset
//! judgement for constant aggregates (`offset_target` in the
//! interpreter's address module). Rust 1.100's `fmt` bodies
//! walk a packed template block: `Arguments::new` decodes the
//! pieces out of one constant byte block, forming each
//! piece's data pointer by offsetting into the block (piece
//! zero's data starts one byte in). The offset judgement
//! applied such an offset into a constant `Bytes` / `Tuple`
//! eagerly: it substituted the element value at the count as
//! the pointer's new base. A single read through the pointer
//! still denoted the position, but the base held no sequence,
//! so the bulk copy that moves a piece into the writer's
//! buffer (`Vec::append_elements` under `String::push_str`)
//! read its first byte out of the extracted scalar and
//! stopped when the sibling walk projected the next element
//! index into that scalar, past its word -- in `Utf8Error`'s
//! case the stop surfaced as "index 16 past the end of the
//! stored value (length 16)", and inside `println!` it
//! cascaded into the exit cleanup's already-borrowed panic.
//! The position now stays as an index projection on the
//! constant itself -- the form the one-past-the-end position
//! and the projected-offset arm already produced -- so
//! sequence reads range over the constant's own elements from
//! that position. A byte constant's index denominates in
//! bytes, so the form serves a byte-sized or untyped element
//! count; wider elements over a byte constant, out-of-range
//! and negative counts keep the eager form's verdicts.
//!
//! Everything in the MIR battery stopped on the base commit:
//! the `Display` guests with the projection stop (or its
//! `println!` cascade), the `Utf8Chunks` `Debug` and the
//! `Ipv4Addr` guests with "read through a pointer displaced
//! 2 bytes from a value boundary" inside the same template
//! walk. The default configuration's side of this family is
//! unchanged and deliberately not claimed here: its
//! structural formatter refuses an ADT value whose impl is
//! unconverted ("Display formatting for an ADT value"), and
//! serving it there would take a per-type model, not a
//! mechanism fix; its `Utf8Chunks` `Debug` likewise keeps
//! the structural byte-list rendering of `source`, and its
//! modelled iterator step still rejects the chunks iterator
//! (lane 26's record). `Utf8Error::to_string` is pinned in
//! the MIR configuration only: on the base this lane
//! branched from, the `ToString` claim still routed it to
//! the structural formatter, and lane 27's retirement of
//! that claim (PR #1207) is what lets the call run the real
//! body through the walk fixed here; the default
//! configuration still routes it to the structural
//! formatter and stops with the `Display` remainder above.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-utf8-error-fmt-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn fixture(dir: &std::path::Path, name: &str, contents: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, contents).unwrap();
    path
}

fn mir_sysroot() -> Option<PathBuf> {
    if let Ok(root) = std::env::var("SPARAGMOS_MIR_SYSROOT") {
        let path = PathBuf::from(root);
        if path.is_dir() {
            return Some(path);
        }
    }
    let home = std::env::var("HOME").ok()?;
    let path = PathBuf::from(home).join("sysroot-mir-1.100.0-rel");
    path.is_dir().then_some(path)
}

fn run_driver(src: &std::path::Path, extra: &[&str], stdin_bytes: &[u8]) -> Output {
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

fn assert_default_run(tag: &str, src: &str, code: i32, stdout: &str, stderr: &str) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_run(tag, &out, code, stdout, stderr);
}

/// Run `src` under the MIR sysroot and require the exact
/// exit code and stream contents. Skips (returns) when the
/// host has no MIR sysroot.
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

fn assert_both(tag: &str, src: &str, stdout: &str) {
    assert_default_run(&format!("{tag}-default"), src, 0, stdout, "");
    assert_mir_run(&format!("{tag}-mir"), src, 0, stdout, "");
}

/// The control surface that already worked in both
/// configurations: `Utf8Error`'s `Debug` and its accessors.
const CONTROL_GUEST: &str = r#"
fn main() {
    let bytes = [0x66u8, 0x80];
    let e = std::str::from_utf8(&bytes).unwrap_err();
    println!("{:?}", e);
    println!("{} {}", e.valid_up_to(), e.error_len().unwrap());
    let bytes2 = [0xE2u8, 0x82];
    let e2 = std::str::from_utf8(&bytes2).unwrap_err();
    println!("{:?}", e2);
    println!("incomplete={}", e2.error_len().is_none());
}
"#;

#[test]
fn utf8_error_debug_and_accessors() {
    assert_both(
        "utf8-error-control",
        CONTROL_GUEST,
        concat!(
            "Utf8Error { valid_up_to: 1, error_len: Some(1) }\n",
            "1 1\n",
            "Utf8Error { valid_up_to: 0, error_len: None }\n",
            "incomplete=true\n",
        ),
    );
}

/// `Display` through `println!`, `format!`, `write!` into
/// a `String` and `ToString::to_string` (the last runs the
/// real `ToString` body since lane 27 retired its claim):
/// every route runs the collected body's template walk.
const DISPLAY_ROUTES_GUEST: &str = r#"
fn main() {
    let bytes = [0x66u8, 0x80];
    let e = std::str::from_utf8(&bytes).unwrap_err();
    println!("{}", e);
    let s = format!("[{}]", e);
    println!("{}", s);
    let t = e.to_string();
    println!("{}", t);
    println!("[{}]", e.to_string());
    use std::fmt::Write as _;
    let mut w = String::new();
    write!(w, "{}", e).unwrap();
    println!("{}", w);
    let mut w2 = String::new();
    write!(w2, "err={}!", e).unwrap();
    println!("{}", w2);
}
"#;

#[test]
fn utf8_error_display_routes() {
    assert_mir_run(
        "utf8-error-display-routes",
        DISPLAY_ROUTES_GUEST,
        0,
        concat!(
            "invalid utf-8 sequence of 1 bytes from index 1\n",
            "[invalid utf-8 sequence of 1 bytes from index 1]\n",
            "invalid utf-8 sequence of 1 bytes from index 1\n",
            "[invalid utf-8 sequence of 1 bytes from index 1]\n",
            "invalid utf-8 sequence of 1 bytes from index 1\n",
            "err=invalid utf-8 sequence of 1 bytes from index 1!\n",
        ),
        "",
    );
}

/// The invalid-sequence shapes: `error_len` of 1, 2 and 3
/// bytes at different `valid_up_to` positions. (The impl
/// writes through `write!` and never calls `pad`, so width
/// and precision flags are ignored natively; the last three
/// lines pin that the collected body matches.)
const DISPLAY_SHAPES_GUEST: &str = r#"
fn main() {
    let e = std::str::from_utf8(&[0xE2u8, 0x82, 0x41]).unwrap_err();
    println!("{}", e);
    println!("{}", e.to_string());
    let e = std::str::from_utf8(&[0x61u8, 0xF0, 0x9F, 0x92, 0x41]).unwrap_err();
    println!("{}", e);
    let e = std::str::from_utf8(&[0x80u8]).unwrap_err();
    println!("{}", e);
    println!("{:^55}", e);
    println!("{:.10}", e);
    println!("{:>55.10}", e);
    println!("{:*>55}", e);
}
"#;

#[test]
fn utf8_error_display_shapes_and_flags() {
    assert_mir_run(
        "utf8-error-display-shapes",
        DISPLAY_SHAPES_GUEST,
        0,
        concat!(
            "invalid utf-8 sequence of 2 bytes from index 0\n",
            "invalid utf-8 sequence of 2 bytes from index 0\n",
            "invalid utf-8 sequence of 3 bytes from index 1\n",
            "invalid utf-8 sequence of 1 bytes from index 0\n",
            "invalid utf-8 sequence of 1 bytes from index 0\n",
            "invalid utf-8 sequence of 1 bytes from index 0\n",
            "invalid utf-8 sequence of 1 bytes from index 0\n",
            "invalid utf-8 sequence of 1 bytes from index 0\n",
        ),
        "",
    );
}

/// The incomplete-sequence shapes: a truncated sequence at
/// the end of the input reports no `error_len`.
const DISPLAY_INCOMPLETE_GUEST: &str = r#"
fn main() {
    let e = std::str::from_utf8(&[0xE2u8, 0x82]).unwrap_err();
    println!("{}", e);
    let e2 = std::str::from_utf8(&[0x61u8, 0xF0, 0x9F, 0x92]).unwrap_err();
    println!("{}", e2);
    println!("{}", e2.to_string());
    let e3 = std::str::from_utf8(&[0xC3u8]).unwrap_err();
    println!("{}", e3);
}
"#;

#[test]
fn utf8_error_display_incomplete() {
    assert_mir_run(
        "utf8-error-display-incomplete",
        DISPLAY_INCOMPLETE_GUEST,
        0,
        concat!(
            "incomplete utf-8 byte sequence from index 0\n",
            "incomplete utf-8 byte sequence from index 1\n",
            "incomplete utf-8 byte sequence from index 1\n",
            "incomplete utf-8 byte sequence from index 0\n",
        ),
        "",
    );
}

/// `String::from_utf8`'s error: `FromUtf8Error`'s `Display`
/// forwards to the inner `Utf8Error`, its `Debug` renders
/// the bytes and the error, and `utf8_error()` / `into_bytes`
/// round-trip.
const FROM_UTF8_GUEST: &str = r#"
fn main() {
    let fe = String::from_utf8(vec![0xFFu8, 0x41]).unwrap_err();
    println!("{}", fe);
    println!("{}", fe.to_string());
    println!("{:?}", fe);
    println!("{}", fe.utf8_error());
    println!("{:?}", fe.into_bytes());
    let fe2 = String::from_utf8(vec![0x61u8, 0xC3]).unwrap_err();
    println!("{}", fe2);
}
"#;

#[test]
fn from_utf8_error_display_chain() {
    assert_mir_run(
        "from-utf8-error-display",
        FROM_UTF8_GUEST,
        0,
        concat!(
            "invalid utf-8 sequence of 1 bytes from index 0\n",
            "invalid utf-8 sequence of 1 bytes from index 0\n",
            "FromUtf8Error { bytes: [255, 65], error: Utf8Error { valid_up_to: 0, error_len: Some(1) } }\n",
            "invalid utf-8 sequence of 1 bytes from index 0\n",
            "[255, 65]\n",
            "incomplete utf-8 byte sequence from index 1\n",
        ),
        "",
    );
}

/// A guest error enum whose `Display` forwards to the inner
/// `Utf8Error`, through a direct print and through
/// `Box<dyn Error>`.
const GUEST_ENUM_GUEST: &str = r#"
use std::fmt;

enum MyErr {
    Utf(std::str::Utf8Error),
}

impl fmt::Display for MyErr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MyErr::Utf(e) => write!(f, "wrapped: {}", e),
        }
    }
}

impl fmt::Debug for MyErr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MyErr::Utf(e) => write!(f, "MyErr::Utf({:?})", e),
        }
    }
}

impl std::error::Error for MyErr {}

fn main() {
    let bytes = [0x80u8];
    let e = std::str::from_utf8(&bytes).unwrap_err();
    let m = MyErr::Utf(e);
    println!("{}", m);
    println!("{:?}", m);
    let boxed: Box<dyn std::error::Error> = Box::new(m);
    println!("{}", boxed);
}
"#;

#[test]
fn utf8_error_inside_guest_error_enum() {
    assert_mir_run(
        "utf8-error-guest-enum",
        GUEST_ENUM_GUEST,
        0,
        concat!(
            "wrapped: invalid utf-8 sequence of 1 bytes from index 0\n",
            "MyErr::Utf(Utf8Error { valid_up_to: 0, error_len: Some(1) })\n",
            "wrapped: invalid utf-8 sequence of 1 bytes from index 0\n",
        ),
        "",
    );
}

/// The `Utf8Chunks` iterator's own `Debug`: core's lossy
/// debug rendering of the `source` field, with the escape
/// forms for invalid bytes, and the iterator's state after a
/// step. On the base commit this stopped inside that
/// rendering at a pointer displaced 2 bytes from a value
/// boundary; the default configuration keeps its structural
/// byte-list rendering and is not pinned here.
const CHUNKS_DEBUG_GUEST: &str = r#"
fn main() {
    let b: &[u8] = &[0x66, 0x80, 0x67];
    println!("{:?}", b.utf8_chunks());
    let b2: &[u8] = "héllo".as_bytes();
    println!("{:?}", b2.utf8_chunks());
    let b3: &[u8] = &[0xE2, 0x82, 0xAC, 0xFF, 0x41, 0xC3];
    println!("{:?}", b3.utf8_chunks());
    let mut it2 = b.utf8_chunks();
    let _ = it2.next();
    println!("{:?}", it2);
}
"#;

#[test]
fn utf8_chunks_debug_renders_lossy_source() {
    assert_mir_run(
        "utf8-chunks-debug",
        CHUNKS_DEBUG_GUEST,
        0,
        concat!(
            "Utf8Chunks { source: \"f\\x80g\" }\n",
            "Utf8Chunks { source: \"héllo\" }\n",
            "Utf8Chunks { source: \"€\\xFFA\\xC3\" }\n",
            "Utf8Chunks { source: \"g\" }\n",
        ),
        "",
    );
}

/// `Ipv4Addr`'s `Display` body walks the same template
/// machinery (its pieces are the `.` separators): on the
/// base commit the MIR configuration stopped at a pointer
/// displaced 2 bytes from a value boundary inside that
/// body, and the modelled claim was the only serving path.
/// The default configuration serves it through its model
/// and is pinned alongside. The impl's width branch (a
/// temporary buffer plus `Formatter::pad`) is not in the
/// battery: in the MIR configuration it stops at the
/// modelled `str::Chars` state judgement in the pad path
/// ("expected an element pointer into a value snapshot,
/// found reference"), a different mechanism from this
/// lane's, while the default configuration serves it.
const IPV4_GUEST: &str = r#"
use std::net::Ipv4Addr;

fn main() {
    let a = Ipv4Addr::new(192, 168, 0, 1);
    println!("{}", a);
    println!("{}", a.to_string());
    let b = Ipv4Addr::new(127, 0, 0, 1);
    println!("{}", b.to_string());
}
"#;

#[test]
fn ipv4_display_template_walk() {
    assert_both(
        "ipv4-display",
        IPV4_GUEST,
        concat!(
            "192.168.0.1\n",
            "192.168.0.1\n",
            "127.0.0.1\n",
        ),
    );
}

/// The neighbouring collected error `Display` bodies share
/// the template walk: `ParseIntError` (its message is chosen
/// by kind) and `CharTryFromError`.
const CORE_ERRORS_GUEST: &str = r#"
use std::convert::TryFrom;

fn main() {
    let p = "12x".parse::<i32>().unwrap_err();
    println!("{}", p);
    let p2 = "".parse::<u64>().unwrap_err();
    println!("{}", p2);
    let p3 = "99999999999999999999999999".parse::<u32>().unwrap_err();
    println!("{}", p3);
    let c = char::try_from(0xD800u32).unwrap_err();
    println!("{}", c);
    let c2 = char::try_from(0x110000u32).unwrap_err();
    println!("{}", c2);
}
"#;

#[test]
fn core_error_displays_share_the_template_walk() {
    assert_mir_run(
        "core-error-displays",
        CORE_ERRORS_GUEST,
        0,
        concat!(
            "invalid digit found in string\n",
            "cannot parse integer from empty string\n",
            "number too large to fit in target type\n",
            "converted integer out of range for `char`\n",
            "converted integer out of range for `char`\n",
        ),
        "",
    );
}
