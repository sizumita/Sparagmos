//! `String::from_utf8_lossy` and the `core::str::Utf8Chunks`
//! iteration mechanism under the MIR sysroot.
//!
//! The census for this family: one `Builtin` kind
//! (`StringFromUtf8Lossy`, registered for
//! `alloc::string::String::from_utf8_lossy`) and one shared
//! stepping mechanism. The lossy body walks the input with
//! `core::str::lossy::Utf8Chunks`, whose `Iterator::next` the
//! generic iterator model claimed and rejected at runtime
//! ("Iterator::next for std::str::Utf8Chunks is not
//! runtime-supported"). Under a MIR sysroot the kind retires
//! with the str family (`mir_std_str_kind`) and the chunk
//! iterator's construction and stepping run their real bodies
//! through the body-served iterator arrangement the str
//! conversion path shares with the BTree bodies
//! (`str_lossy_iterator_tag` / `str_lossy_body_served_iterator_tag`
//! on the interpreter side, `str_lossy_iter_ty` /
//! `str_lossy_body_served_iter_ty` on the reach side): a body
//! whose iterator arguments include a `Utf8Chunks`, or an
//! iterator chain that wraps one, is body-served, so the
//! adapters the lossy body and guest code compose over the
//! chunks (the internal `Map` in `from_utf8_lossy`'s owned
//! path, guest `map` / `enumerate` / `collect` chains) execute
//! as real bodies end to end.
//!
//! The both-config guests pin the lossy surface that already
//! worked through the modelled claim (the claim produced the
//! same `Cow` values), so the retirement is behaviour-neutral
//! there; the MIR-only guests pin what the retirement unlocks:
//! direct `utf8_chunks` iteration and the `String::from_utf8`
//! error surface. Two neighbouring surfaces stay as they are
//! and are deliberately not in this battery: `Utf8Error`'s
//! `Display` (the default configuration's structural formatter
//! refuses ADT values and the MIR configuration stops inside
//! the collected `Display` body's `write!`; both reproduce on
//! the base commit) and the `Utf8Chunks` iterator's own
//! `Debug` (the default configuration renders its `source`
//! field as a byte list instead of the lossy string form, and
//! the MIR configuration stops inside the lossy `Debug`
//! string rendering). `Utf8Error`'s `Debug` and its accessors
//! are pinned here in both configurations.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-str-lossy-{tag}-{}",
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

/// Valid input borrows and invalid input owns, by variant
/// and by contents. (Pointer identity of the borrowed slice
/// is not part of the battery: the runtime's materialisation
/// of a std conversion's result does not preserve it in
/// either configuration -- `str::from_utf8`'s `Ok` slice
/// shows the same -- while a guest-local function's does.)
const BORROW_GUEST: &str = r#"
fn main() {
    let src: &[u8] = b"plain";
    let cow = String::from_utf8_lossy(src);
    println!("valid_is_borrowed={}", matches!(cow, std::borrow::Cow::Borrowed(_)));
    println!("valid_text=[{}] len={}", cow, cow.len());
    let src2: &[u8] = b"bad\xFF";
    let cow2 = String::from_utf8_lossy(src2);
    println!("invalid_is_borrowed={}", matches!(cow2, std::borrow::Cow::Borrowed(_)));
    println!("invalid_text=[{}] len={}", cow2, cow2.len());
}
"#;

#[test]
fn lossy_valid_input_borrows_and_invalid_input_owns() {
    assert_both(
        "lossy-borrow",
        BORROW_GUEST,
        concat!(
            "valid_is_borrowed=true\n",
            "valid_text=[plain] len=5\n",
            "invalid_is_borrowed=false\n",
            "invalid_text=[bad�] len=6\n",
        ),
    );
}

/// The invalid-shape battery: replacement placement follows
/// the chunk walker's `valid_up_to` / `error_len` accounting
/// exactly, including overlong forms, surrogate-range leads
/// and out-of-range four-byte sequences (each rejected byte
/// run collapses per the walker's own segmentation).
const SHAPES_GUEST: &str = r#"
fn show(tag: &str, bytes: &[u8]) {
    let s = String::from_utf8_lossy(bytes);
    println!("{}: [{}] len={} borrowed={}", tag, s, s.len(), matches!(s, std::borrow::Cow::Borrowed(_)));
}
fn main() {
    show("valid", b"hello world");
    show("valid-utf8", "héllo wörld 💖".as_bytes());
    show("empty", b"");
    show("inv-start", b"\xFFabc");
    show("inv-mid", b"abc\x80def");
    show("inv-end", b"abc\xFF");
    show("trunc-2", b"ab\xC3");
    show("trunc-3", b"ab\xE2\x82");
    show("trunc-4", b"ab\xF0\x9F\x92");
    show("bad-cont", b"a\xC3\x28b");
    show("overlong", b"a\xC0\xAFb");
    show("surrogate", b"a\xED\xA0\x80b");
    show("too-big", b"a\xF4\x90\x80\x80b");
    show("lone-conts", b"\x80\x80\x80");
    show("mixed", b"\xF0\x9F\x92\x96ok\xE2\x82\xAC\xFF\xC3\xA9");
    show("inv-then-trunc", b"x\xFF\xE2\x82");
}
"#;

#[test]
fn lossy_invalid_shapes_match_the_chunk_walker() {
    assert_both(
        "lossy-shapes",
        SHAPES_GUEST,
        concat!(
            "valid: [hello world] len=11 borrowed=true\n",
            "valid-utf8: [héllo wörld 💖] len=18 borrowed=true\n",
            "empty: [] len=0 borrowed=true\n",
            "inv-start: [�abc] len=6 borrowed=false\n",
            "inv-mid: [abc�def] len=9 borrowed=false\n",
            "inv-end: [abc�] len=6 borrowed=false\n",
            "trunc-2: [ab�] len=5 borrowed=false\n",
            "trunc-3: [ab�] len=5 borrowed=false\n",
            "trunc-4: [ab�] len=5 borrowed=false\n",
            "bad-cont: [a�(b] len=6 borrowed=false\n",
            "overlong: [a��b] len=8 borrowed=false\n",
            "surrogate: [a���b] len=11 borrowed=false\n",
            "too-big: [a����b] len=14 borrowed=false\n",
            "lone-conts: [���] len=9 borrowed=false\n",
            "mixed: [💖ok€�é] len=14 borrowed=false\n",
            "inv-then-trunc: [x��] len=7 borrowed=false\n",
        ),
    );
}

/// The `Cow` outcomes downstream: `into_owned`, `to_string`,
/// deref to the `str` methods, `clone` (an owned `Cow` stays
/// owned), equality against the replaced text and the `Cow`'s
/// own `Debug`.
const COW_GUEST: &str = r#"
fn main() {
    let owned_src: &[u8] = b"bad\xFFbytes";
    let cow = String::from_utf8_lossy(owned_src);
    println!("is_borrowed={}", matches!(cow, std::borrow::Cow::Borrowed(_)));
    let s: String = cow.clone().into_owned();
    println!("into_owned=[{}]", s);
    let cow2 = String::from_utf8_lossy(owned_src);
    println!("to_string=[{}]", cow2.to_string());
    let cow3 = String::from_utf8_lossy(b"valid");
    println!("deref len={} upper=[{}] contains={}", cow3.len(), cow3.to_uppercase(), cow3.contains("lid"));
    let parts: Vec<&str> = cow3.split('l').collect();
    println!("split={:?}", parts);
    let cow4 = String::from_utf8_lossy(b"a\xFFb");
    let cloned = cow4.clone();
    println!("clone=[{}] borrowed={}", cloned, matches!(cloned, std::borrow::Cow::Borrowed(_)));
    println!("eq={}", cow4 == "a\u{FFFD}b");
    let dbg = format!("{:?}", cow4);
    println!("cow debug={}", dbg);
}
"#;

#[test]
fn lossy_cow_outcomes_and_consumers() {
    assert_both(
        "lossy-cow",
        COW_GUEST,
        concat!(
            "is_borrowed=false\n",
            "into_owned=[bad�bytes]\n",
            "to_string=[bad�bytes]\n",
            "deref len=5 upper=[VALID] contains=true\n",
            "split=[\"va\", \"id\"]\n",
            "clone=[a�b] borrowed=false\n",
            "eq=true\n",
            "cow debug=\"a�b\"\n",
        ),
    );
}

/// The lossy conversion composed inside the formatting
/// machinery: as a `Display` argument of `format!` /
/// `println!`, with width padding, beside a byte-slice
/// `Debug`, and through an explicit `write!` into a `String`.
const FORMAT_GUEST: &str = r#"
fn main() {
    let bytes: &[u8] = b"temp \xFF 42";
    let msg = format!("reading: {} (raw {:?})", String::from_utf8_lossy(bytes), bytes);
    println!("{}", msg);
    let padded = format!("[{:>12}]", String::from_utf8_lossy(b"a\xFFb"));
    println!("{}", padded);
    let via_write = {
        use std::fmt::Write as _;
        let mut s = String::new();
        write!(s, "v={}", String::from_utf8_lossy(b"\xE2\x82\xACok")).unwrap();
        s
    };
    println!("{}", via_write);
}
"#;

#[test]
fn lossy_inside_format_machinery() {
    assert_both(
        "lossy-format",
        FORMAT_GUEST,
        concat!(
            "reading: temp � 42 (raw [116, 101, 109, 112, 32, 255, 32, 52, 50])\n",
            "[         a�b]\n",
            "v=€ok\n",
        ),
    );
}

/// Downstream consumers of the owned path: building a
/// `String` by `push_str` of two lossy results, `replace` of
/// the replacement character, `chars` counting over the
/// replaced text, `as_bytes` of the `Cow` and `trim` through
/// the deref.
const CONSUMERS_GUEST: &str = r#"
fn main() {
    let v: Vec<u8> = vec![b'x', 0xFE, b'y'];
    let cow = String::from_utf8_lossy(&v);
    println!("from vec slice=[{}]", cow);
    let owned = String::from_utf8_lossy(b"a\x80b\x80c").into_owned();
    println!("owned=[{}] chars={}", owned, owned.chars().count());
    let replaced = owned.replace('\u{FFFD}', "_");
    println!("replaced=[{}]", replaced);
    let mut built = String::new();
    built.push_str(&String::from_utf8_lossy(b"pre\xFF"));
    built.push_str(&String::from_utf8_lossy(b"post"));
    println!("built=[{}]", built);
    let cow2 = String::from_utf8_lossy(b"q\xFFr");
    let bytes_back: &[u8] = cow2.as_bytes();
    println!("bytes_back={:?}", bytes_back);
    let trimmed = String::from_utf8_lossy(b"  pad\xFF  ");
    println!("trim=[{}]", trimmed.trim());
}
"#;

#[test]
fn lossy_downstream_consumers() {
    assert_both(
        "lossy-consumers",
        CONSUMERS_GUEST,
        concat!(
            "from vec slice=[x�y]\n",
            "owned=[a�b�c] chars=5\n",
            "replaced=[a_b_c]\n",
            "built=[pre�post]\n",
            "bytes_back=[113, 239, 191, 189, 114]\n",
            "trim=[pad�]\n",
        ),
    );
}

/// The checked conversion beside the lossy one:
/// `str::from_utf8`'s `Ok` path, the `Utf8Error` accessors
/// and its `Debug`, and `String::from_utf8`'s `Ok` path.
const CHECKED_GUEST: &str = r#"
fn main() {
    match std::str::from_utf8(b"good") {
        Ok(s) => println!("ok=[{}]", s),
        Err(_) => println!("unexpected err"),
    }
    let e = std::str::from_utf8(b"ab\xFFcd\xE2\x82").unwrap_err();
    println!("err up_to={} len={:?}", e.valid_up_to(), e.error_len());
    println!("err debug={:?}", e);
    let e2 = std::str::from_utf8(b"\xC3").unwrap_err();
    println!("err2 up_to={} len={:?} debug={:?}", e2.valid_up_to(), e2.error_len(), e2);
    let ok = String::from_utf8(vec![b'h', b'i']).unwrap();
    println!("vec ok=[{}]", ok);
}
"#;

#[test]
fn checked_from_utf8_and_error_accessors() {
    assert_both(
        "checked-from-utf8",
        CHECKED_GUEST,
        concat!(
            "ok=[good]\n",
            "err up_to=2 len=Some(1)\n",
            "err debug=Utf8Error { valid_up_to: 2, error_len: Some(1) }\n",
            "err2 up_to=0 len=None debug=Utf8Error { valid_up_to: 0, error_len: None }\n",
            "vec ok=[hi]\n",
        ),
    );
}

/// `Utf8Error`'s `Debug` through an explicit `format!`.
const ERROR_DEBUG_GUEST: &str = r#"
fn main() {
    let e = std::str::from_utf8(b"ab\xFFc").unwrap_err();
    let s = format!("{:?}", e);
    println!("debug=[{}]", s);
}
"#;

#[test]
fn utf8_error_debug_output() {
    assert_both(
        "utf8-error-debug",
        ERROR_DEBUG_GUEST,
        "debug=[Utf8Error { valid_up_to: 2, error_len: Some(1) }]\n",
    );
}

/// Direct `utf8_chunks` iteration, stepped by hand. In the
/// default configuration the modelled `Iterator::next` for
/// `Utf8Chunks` is not runtime-supported, so this guest is
/// MIR-only; under the sysroot the real `next` body walks the
/// source with the char-width table.
const CHUNKS_GUEST: &str = r#"
fn main() {
    let bytes: &[u8] = b"foo\xF1\x80bar\xE2\x82baz";
    let mut n = 0;
    for chunk in bytes.utf8_chunks() {
        println!("chunk{}: valid=[{}] invalid={:?}", n, chunk.valid(), chunk.invalid());
        n += 1;
    }
    println!("chunks={}", n);
}
"#;

#[test]
fn utf8_chunks_direct_iteration() {
    assert_mir_run(
        "chunks-direct",
        CHUNKS_GUEST,
        0,
        concat!(
            "chunk0: valid=[foo] invalid=[241, 128]\n",
            "chunk1: valid=[bar] invalid=[226, 130]\n",
            "chunk2: valid=[baz] invalid=[]\n",
            "chunks=3\n",
        ),
        "",
    );
}

/// The adapter family over the chunks: a manual `next` loop,
/// `map` + `sum`, `count`, `enumerate` (with the chunk
/// `Debug`), `collect`, `for_each`, `nth` and `last`, plus
/// the empty and all-valid edges. Every adapter is a body
/// whose iterator argument wraps a `Utf8Chunks`, served by
/// the recursive body-served arrangement.
const CHUNK_ADAPTERS_GUEST: &str = r#"
fn main() {
    let bytes: &[u8] = b"foo\xF1\x80bar\xE2\x82baz\xFF";
    let mut it = bytes.utf8_chunks();
    let mut n = 0;
    while let Some(chunk) = it.next() {
        println!("chunk{}: valid=[{}] invalid={:?}", n, chunk.valid(), chunk.invalid());
        n += 1;
    }
    println!("manual={}", n);
    let total_valid: usize = bytes.utf8_chunks().map(|c| c.valid().len()).sum();
    let total_invalid: usize = bytes.utf8_chunks().map(|c| c.invalid().len()).sum();
    println!("sums={}/{}", total_valid, total_invalid);
    println!("count={}", bytes.utf8_chunks().count());
    for (i, chunk) in bytes.utf8_chunks().enumerate() {
        println!("enum{}: {:?}", i, chunk);
    }
    let collected: Vec<_> = bytes.utf8_chunks().collect();
    println!("collected={}", collected.len());
    let mut acc = String::new();
    bytes.utf8_chunks().for_each(|c| { acc.push_str(c.valid()); if !c.invalid().is_empty() { acc.push_str("�"); } });
    println!("foreach=[{}]", acc);
    let empty: &[u8] = b"";
    println!("empty count={}", empty.utf8_chunks().count());
    let allvalid: &[u8] = b"abc";
    let c0 = allvalid.utf8_chunks().next().unwrap();
    println!("allvalid: valid=[{}] invalid_empty={}", c0.valid(), c0.invalid().is_empty());
    println!("nth1={:?}", bytes.utf8_chunks().nth(1).map(|c| c.valid().to_string()));
    println!("last={:?}", bytes.utf8_chunks().last().map(|c| c.valid().to_string()));
}
"#;

#[test]
fn utf8_chunks_adapter_family() {
    assert_mir_run(
        "chunks-adapters",
        CHUNK_ADAPTERS_GUEST,
        0,
        concat!(
            "chunk0: valid=[foo] invalid=[241, 128]\n",
            "chunk1: valid=[bar] invalid=[226, 130]\n",
            "chunk2: valid=[baz] invalid=[255]\n",
            "manual=3\n",
            "sums=9/5\n",
            "count=3\n",
            "enum0: Utf8Chunk { valid: \"foo\", invalid: [241, 128] }\n",
            "enum1: Utf8Chunk { valid: \"bar\", invalid: [226, 130] }\n",
            "enum2: Utf8Chunk { valid: \"baz\", invalid: [255] }\n",
            "collected=3\n",
            "foreach=[foo�bar�baz�]\n",
            "empty count=0\n",
            "allvalid: valid=[abc] invalid_empty=true\n",
            "nth1=Some(\"bar\")\n",
            "last=Some(\"baz\")\n",
        ),
        "",
    );
}

/// The chunk value itself: its derived `Debug` and derived
/// equality over independently constructed iterators.
const CHUNK_VALUE_GUEST: &str = r#"
fn main() {
    let bytes: &[u8] = b"a\xFFb";
    let c = bytes.utf8_chunks().next().unwrap();
    println!("chunk debug={:?}", c);
    let c2 = bytes.utf8_chunks().next().unwrap();
    println!("chunk eq={}", c == c2);
    let other = b"zz".utf8_chunks().next().unwrap();
    println!("chunk ne={}", c != other);
}
"#;

#[test]
fn utf8_chunk_debug_and_equality() {
    assert_mir_run(
        "chunk-value",
        CHUNK_VALUE_GUEST,
        0,
        concat!(
            "chunk debug=Utf8Chunk { valid: \"a\", invalid: [255] }\n",
            "chunk eq=true\n",
            "chunk ne=true\n",
        ),
        "",
    );
}

/// `String::from_utf8`'s error: its `Debug` (which renders
/// the byte vector and the inner `Utf8Error`), the inner
/// error's accessors through `utf8_error()`, and the
/// `into_bytes` round trip. MIR-only: in the default
/// configuration no derived-`Debug` shape is recorded for
/// `FromUtf8Error`, so its `Debug` stops there (unchanged by
/// this retirement).
const FROM_UTF8_ERROR_GUEST: &str = r#"
fn main() {
    let ve = String::from_utf8(vec![b'a', 0xFF, b'b']).unwrap_err();
    println!("vec err debug={:?}", ve);
    println!("vec err up_to={} len={:?}", ve.utf8_error().valid_up_to(), ve.utf8_error().error_len());
    let back = ve.into_bytes();
    println!("back={:?}", back);
}
"#;

#[test]
fn from_utf8_error_debug_and_roundtrip() {
    assert_mir_run(
        "from-utf8-error",
        FROM_UTF8_ERROR_GUEST,
        0,
        concat!(
            "vec err debug=FromUtf8Error { bytes: [97, 255, 98], error: Utf8Error { valid_up_to: 1, error_len: Some(1) } }\n",
            "vec err up_to=1 len=Some(1)\n",
            "back=[97, 255, 98]\n",
        ),
        "",
    );
}
