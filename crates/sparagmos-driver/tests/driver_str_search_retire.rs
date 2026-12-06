//! The `str` pattern search machinery under the MIR
//! sysroot (phase 2, Issue #1163): the claims the
//! remaining-claims census counted as family (b)-10,
//! retired where std's own bodies serve them exactly.
//!
//! Retired by this family, pinned below in both
//! configurations:
//!
//! - `StrSearcherNew`: with the sysroot built by
//!   `-Zalways-encode-mir` the constructor's body (and
//!   the `TwoWaySearcher::new` it calls) is collected
//!   from core's own MIR, so the search state the
//!   collected `Searcher` step bodies -- and the
//!   modelled matches / split steps that read the same
//!   state -- run over is the state the body itself
//!   built: the `Empty` and `Byte` payloads and the
//!   `TwoWay` payload with its critical-factorization
//!   preprocessing. The stepping is byte-wise, so the
//!   battery below covers the empty needle, one-byte
//!   and multi-byte needles, periodic and long-period
//!   needles (including the 41-byte needle over a
//!   201-byte haystack that exercises the searcher's
//!   memory fields), and the split / matches /
//!   match-indices / trim compositions over them, in
//!   the default configuration (the modelled
//!   constructor, which fills the same field shape)
//!   and under the MIR sysroot (the real body) alike.
//!
//! One sibling kind stays claimed in every
//! configuration, for a measured reason, and the
//! battery pins the shapes the model serves exactly
//! as controls:
//!
//! - `Memchr` (both directions): core's scan is
//!   word-at-a-time for haystacks of 16 bytes or more
//!   -- it reads `usize` words through raw pointers
//!   and tests them with the SWAR zero-byte trick --
//!   and a word load over byte-denominated storage
//!   returns only the storage's first byte today, in
//!   every configuration: `(*(bytes.as_ptr() as
//!   *const u64)).read_unaligned()` over a `[u8; 8]`
//!   yields `0x0000000000000001` where the bytes
//!   assemble to `0x0807060504030201` (the
//!   `from_le_bytes` assembly of the same bytes is
//!   exact). Served by its body, the scan therefore
//!   registers a hit only at word-start offsets and
//!   in the scalar tail (measured over a position
//!   matrix for lengths 16..=100: hits exactly at
//!   offsets `== 0 (mod 8)` plus the tail, misses
//!   everywhere else), while the body's scalar path
//!   (haystacks under 16 bytes) is exact. The defect
//!   is the shared load judgement over
//!   byte-denominated storage, not the search, so
//!   the claim stays until that judgement is fixed;
//!   the model's linear scan computes the same
//!   result in the meantime, in both configurations.
//!   The same defect has a second measured instance
//!   outside this family's claims: the `char`
//!   searcher's backward step calls the unclaimed
//!   `memrchr_aligned` helper, whose collected body
//!   binds the collected `memrchr` body (not this
//!   claim), so under the MIR sysroot a backward
//!   `char` search over a haystack of 16 bytes or
//!   more can miss a last occurrence that sits
//!   mid-word (`rfind('b')` over a 32-byte haystack
//!   whose last byte is the needle answers `None`,
//!   identically on the base commit); the battery
//!   pins the backward-`char` shapes that are exact.
//!
//! Two shape groups are pinned under the MIR sysroot
//! only, because the default configuration stops on
//! them for reasons outside this family (both
//! verified identical on the base commit):
//!
//! - `rfind` with a one-byte `&str` needle: the
//!   `Byte` searcher payload's backward step reaches
//!   the same unconverted `memrchr_aligned` call the
//!   `char` searcher stops on in the default
//!   configuration; under the sysroot its body is
//!   collected and the one-byte needle's own stepping
//!   is byte-wise, so the shapes are exact there.
//! - The `&String` pattern spelling: the default
//!   conversion collects no body for
//!   `Pattern::into_searcher` on that spelling and
//!   stops; under the sysroot the body chain runs.
//!
//! A neighbouring limit rides on the modelled
//! iterator machinery, not on this family:
//! `RMatchIndices` iteration is not runtime-supported
//! in either configuration, so reverse match indices
//! are not pinned here.
//!
//! Every expectation below is the native compiler's
//! own output for the same guest (exit code, stdout,
//! stderr), required in the default configuration and
//! under the MIR sysroot alike, except where a limit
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
        "sparagmos-driver-strsearch-{}-{tag}",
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
fn find_rfind_str_pattern() {
    assert_both(
        "find-rfind",
        r#"fn main() {
    let h = "hello world, hello rust";
    println!("{:?}", h.find("world"));
    println!("{:?}", h.find("hello"));
    println!("{:?}", h.find("xyz"));
    println!("{:?}", h.rfind("hello"));
    println!("{:?}", "héllo wörld".find("wörld"));
    println!("{:?}", "héllo wörld".find("llo"));
    println!("{:?}", "abc".find("abcd"));
    println!("{:?}", "mississippi".find("issi"));
    println!("{:?}", "mississippi".rfind("issi"));
    println!("{:?}", "mississippi".find("ssippia"));
    println!("{:?}", "abcabcabc".find("cab"));
    println!("{:?}", "abcabcabc".rfind("cab"));
}
"#,
        0,
        "Some(6)\nSome(0)\nNone\nSome(13)\nSome(7)\nSome(3)\nNone\nSome(1)\nSome(4)\nNone\nSome(2)\nSome(5)\n",
        "",
    );
}

#[test]
fn split_matches_str_pattern() {
    assert_both(
        "split-matches",
        r#"fn main() {
    for m in "a::b::c".split("::") { println!("[{m}]"); }
    for m in "a::b::c".splitn(2, "::") { println!("n:[{m}]"); }
    for m in "a::b::c".rsplit("::") { println!("r:[{m}]"); }
    for m in "a::b::c".rsplitn(2, "::") { println!("rn:[{m}]"); }
    for m in "xhelloyhelloz".matches("hello") { println!("m:{m}"); }
    for (i, m) in "xhelloyhelloz".match_indices("hello") { println!("mi:{i}:{m}"); }
    for m in "hello".split("hello") { println!("s:[{m}]"); }
    for m in "aXXbXXc".rsplit("XX") { println!("rs:[{m}]"); }
    println!("{:?}", "one two one".split("one").count());
}
"#,
        0,
        "[a]\n[b]\n[c]\nn:[a]\nn:[b::c]\nr:[c]\nr:[b]\nr:[a]\nrn:[c]\nrn:[a::b]\nm:hello\nm:hello\nmi:1:hello\nmi:7:hello\ns:[]\ns:[]\nrs:[c]\nrs:[b]\nrs:[a]\n3\n",
        "",
    );
}

#[test]
fn two_way_periodic_and_long_needles() {
    assert_both(
        "two-way",
        r#"fn main() {
    println!("{:?}", "aaaa".find("aa"));
    println!("{:?}", "aaaa".rfind("aa"));
    println!("{:?}", "aaaaaa".matches("aaa").count());
    println!("{:?}", "abababab".find("abab"));
    println!("{:?}", "abababab".rfind("abab"));
    println!("{:?}", "abababab".matches("abab").count());
    println!("{:?}", "aaab".find("aab"));
    println!("{:?}", "aabaaabaaac".find("aaac"));
    println!("{:?}", "aabaaabaaac".rfind("aaba"));
    let needle = "a".repeat(40) + "b";
    let hay = "a".repeat(200) + "b";
    println!("{:?}", hay.find(needle.as_str()));
    println!("{:?}", hay.rfind(needle.as_str()));
    println!("{:?}", hay.matches(needle.as_str()).count());
    let n2 = "ab".repeat(25);
    let h2 = "ab".repeat(60);
    println!("{:?}", h2.find(n2.as_str()));
    println!("{:?}", h2.rfind(n2.as_str()));
    println!("{:?}", "xyz".find("xyz"));
    println!("{:?}", "xyz".rfind("xyz"));
}
"#,
        0,
        "Some(0)\nSome(2)\n2\nSome(0)\nSome(4)\n2\nSome(1)\nSome(7)\nSome(4)\nSome(160)\nSome(160)\n1\nSome(0)\nSome(70)\nSome(0)\nSome(0)\n",
        "",
    );
}

#[test]
fn empty_and_boundary_needles() {
    assert_both(
        "empty-boundary",
        r#"fn main() {
    println!("{:?}", "abc".find(""));
    println!("{:?}", "abc".rfind(""));
    println!("{:?}", "".find(""));
    println!("{:?}", "".find("a"));
    println!("{:?}", "".rfind(""));
    println!("{:?}", "abc".matches("").count());
    for m in "ab".split("") { println!("e:[{m}]"); }
    println!("{:?}", "abc".split("").count());
    println!("{:?}", "héllo".find(""));
    println!("{:?}", "héllo".rfind(""));
    for m in "héllo".split("l") { println!("u:[{m}]"); }
    println!("{:?}", "aaa".trim_matches('a'));
    println!("{:?}", "xyxhelloxyx".trim_start_matches("xy"));
    println!("{:?}", "xyxhelloxyx".trim_end_matches("xy"));
    println!("{:?}", "abcabc".trim_start_matches("abc"));
    println!("{:?}", "abcabc".trim_end_matches("abc"));
}
"#,
        0,
        "Some(0)\nSome(3)\nSome(0)\nNone\nSome(0)\n4\ne:[]\ne:[a]\ne:[b]\ne:[]\n5\nSome(0)\nSome(6)\nu:[hé]\nu:[]\nu:[o]\n\"\"\n\"xhelloxyx\"\n\"xyxhelloxyx\"\n\"\"\n\"\"\n",
        "",
    );
}

#[test]
fn memchr_model_controls() {
    assert_both(
        "memchr-controls",
        r#"fn main() {
    let b: &[u8] = b"the quick brown fox";
    println!("{:?}", b.contains(&b'q'));
    println!("{:?}", b.contains(&b'z'));
    println!("{:?}", b.contains(&b't'));
    println!("{:?}", b.contains(&b'x'));
    let hay: &[u8] = b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab";
    println!("{:?}", hay.contains(&b'b'));
    println!("{:?}", hay.contains(&b'c'));
    println!("{:?}", hay.contains(&b'a'));
    let big: Vec<u8> = (0..300u32).map(|i| (i % 251) as u8).collect();
    println!("{:?}", big.contains(&200u8));
    println!("{:?}", big.contains(&250u8));
    println!("{:?}", big.contains(&255u8));
    let small: &[u8] = b"abc";
    println!("{:?}", small.contains(&b'c'));
    println!("{:?}", small.contains(&b'd'));
    let empty: &[u8] = b"";
    println!("{:?}", empty.contains(&b'a'));
}
"#,
        0,
        "true\nfalse\ntrue\ntrue\ntrue\nfalse\ntrue\ntrue\ntrue\nfalse\ntrue\nfalse\nfalse\n",
        "",
    );
}

#[test]
fn char_find_controls() {
    assert_both(
        "char-find",
        r#"fn main() {
    let h = "héllo wörld";
    println!("{:?}", h.find('w'));
    println!("{:?}", h.find('é'));
    println!("{:?}", h.find('x'));
    println!("{:?}", h.find('l'));
    let s = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab";
    println!("{:?}", s.find('b'));
    println!("{:?}", s.find('c'));
    println!("{:?}", s.find('a'));
}
"#,
        0,
        "Some(7)\nSome(1)\nNone\nSome(3)\nSome(31)\nNone\nSome(0)\n",
        "",
    );
}

#[test]
fn mir_only_searcher_shapes() {
    assert_mir(
        "mir-only-shapes",
        r#"fn main() {
    let h = "hello world, hello rust";
    println!("{:?}", h.rfind("o"));
    println!("{:?}", "héllo wörld".rfind("l"));
    println!("{:?}", "héllo wörld".rfind("w"));
    let needle = String::from("hello");
    println!("{:?}", h.find(&needle));
    println!("{:?}", h.rfind(&needle));
    let h2 = "héllo wörld";
    println!("{:?}", h2.rfind('l'));
    println!("{:?}", h2.rfind('h'));
    println!("{:?}", h2.rfind('x'));
    println!("{:?}", h2.rfind('é'));
    println!("{:?}", "hello".rfind('l'));
    let s = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaab";
    println!("{:?}", s.rfind('a'));
    println!("{:?}", s.rfind('c'));
}
"#,
        0,
        "Some(17)\nSome(11)\nSome(7)\nSome(0)\nSome(13)\nSome(11)\nSome(0)\nNone\nSome(1)\nSome(3)\nSome(30)\nNone\n",
    );
}
