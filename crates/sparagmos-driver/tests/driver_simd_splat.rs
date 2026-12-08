//! The `Simd` splat value form under the MIR sysroot
//! (phase 2, Issue #1163): `str::contains` with a
//! `&str` pattern, whose body -- core's
//! `Pattern::is_contained_in` -- takes the
//! `simd_contains` fast path for needles of 2..=32
//! bytes, retired now that the body's own execution
//! serves it exactly.
//!
//! The remaining-claims census kept `StrContains`
//! claimed in every configuration for a measured
//! reason: constructing the `Simd` probes stopped on
//! a value the splat left in integer form. That stop
//! no longer reproduces on current main. The fast
//! path loads its blocks with unaligned word loads
//! over the haystack's byte-denominated storage --
//! the loads the shared load judgements price by the
//! storage's own bytes (see the str-search battery,
//! `driver_str_search_retire`) -- and the probe
//! values `Block::splat` produces are consumed
//! exactly by the lane equality, the mask `bitand`
//! and the bitmask reduction over them. The converted
//! program for the guests below carries
//! `simd_contains`, `simd_splat`, `simd_eq` and
//! `simd_bitmask` from std's own MIR, and every shape
//! in the matrix is the native compiler's own output
//! in both configurations.
//!
//! Census effect: family (b)-4's remainder falls
//! from two kinds to one (`OsStringIntoBoxedOsStr`,
//! whose unsized `mem::transmute` the conversion
//! does not serve), and the retireable backlog from
//! 62 to 61.
//!
//! Every expectation below is the native compiler's
//! own output for the same guest (exit code, stdout,
//! stderr), required in the default configuration and
//! under the MIR sysroot alike. The MIR sysroot is a
//! host artifact, not a repo one: the tests locate it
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
        "sparagmos-driver-simd-{}-{tag}",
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


/// Needles of every length 2..=32 -- the whole
/// `simd_contains` range -- carved from the haystack's
/// own period (present) and from a foreign byte
/// (absent), over a body-built 300-byte haystack: the
/// splats, block loads, lane comparisons and bitmask
/// checks run exactly for every length, in the
/// unrolled main loop, the single-block loop and the
/// tail-aligned final block alike.
#[test]
fn needle_lengths_present_absent() {
    assert_both(
        "needle_lengths_present_absent",
        r#"fn main() {
    let mut h = String::new();
    for _ in 0..30 { h.push_str("0123456789"); }
    let pat = "0123456789";
    for n in 2..=32usize {
        let mut nd = String::new();
        while nd.len() < n { nd.push_str(pat); }
        nd.truncate(n);
        println!("len {} present = {}", n, h.contains(nd.as_str()));
        let mut ab = String::from("Q");
        while ab.len() < n { ab.push_str("Q"); }
        ab.truncate(n);
        println!("len {} absent = {}", n, h.contains(ab.as_str()));
    }
}
"#,
        0,
        "len 2 present = true\nlen 2 absent = false\nlen 3 present = true\nlen 3 absent = false\nlen 4 present = true\nlen 4 absent = false\nlen 5 present = true\nlen 5 absent = false\nlen 6 present = true\nlen 6 absent = false\nlen 7 present = true\nlen 7 absent = false\nlen 8 present = true\nlen 8 absent = false\nlen 9 present = true\nlen 9 absent = false\nlen 10 present = true\nlen 10 absent = false\nlen 11 present = true\nlen 11 absent = false\nlen 12 present = true\nlen 12 absent = false\nlen 13 present = true\nlen 13 absent = false\nlen 14 present = true\nlen 14 absent = false\nlen 15 present = true\nlen 15 absent = false\nlen 16 present = true\nlen 16 absent = false\nlen 17 present = true\nlen 17 absent = false\nlen 18 present = true\nlen 18 absent = false\nlen 19 present = true\nlen 19 absent = false\nlen 20 present = true\nlen 20 absent = false\nlen 21 present = true\nlen 21 absent = false\nlen 22 present = true\nlen 22 absent = false\nlen 23 present = true\nlen 23 absent = false\nlen 24 present = true\nlen 24 absent = false\nlen 25 present = true\nlen 25 absent = false\nlen 26 present = true\nlen 26 absent = false\nlen 27 present = true\nlen 27 absent = false\nlen 28 present = true\nlen 28 absent = false\nlen 29 present = true\nlen 29 absent = false\nlen 30 present = true\nlen 30 absent = false\nlen 31 present = true\nlen 31 absent = false\nlen 32 present = true\nlen 32 absent = false\n",
        "",
    );
}

/// The tail-aligned final block (a needle ending
/// flush with the haystack's end), the degenerate
/// probe shapes (an all-equal-byte haystack, a needle
/// whose second probe byte must be searched for),
/// multi-byte needles inside the SIMD byte-length
/// range, and haystacks / needles built by `String`
/// bodies, `format!`, sub-slicing and boxing.
#[test]
fn tail_degenerate_and_built() {
    assert_both(
        "tail_degenerate_and_built",
        r#"fn main() {
    let mut tail = String::new();
    for _ in 0..25 { tail.push_str("abcdefghij"); }
    tail.push_str("ZZZMARK");
    println!("tailmark = {}", tail.contains("ZZZMARK"));
    println!("tailmark2 = {}", tail.contains("ijZZZ"));
    println!("tailmark-miss = {}", tail.contains("ZZZMARS"));
    let rep = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    println!("rep aa = {}", rep.contains("aa"));
    println!("rep aab = {}", rep.contains("aab"));
    println!("rep ab = {}", rep.contains("ab"));
    let abca = "xxabcabcabca yy abcabcabca";
    println!("abca = {}", abca.contains("abcabca"));
    println!("abca-miss = {}", abca.contains("abcabcb"));
    let mut u = String::new();
    for _ in 0..20 { u.push_str("αβγδεζηθ"); }
    println!("utf8 contains bcd = {}", u.contains("βγδ"));
    println!("utf8 contains bb = {}", u.contains("ββ"));
    println!("utf8 contains th = {}", u.contains("θ"));
    let f = format!("{}-{}-{}", "aaaaaaaaaaaaaaaaaaaa", "bbbbbbbbbbbbbbbbbbbb", "cccccccccccccccccccc");
    println!("fmt contains bbb = {}", f.contains("bbb"));
    println!("fmt contains a-b = {}", f.contains("a-b"));
    let donor = String::from("xxNEEDLExx");
    println!("fmt subneedle = {}", f.contains(&donor[2..5]));
    let hay2 = String::from("0123456789abcdefghijklmnopqrstuvwxyz0123456789");
    println!("owned contains = {} {}", hay2.contains("xyz0"), hay2.contains("xyz1"));
    let boxed: Box<str> = String::from("0123456789abcdefghijklmnopqrstuvwxyz").into_boxed_str();
    println!("boxed contains = {}", boxed.contains("qrs"));
}
"#,
        0,
        "tailmark = true\ntailmark2 = true\ntailmark-miss = false\nrep aa = true\nrep aab = false\nrep ab = false\nabca = true\nabca-miss = false\nutf8 contains bcd = true\nutf8 contains bb = false\nutf8 contains th = true\nfmt contains bbb = true\nfmt contains a-b = true\nfmt subneedle = false\nowned contains = true false\nboxed contains = true\n",
        "",
    );
}

/// Haystacks too short to fill a vector block plus
/// the needle (`haystack.len() < Block::LEN +
/// needle.len() - 1`), where `simd_contains` answers
/// through its naive window scan, and the boundary
/// lengths around one block.
#[test]
fn short_haystacks_naive_path() {
    assert_both(
        "short_haystacks_naive_path",
        r#"fn main() {
    let h = "0123456789abcdefghij";
    println!("ab {}", h.contains("ab"));
    println!("abc {}", h.contains("abc"));
    println!("abcd {}", h.contains("abcd"));
    println!("abcdefghi {}", h.contains("abcdefghi"));
    println!("ij {}", h.contains("ij"));
    println!("jk {}", h.contains("jk"));
    println!("zz {}", h.contains("zz"));
    println!("01 {}", h.contains("01"));
    println!("89ab {}", h.contains("89ab"));
    let h16 = "0123456789abcdef";
    println!("h16 abc {}", h16.contains("abc"));
    println!("h16 def {}", h16.contains("def"));
    println!("h16 deg {}", h16.contains("deg"));
    let h17 = "0123456789abcdefg";
    println!("h17 fg {}", h17.contains("fg"));
    println!("h17 efg {}", h17.contains("efg"));
    println!("h17 abc {}", h17.contains("abc"));
    let h15 = "0123456789abcde";
    println!("h15 de {}", h15.contains("de"));
    println!("h15 abcde {}", h15.contains("abcde"));
    println!("h15 abcdef {}", h15.contains("abcdef"));
}
"#,
        0,
        "ab true\nabc true\nabcd true\nabcdefghi true\nij true\njk false\nzz false\n01 true\n89ab true\nh16 abc true\nh16 def true\nh16 deg false\nh17 fg true\nh17 efg true\nh17 abc true\nh15 de true\nh15 abcde true\nh15 abcdef false\n",
        "",
    );
}

/// The needle-length boundaries of the fast path:
/// 32 bytes (the widest needle `simd_contains`
/// serves), 33 bytes and beyond (the searcher takes
/// over), a needle equal to the whole haystack and
/// one longer than it.
#[test]
fn needle_length_boundaries() {
    assert_both(
        "needle_length_boundaries",
        r#"fn main() {
    let h = "0123456789abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJ";
    println!("n32a {}", h.contains("0123456789abcdefghijklmnopqrstuv"));
    println!("n32b {}", h.contains("abcdefghijklmnopqrstuvwxyz012345"));
    println!("n32c {}", h.contains("abcdefghijklmnopqrstuvwxyz01234X"));
    println!("n33 {}", h.contains("0123456789abcdefghijklmnopqrstuvw"));
    println!("n34 {}", h.contains("0123456789abcdefghijklmnopqrstuvwx"));
    println!("eq {}", h.contains("0123456789abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJ"));
    println!("longer {}", h.contains("0123456789abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJK"));
}
"#,
        0,
        "n32a true\nn32b true\nn32c false\nn33 true\nn34 true\neq true\nlonger false\n",
        "",
    );
}

/// The non-`&str` pattern shapes through the same
/// inherent method (`char`, closures, function items,
/// `&[char]`): their `Pattern` bodies are demanded
/// beside the retired `&str` one and stay exact.
#[test]
fn other_pattern_shapes() {
    assert_both(
        "other_pattern_shapes",
        r#"fn main() {
    let h = "the quick brown fox jumps over the lazy dog";
    println!("{}", h.contains(char::is_alphabetic));
    println!("{}", "abc123".contains(|c: char| c.is_ascii_digit()));
    println!("{}", "abc".contains(|c: char| c.is_ascii_digit()));
    println!("{}", h.contains(&['q', 'z'][..]));
    println!("{}", h.contains(&['z', 'w'][..]));
    println!("{}", h.contains('q'));
    println!("{}", h.contains('w'));
    println!("{}", "0123456789abcdefghijklmnopqrstuvwxyz".contains(char::is_alphabetic));
}
"#,
        0,
        "true\ntrue\nfalse\ntrue\ntrue\ntrue\ntrue\ntrue\n",
        "",
    );
}

/// The shapes `is_contained_in` answers before the
/// fast path: the empty needle and the one-byte
/// needle (the byte search), over short and long
/// haystacks.
#[test]
fn empty_and_single_byte() {
    assert_both(
        "empty_and_single_byte",
        r#"fn main() {
    let h = "0123456789abcdefghijklmnopqrstuvwxyz";
    println!("empty {}", h.contains(""));
    println!("empty-hay {}", "".contains(""));
    println!("one-a {}", h.contains("a"));
    println!("one-z {}", h.contains("z"));
    println!("one-Z {}", h.contains("Z"));
    println!("one-miss-hay {}", "".contains("a"));
    let big = "0123456789abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmnopqrstuvwxyz";
    println!("big one-0 {}", big.contains("0"));
    println!("big one-9 {}", big.contains("9"));
    println!("big one-Q {}", big.contains("Q"));
}
"#,
        0,
        "empty true\nempty-hay true\none-a true\none-z true\none-Z false\none-miss-hay false\nbig one-0 true\nbig one-9 true\nbig one-Q false\n",
        "",
    );
}
