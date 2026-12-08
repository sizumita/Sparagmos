//! The `str` / `OsStr` residual surface under the MIR
//! sysroot (phase 2, Issue #1163): the inherent `str`
//! methods and `OsStr` leaves whose claims the remaining-
//! claims census counted as family (b)-4, retired where
//! std's own bodies serve them exactly.
//!
//! Retired by this family, each pinned below in both
//! configurations:
//!
//! - `StrLen` / `StrIsEmpty`: the fat pointer's length
//!   word, read by the real bodies.
//! - `StrAsBytes`: the byte view of the string's own
//!   storage (the body's transmute of the reference).
//! - `StrStartsWith` / `StrEndsWith`: the `Pattern`
//!   prefix / suffix predicates, byte comparisons over
//!   the two strings for every pattern shape (`&str`,
//!   `char`, `&[char]`, closures, function items).
//! - `StrTrim` (all three sides): the whitespace trim
//!   over the real `char::is_whitespace` tables,
//!   including the non-ASCII whitespace points.
//! - `StrTrimMatches` (all three sides): the pattern
//!   trim over the searcher's own stepping.
//! - `StrContains`: `Pattern::is_contained_in`,
//!   including core's `simd_contains` fast path for
//!   needles of 2..=32 bytes. The stop the census
//!   recorded for it (the `Simd` probes' splat leaving
//!   the value in integer form) no longer reproduces:
//!   the fast path's block loads are the unaligned
//!   loads over byte-denominated storage the shared
//!   load judgements price exactly, and the splat's
//!   probe values are consumed exactly by the lane
//!   comparisons. The full needle-length and haystack
//!   matrix is pinned in the SIMD battery
//!   (`driver_simd_splat`); the shapes below are exact
//!   through the model in the default configuration
//!   and through the body under the MIR sysroot.
//! - `FromUtf8`: the second claim on
//!   `std::str::from_utf8`. The registry chain resolves
//!   the name to the retired `StrFromUtf8`, so this kind
//!   is the shadowed registration; listing it in the
//!   retirement predicate is the lookup-path alignment
//!   that keeps the two registrations retired together.
//!   The battery pins the conversion's values in both
//!   configurations and the error's full `Debug` /
//!   `Display` reports under the MIR sysroot (in the
//!   default configuration the error's `Display` stops
//!   in the structural formatter -- an unconverted-code
//!   ADT limit of the panic-report family's remainder,
//!   not of this conversion).
//! - `OsStrToAsciiLowercase` / `OsStrMakeAsciiCase`:
//!   the ASCII leaves over the OS string's
//!   byte-denominated form.
//! - `StrAsBytesMut` / `StrMakeAsciiCase`: the
//!   mutable byte view and the in-place ASCII case
//!   pair over it. The bodies form the view through
//!   a `*mut str as *mut [u8]` pointer cast, whose
//!   conversion re-denominates the string's storage
//!   into the byte-element form the bodies' index
//!   writes land in (see the byte-view battery,
//!   `driver_str_cast`). The controls below are
//!   exact through the models in the default
//!   configuration and through the bodies under the
//!   MIR sysroot.
//! - `ToUppercase` / `ToLowercase`: the real
//!   conversion tables, including the packed
//!   multi-character branch (U+FB00, U+1FB3 and their
//!   kin) whose `[u16; 3]` mapping rides `array::map`
//!   (see the array-map battery for that machinery and
//!   for the packed shapes). The control below is the
//!   special-case battery outside the packed branch,
//!   exact through the models in the default
//!   configuration and through the bodies under the
//!   MIR sysroot.
//!
//! Both sibling kinds that stayed claimed when this
//! battery was written have since retired, and the
//! battery pins their shapes as exact through the
//! models in the default configuration and through
//! the bodies under the MIR sysroot:
//!
//! - `StrContains`: core's `is_contained_in` takes
//!   the `simd_contains` fast path for needles of
//!   2..=32 bytes against a haystack long enough to
//!   fill a vector block. The stop the census
//!   recorded for it -- constructing the `Simd`
//!   probes over a value the splat left in integer
//!   form -- no longer reproduces: the fast path's
//!   block loads are the shared unaligned word loads
//!   over byte-denominated storage, priced exactly
//!   (see the SIMD battery, `driver_simd_splat`).
//!   The controls below include the SIMD-triggering
//!   shape.
//!
//! - `OsStringIntoBoxedOsStr`: the conversion serves
//!   the body's `Box<[u8]>`-to-`Box<OsStr>` rebuild
//!   -- the fat-pointer identity through the
//!   pointer-wrapper chain, judged under the MIR
//!   sysroot configuration -- so the real body runs
//!   there, and the method is exact in both
//!   configurations (pinned below; the
//!   `driver_unsized_transmute` battery pins the
//!   guest-level cast's split).
//!
//! One neighbouring defect rides on other machinery,
//! not on this family: under the MIR sysroot (and
//! identically on the base commit), iterating a
//! `String`'s byte slice through `map` / `sum` leaves
//! the string's stored length at 1, so a later range
//! read of the string panics. The byte-view battery
//! below avoids that shape; the default configuration
//! is exact there.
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
        "sparagmos-driver-strresid-{}-{tag}",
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

/// Run `src` in the default configuration only and
/// require the exact exit code and stream contents.
fn assert_default(tag: &str, src: &str, code: i32, stdout: &str) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_run(&format!("{tag}/default"), &out, code, stdout, "");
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
fn len_and_is_empty() {
    assert_both(
        "len-empty",
        r#"fn main() {
    let a = "héllo";
    let b = "";
    let c = String::from("日本語テスト");
    let d = &c[3..];
    println!("{} {} {} {}", a.len(), a.is_empty(), b.is_empty(), c.len());
    println!("{} {}", d.len(), d.is_empty());
    let e: &str = &String::new();
    println!("{}", e.is_empty() as u8 + if e.len() == 0 { 10 } else { 0 });
}
"#,
        0,
        "6 false true 18\n15 false\n11\n",
        "",
    );
}

#[test]
fn as_bytes_views() {
    assert_both(
        "as-bytes",
        r#"fn main() {
    let s = "aé€z";
    let b = s.as_bytes();
    println!("{} {:?}", b.len(), b);
    let owned = String::from("Hello");
    let sub = &owned[1..4];
    println!("{}", sub);
    println!("{:?}", sub.as_bytes());
}
"#,
        0,
        "7 [97, 195, 169, 226, 130, 172, 122]\nell\n[101, 108, 108]\n",
        "",
    );
}

#[test]
fn starts_with_ends_with_patterns() {
    assert_both(
        "starts-ends",
        r#"fn main() {
    let h = "héllo world";
    println!("{}", h.starts_with("hé"));
    println!("{}", h.starts_with("hello"));
    println!("{}", h.ends_with("world"));
    println!("{}", h.ends_with("worle"));
    println!("{}", h.starts_with(""));
    println!("{}", h.ends_with(""));
    println!("{}", h.starts_with(char::is_alphabetic));
    println!("{}", "9abc".starts_with(char::is_alphabetic));
    println!("{}", h.ends_with(|c: char| c == 'd'));
    println!("{}", h.starts_with(&['h', 'x'][..]));
    println!("{}", h.ends_with(&['l', 'd'][..]));
    let n = "naïve";
    println!("{} {}", n.starts_with("na"), n.ends_with("ve"));
}
"#,
        0,
        "true\nfalse\ntrue\nfalse\ntrue\ntrue\ntrue\nfalse\ntrue\ntrue\ntrue\ntrue true\n",
        "",
    );
}

#[test]
fn trim_whitespace() {
    assert_both(
        "trim",
        r#"fn main() {
    let a = "  \t hello \n ";
    println!("[{}]", a.trim());
    println!("[{}]", a.trim_start());
    println!("[{}]", a.trim_end());
    let b = "\u{00A0}\u{2003}abc\u{2009}\u{3000}";
    println!("[{}]", b.trim());
    println!("[{}]", b.trim_start());
    println!("[{}]", b.trim_end());
    let c = "xyx";
    println!("[{}] [{}]", c.trim(), "".trim());
    let d = "\u{000B}\u{0085}mid\u{000C}";
    println!("[{}]", d.trim());
}
"#,
        0,
        "[hello]\n[hello \n ]\n[  \t hello]\n[abc]\n[abc\u{2009}\u{3000}]\n[\u{00A0}\u{2003}abc]\n[xyx] []\n[mid]\n",
        "",
    );
}

#[test]
fn trim_matches_patterns() {
    assert_both(
        "trim-matches",
        r#"fn main() {
    let a = "xxhello xx";
    println!("[{}]", a.trim_matches('x'));
    println!("[{}]", a.trim_start_matches('x'));
    println!("[{}]", a.trim_end_matches('x'));
    let b = "abcaefabc";
    println!("[{}]", b.trim_matches(&['a', 'b', 'c'][..]));
    println!("[{}]", b.trim_matches(|c: char| c == 'a' || c == 'b' || c == 'c'));
    let c = "abcabc hello abcabc";
    println!("[{}]", c.trim_start_matches("abc"));
    let d = "ααtextα";
    println!("[{}]", d.trim_matches('α'));
    println!("[{}]", "aaa".trim_matches('a'));
}
"#,
        0,
        "[hello ]\n[hello xx]\n[xxhello ]\n[ef]\n[ef]\n[ hello abcabc]\n[text]\n[]\n",
        "",
    );
}

#[test]
fn from_utf8_values() {
    assert_both(
        "utf8-values",
        r#"fn show(r: Result<&str, std::str::Utf8Error>, tag: &str) {
    match r {
        Ok(s) => println!("{}: Ok len={}", tag, s.len()),
        Err(e) => println!("{}: Err vu={} el={:?}", tag, e.valid_up_to(), e.error_len()),
    }
}
fn main() {
    show(std::str::from_utf8(&[0xFF]), "bad0");
    show(std::str::from_utf8(&[0x61, 0xC3, 0x28]), "badmid");
    show(std::str::from_utf8(&[0xE2, 0x82]), "trunc");
    show(std::str::from_utf8(&[0xED, 0xA0, 0x80]), "surrogate");
    show(std::str::from_utf8(b"ok"), "ok");
    show(str::from_utf8(&[0x80]), "method-bad");
}
"#,
        0,
        "bad0: Err vu=0 el=Some(1)\nbadmid: Err vu=1 el=Some(1)\ntrunc: Err vu=0 el=None\nsurrogate: Err vu=0 el=Some(1)\nok: Ok len=2\nmethod-bad: Err vu=0 el=Some(1)\n",
        "",
    );
}

/// The error's full reports: exact under the MIR
/// sysroot, where the real `Debug` / `Display` bodies
/// run. In the default configuration the `Display`
/// half stops in the structural formatter (see the
/// module docs), so only the MIR half is pinned.
#[test]
fn from_utf8_error_reports_mir() {
    assert_mir(
        "utf8-reports",
        r#"fn show(r: Result<&str, std::str::Utf8Error>, tag: &str) {
    match r {
        Ok(s) => println!("{}: Ok({:?})", tag, s),
        Err(e) => println!("{}: Err valid_up_to={} error_len={:?} debug={:?} display={}", tag, e.valid_up_to(), e.error_len(), e, e),
    }
}
fn main() {
    show(std::str::from_utf8(b"hello"), "plain");
    show(std::str::from_utf8(b""), "empty");
    show(std::str::from_utf8("héllo".as_bytes()), "utf8");
    show(std::str::from_utf8(&[0xFF]), "bad0");
    show(std::str::from_utf8(&[0x61, 0xC3, 0x28]), "badmid");
    show(std::str::from_utf8(&[0xE2, 0x82]), "trunc");
    show(std::str::from_utf8(&[0xF0, 0x9F, 0x92]), "trunc4");
    show(std::str::from_utf8(&[0xED, 0xA0, 0x80]), "surrogate");
    show(std::str::from_utf8(&[0xC0, 0x80]), "overlong");
    show(core::str::from_utf8(b"abc"), "core-spelling");
    show(core::str::from_utf8(&[0x80]), "core-bad");
}
"#,
        0,
        "plain: Ok(\"hello\")\nempty: Ok(\"\")\nutf8: Ok(\"héllo\")\nbad0: Err valid_up_to=0 error_len=Some(1) debug=Utf8Error { valid_up_to: 0, error_len: Some(1) } display=invalid utf-8 sequence of 1 bytes from index 0\nbadmid: Err valid_up_to=1 error_len=Some(1) debug=Utf8Error { valid_up_to: 1, error_len: Some(1) } display=invalid utf-8 sequence of 1 bytes from index 1\ntrunc: Err valid_up_to=0 error_len=None debug=Utf8Error { valid_up_to: 0, error_len: None } display=incomplete utf-8 byte sequence from index 0\ntrunc4: Err valid_up_to=0 error_len=None debug=Utf8Error { valid_up_to: 0, error_len: None } display=incomplete utf-8 byte sequence from index 0\nsurrogate: Err valid_up_to=0 error_len=Some(1) debug=Utf8Error { valid_up_to: 0, error_len: Some(1) } display=invalid utf-8 sequence of 1 bytes from index 0\noverlong: Err valid_up_to=0 error_len=Some(1) debug=Utf8Error { valid_up_to: 0, error_len: Some(1) } display=invalid utf-8 sequence of 1 bytes from index 0\ncore-spelling: Ok(\"abc\")\ncore-bad: Err valid_up_to=0 error_len=Some(1) debug=Utf8Error { valid_up_to: 0, error_len: Some(1) } display=invalid utf-8 sequence of 1 bytes from index 0\n",
    );
}

#[test]
fn from_utf8_method_spelling() {
    assert_both(
        "utf8-method",
        r#"fn main() {
    match str::from_utf8(b"abc") {
        Ok(s) => println!("method Ok {:?}", s),
        Err(e) => println!("method Err {:?}", e),
    }
    match str::from_utf8(&[0x80]) {
        Ok(s) => println!("method Ok {:?}", s),
        Err(e) => println!("method Err vu={} el={:?}", e.valid_up_to(), e.error_len()),
    }
}
"#,
        0,
        "method Ok \"abc\"\nmethod Err vu=0 el=Some(1)\n",
        "",
    );
}

#[test]
fn os_str_ascii_case() {
    assert_both(
        "os-str",
        r#"use std::ffi::{OsStr, OsString};
fn main() {
    let s = OsStr::new("HeLLo Wörld");
    let low = s.to_ascii_lowercase();
    println!("{:?}", low.as_os_str().as_encoded_bytes());
    println!("{:?}", s.as_encoded_bytes());
    let mut owned = OsString::from("AbC dEf");
    owned.make_ascii_lowercase();
    println!("{:?}", owned.as_encoded_bytes());
    owned.make_ascii_uppercase();
    println!("{:?}", owned.as_encoded_bytes());
    let plain = OsStr::new("already lower");
    let low2 = plain.to_ascii_lowercase();
    println!("{:?} {}", low2.as_os_str().as_encoded_bytes(), low2.as_os_str().len());
}
"#,
        0,
        "[104, 101, 108, 108, 111, 32, 119, 195, 182, 114, 108, 100]\n[72, 101, 76, 76, 111, 32, 87, 195, 182, 114, 108, 100]\n[97, 98, 99, 32, 100, 101, 102]\n[65, 66, 67, 32, 68, 69, 70]\n[97, 108, 114, 101, 97, 100, 121, 32, 108, 111, 119, 101, 114] 13\n",
        "",
    );
}

/// The retired `StrContains`: every pattern shape,
/// including the SIMD-triggering one, exact through
/// the model in the default configuration and through
/// the body under the MIR sysroot.
#[test]
fn contains_control() {
    assert_both(
        "contains",
        r#"fn main() {
    let h = "the quick brown fox jumps";
    println!("{}", h.contains("quick"));
    println!("{}", h.contains("zebra"));
    println!("{}", h.contains(""));
    println!("{}", "".contains(""));
    println!("{}", "".contains("a"));
    println!("{}", h.contains(char::is_alphabetic));
    println!("{}", "abc123".contains(|c: char| c.is_ascii_digit()));
    println!("{}", "abc".contains(|c: char| c.is_ascii_digit()));
    println!("{}", h.contains(&['q', 'z'][..]));
    println!("{}", h.contains(&['z', 'w'][..]));
}
"#,
        0,
        "true\nfalse\ntrue\ntrue\nfalse\ntrue\ntrue\nfalse\ntrue\ntrue\n",
        "",
    );
}

/// The retired `StrContains`: the multi-byte needles
/// the searcher machinery steps over (and the `find`
/// positions beside them), exact through the model in
/// the default configuration and through the body
/// under the MIR sysroot.
#[test]
fn contains_multi_byte_control() {
    assert_both(
        "contains-multi",
        r#"fn main() {
    let h = "ααβ αβγ ααβγ";
    println!("{}", h.contains("αβ"));
    println!("{}", h.contains("ααβγ"));
    println!("{}", h.contains("βγ α"));
    println!("{}", h.contains("ααα"));
    println!("{:?}", h.find("αβγ"));
    println!("{:?}", h.find("γ"));
    let h2 = "aaaaab";
    println!("{} {:?}", h2.contains("aab"), h2.find("aab"));
    let h3 = "abcabcabd";
    println!("{:?} {:?}", h3.find("abcabd"), h3.contains("abcabd"));
    let h4 = "日本語のテキストです";
    println!("{} {:?}", h4.contains("テキスト"), h4.find("キスト"));
}
"#,
        0,
        "true\ntrue\ntrue\nfalse\nSome(7)\nSome(11)\ntrue Some(3)\nSome(3) true\ntrue Some(15)\n",
        "",
    );
}

/// The retired `StrContains`: needles of every
/// length 1..=8 against a haystack long enough to
/// fill a vector block -- the shape core's
/// `simd_contains` fast path owns -- exact through
/// the model in the default configuration and through
/// the body under the MIR sysroot. The exhaustive
/// needle-length matrix is in the SIMD battery.
#[test]
fn contains_simd_shape_control() {
    assert_both(
        "contains-simd",
        r#"fn main() {
    let h = "0123456789abcdefghijklmnopqrstuvwxyz";
    println!("1:{}", h.contains("a"));
    println!("2:{}", h.contains("ab"));
    println!("3:{}", h.contains("abc"));
    println!("4:{}", h.contains("abcd"));
    println!("5:{}", h.contains("abcde"));
    println!("6:{}", h.contains("abcdef"));
    println!("7:{}", h.contains("abcdefg"));
    println!("8:{}", h.contains("abcdefgh"));
}
"#,
        0,
        "1:true\n2:true\n3:true\n4:true\n5:true\n6:true\n7:true\n8:true\n",
        "",
    );
}

/// Control for the retired `ToUppercase` /
/// `ToLowercase` claims: the special-case battery
/// (final sigma, ligatures that stay in the fast
/// tables, the dotted I, the ǆ/Ǆ pair), exact through
/// the models in the default configuration and
/// through the bodies under the MIR sysroot. The
/// packed-table multi-character mappings (U+FB00,
/// U+1FB3) are pinned in the array-map battery.
#[test]
fn case_mapping_control() {
    assert_both(
        "case-map",
        r#"fn main() {
    println!("{}", "Hello World".to_uppercase());
    println!("{}", "Hello World".to_lowercase());
    println!("{}", "ß".to_uppercase());
    println!("{}", "ΣΊΣΥΦΟΣ".to_lowercase());
    println!("{}", "Σ".to_lowercase());
    println!("{}", "ΟΣ".to_lowercase());
    println!("{}", "I".to_lowercase());
    println!("{}", "\u{130}".to_lowercase());
    println!("{}", "\u{69}\u{307}".to_uppercase());
    println!("{}", "ǆeněk".to_uppercase());
    println!("{}", "ǄENĚK".to_lowercase());
    println!("{}", "aBc123XyZ".to_uppercase());
    println!("{}", "ΣΑΣ".to_lowercase());
}
"#,
        0,
        "HELLO WORLD\nhello world\nSS\nσίσυφος\nσ\nος\ni\ni\u{307}\nI\u{307}\nǄENĚK\nǆeněk\nABC123XYZ\nσας\n",
        "",
    );
}

/// The retired `StrMakeAsciiCase`: the in-place
/// ASCII conversions, exact through the model in
/// the default configuration and through the bodies
/// under the MIR sysroot.
#[test]
fn make_ascii_case_control() {
    assert_both(
        "make-ascii",
        r#"fn main() {
    let mut s = String::from("HeLLo, Wörld! 123");
    s.make_ascii_uppercase();
    println!("{}", s);
    s.make_ascii_lowercase();
    println!("{}", s);
    let mut t = String::from("aBcÉe");
    let m: &mut str = &mut t;
    m.make_ascii_lowercase();
    println!("{}", t);
    let mut u = String::from("XyZ");
    let m2: &mut str = &mut u;
    m2.make_ascii_uppercase();
    println!("{}", u);
}
"#,
        0,
        "HELLO, WöRLD! 123\nhello, wörld! 123\nabcÉe\nXYZ\n",
        "",
    );
}

/// The retired `StrAsBytesMut`: the mutable byte
/// view's writes, exact through the model in the
/// default configuration and through the body under
/// the MIR sysroot.
#[test]
fn as_bytes_mut_control() {
    assert_both(
        "as-bytes-mut",
        r#"fn main() {
    let mut s = String::from("abc xyz");
    unsafe {
        let b = s.as_bytes_mut();
        b[0] = b'A';
        b[4] = b'X';
    }
    println!("{}", s);
    let mut boxed: Box<str> = "hello".into();
    unsafe {
        let b = boxed.as_bytes_mut();
        for c in b.iter_mut() { *c = c.to_ascii_uppercase(); }
    }
    println!("{}", boxed);
}
"#,
        0,
        "Abc Xyz\nHELLO\n",
        "",
    );
}

/// `OsStringIntoBoxedOsStr`, retired: exact through
/// the model in the default configuration and through
/// the real body under the MIR sysroot (the displaced
/// read the base commit stopped on was cured by the
/// byteview denomination work since; the body's own
/// transmute is served by the wrapper-chain identity).
#[test]
fn os_string_into_boxed_os_str() {
    assert_both(
        "os-boxed",
        r#"use std::ffi::OsString;
fn main() {
    let s = OsString::from("boxed os string");
    let b = s.into_boxed_os_str();
    println!("{} {:?}", b.len(), b.as_encoded_bytes());
    println!("{}", b.to_str().unwrap());
    let empty = OsString::new().into_boxed_os_str();
    println!("{} {}", empty.len(), empty.is_empty());
    let uni = OsString::from("日本").into_boxed_os_str();
    println!("{} {:?}", uni.len(), uni.as_encoded_bytes());
    drop(b);
    println!("done");
}
"#,
        0,
        "15 [98, 111, 120, 101, 100, 32, 111, 115, 32, 115, 116, 114, 105, 110, 103]\nboxed os string\n0 true\n6 [230, 151, 165, 230, 156, 172]\ndone\n",
        "",
    );
}
