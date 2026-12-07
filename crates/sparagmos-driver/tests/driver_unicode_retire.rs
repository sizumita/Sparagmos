//! The unicode property tables under the MIR sysroot
//! (phase 2, Issue #1163): the claim the
//! remaining-claims census counted as family (b)-13,
//! retired where std's own bodies serve it exactly.
//!
//! Retired by this family, pinned below in both
//! configurations:
//!
//! - `UnicodeLookupSlow`: the skiplist lookups of
//!   core's eight generated `unicode_data` property
//!   modules (`alphabetic`, `case_ignorable`, `cf`,
//!   `cn_planes_0_3`,
//!   `default_ignorable_code_point`, `grapheme_extend`,
//!   `lt`, `n`). In the shipped core each module's
//!   `lookup_slow` is `#[inline(never)]` and
//!   non-generic, so the rmeta carries no body for it
//!   and the runtime model replays core's
//!   `skip_search` over the module's seeded table
//!   statics. The sysroot built by
//!   `-Zalways-encode-mir` carries the bodies: the
//!   collected `lookup_slow` runs its const-assert
//!   block and calls the shared const-generic
//!   `skip_search` over the same statics, which the
//!   program seeds at real addresses, so the body
//!   walks the very tables the model replays. The
//!   battery below pins the surfaces a stable guest
//!   reaches the lookups through: the `char` property
//!   predicates (`is_alphabetic`, `is_numeric`,
//!   `is_alphanumeric` -- the `alphabetic` and `n`
//!   modules) and the `escape_debug` printable
//!   judgement (which consults the `cf`,
//!   `grapheme_extend`,
//!   `default_ignorable_code_point` and
//!   `cn_planes_0_3` modules), over spot characters
//!   across the scripts and planes and over a digest
//!   of the range below U+1000, in the default
//!   configuration (the model) and under the MIR
//!   sysroot (the real bodies) alike. Two modules'
//!   only guest-visible consumers are unstable
//!   methods (`lt` through `is_titlecase` /
//!   `is_cased`, `case_ignorable` through
//!   `is_case_ignorable`), which a stable guest
//!   cannot name; their bodies are the same generated
//!   shape over the same arrangement, and the
//!   retirement is judged by the claimed kind, which
//!   covers all eight modules at once.
//!
//! The neighbouring case-conversion surface stays
//! claimed, and the battery pins it as a control:
//! the `str` case methods (the census's family
//! (b)-4) answer through their models in both
//! configurations today, sigma context and all. The
//! two families are independent mechanisms: the
//! (b)-4 bodies are blocked on the conversion
//! tables' packed multi-char branch (an `array::map`
//! denomination defect in both configurations), not
//! on these lookups, and nothing in this family
//! unblocks or is blocked by it -- the lookups the
//! conversion bodies will call for their sigma
//! context (`is_cased`, `is_case_ignorable`) are the
//! ones retired here. The `char`-level conversion
//! iterators collected into a `String` stop in both
//! configurations on the conversion-iterator /
//! `String::push` path (the same (b)-4 terrain),
//! identically on the base commit; they are not
//! pinned here.
//!
//! A second neighbouring limit, also outside this
//! family: `char::is_lowercase` / `is_uppercase`
//! defer to the `lowercase` / `uppercase` modules'
//! bitset `lookup`, a name no claim serves -- the
//! shipped core carries no converted body for it, so
//! the default configuration stops on the call,
//! while under the sysroot its body is collected and
//! the predicates run. That asymmetry predates this
//! family and is not pinned here.
//!
//! Every expectation below is the native compiler's
//! own output for the same guest (exit code, stdout,
//! stderr), required in the default configuration
//! and under the MIR sysroot alike. The MIR sysroot
//! is a host artifact, not a repo one: the tests
//! locate it through `SPARAGMOS_MIR_SYSROOT`,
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
        "sparagmos-driver-unicode-{}-{tag}",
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
fn property_predicates_across_scripts() {
    assert_both(
        "property-predicates",
        r##"fn main() {
    let chars = [
        'A', 'a', '0', ' ', '\u{A9}', '\u{AA}', '\u{B5}', '\u{B2}', '\u{BC}', '\u{C0}',
        '\u{DF}', '\u{E9}', '\u{391}', '\u{3B1}', '\u{3C2}', '\u{5D0}', '\u{627}',
        '\u{6F0}', '\u{416}', '\u{444}', '\u{531}', '\u{915}', '\u{93C}', '\u{966}',
        '\u{E01}', '\u{E34}', '\u{4E2D}', '\u{6587}', '\u{3042}', '\u{30A2}',
        '\u{AC00}', '\u{D7A3}', '\u{FF21}', '\u{FF10}', '\u{2160}', '\u{217B}',
        '\u{2070}', '\u{20000}', '\u{1F600}', '\u{10400}', '\u{10428}', '\u{378}',
        '\u{FFFE}', '\u{FFFF}', '\u{30000}', '\u{3FFFD}', '\u{10FFFF}', '\u{300}',
        '\u{20D0}', '\u{3099}', '\u{1D165}', '\u{AD}', '\u{600}', '\u{200B}',
        '\u{200E}', '\u{115F}', '\u{E0041}', '\u{2B0}', '\u{660}', '\u{1C5}',
        '\u{1FBC}',
    ];
    for c in chars {
        println!(
            "{:04X} a={} n={} an={} dbg={:?}",
            c as u32,
            c.is_alphabetic(),
            c.is_numeric(),
            c.is_alphanumeric(),
            c
        );
    }
}
"##,
        0,
        r##"0041 a=true n=false an=true dbg='A'
0061 a=true n=false an=true dbg='a'
0030 a=false n=true an=true dbg='0'
0020 a=false n=false an=false dbg=' '
00A9 a=false n=false an=false dbg='©'
00AA a=true n=false an=true dbg='ª'
00B5 a=true n=false an=true dbg='µ'
00B2 a=false n=true an=true dbg='²'
00BC a=false n=true an=true dbg='¼'
00C0 a=true n=false an=true dbg='À'
00DF a=true n=false an=true dbg='ß'
00E9 a=true n=false an=true dbg='é'
0391 a=true n=false an=true dbg='Α'
03B1 a=true n=false an=true dbg='α'
03C2 a=true n=false an=true dbg='ς'
05D0 a=true n=false an=true dbg='א'
0627 a=true n=false an=true dbg='ا'
06F0 a=false n=true an=true dbg='۰'
0416 a=true n=false an=true dbg='Ж'
0444 a=true n=false an=true dbg='ф'
0531 a=true n=false an=true dbg='Ա'
0915 a=true n=false an=true dbg='क'
093C a=false n=false an=false dbg='\u{93c}'
0966 a=false n=true an=true dbg='०'
0E01 a=true n=false an=true dbg='ก'
0E34 a=true n=false an=true dbg='\u{e34}'
4E2D a=true n=false an=true dbg='中'
6587 a=true n=false an=true dbg='文'
3042 a=true n=false an=true dbg='あ'
30A2 a=true n=false an=true dbg='ア'
AC00 a=true n=false an=true dbg='가'
D7A3 a=true n=false an=true dbg='힣'
FF21 a=true n=false an=true dbg='Ａ'
FF10 a=false n=true an=true dbg='０'
2160 a=true n=true an=true dbg='Ⅰ'
217B a=true n=true an=true dbg='ⅻ'
2070 a=false n=true an=true dbg='⁰'
20000 a=true n=false an=true dbg='𠀀'
1F600 a=false n=false an=false dbg='😀'
10400 a=true n=false an=true dbg='𐐀'
10428 a=true n=false an=true dbg='𐐨'
0378 a=false n=false an=false dbg='\u{378}'
FFFE a=false n=false an=false dbg='\u{fffe}'
FFFF a=false n=false an=false dbg='\u{ffff}'
30000 a=true n=false an=true dbg='𰀀'
3FFFD a=false n=false an=false dbg='\u{3fffd}'
10FFFF a=false n=false an=false dbg='\u{10ffff}'
0300 a=false n=false an=false dbg='\u{300}'
20D0 a=false n=false an=false dbg='\u{20d0}'
3099 a=false n=false an=false dbg='\u{3099}'
1D165 a=false n=false an=false dbg='\u{1d165}'
00AD a=false n=false an=false dbg='\u{ad}'
0600 a=false n=false an=false dbg='\u{600}'
200B a=false n=false an=false dbg='\u{200b}'
200E a=false n=false an=false dbg='\u{200e}'
115F a=true n=false an=true dbg='\u{115f}'
E0041 a=false n=false an=false dbg='\u{e0041}'
02B0 a=true n=false an=true dbg='ʰ'
0660 a=false n=true an=true dbg='٠'
01C5 a=true n=false an=true dbg='ǅ'
1FBC a=true n=false an=true dbg='ᾼ'
"##,
        "",
    );
}

#[test]
fn escape_debug_property_tables() {
    assert_both(
        "escape-debug",
        r##"fn main() {
    for c in [
        '\u{AD}', '\u{600}', '\u{605}', '\u{200B}', '\u{200E}', '\u{200F}', '\u{FE0F}',
        '\u{1BCA0}', '\u{E0041}', '\u{E01EF}', '\u{FFFE}', '\u{FFFF}', '\u{378}',
        '\u{115F}', '\u{17B4}', '\u{20D0}', '\u{3099}', '\u{1D165}', '\u{3FFFD}',
        '\u{61}', '\u{3B1}', '\u{4E2D}', '\u{1F600}', '\u{FF9E}', '\u{7F}',
        '\u{2028}', '\u{3000}', '\u{1680}',
    ] {
        println!("{:?}", c);
    }
    println!("{:?}", "a\u{200B}b\u{AD}\u{4E2D}\u{600}");
}
"##,
        0,
        r##"'\u{ad}'
'\u{600}'
'\u{605}'
'\u{200b}'
'\u{200e}'
'\u{200f}'
'\u{fe0f}'
'\u{1bca0}'
'\u{e0041}'
'\u{e01ef}'
'\u{fffe}'
'\u{ffff}'
'\u{378}'
'\u{115f}'
'\u{17b4}'
'\u{20d0}'
'\u{3099}'
'\u{1d165}'
'\u{3fffd}'
'a'
'α'
'中'
'😀'
'ﾞ'
'\u{7f}'
'\u{2028}'
'\u{3000}'
'\u{1680}'
"a\u{200b}b\u{ad}中\u{600}"
"##,
        "",
    );
}

#[test]
fn property_digest_low_range() {
    assert_both(
        "property-digest",
        r##"fn digest(mut h: u64, v: u64) -> u64 {
    h ^= v;
    h.wrapping_mul(0x100000001b3)
}

fn main() {
    let mut ac = 0u64;
    let mut ah = 0xcbf29ce484222325u64;
    let mut nc = 0u64;
    let mut nh = 0xcbf29ce484222325u64;
    for cp in 0..0x1000u32 {
        if let Some(c) = char::from_u32(cp) {
            if c.is_alphabetic() {
                ac += 1;
                ah = digest(ah, cp as u64);
            }
            if c.is_numeric() {
                nc += 1;
                nh = digest(nh, cp as u64);
            }
        }
    }
    println!("range0-1000 alphabetic count={ac} hash={ah:016x}");
    println!("range0-1000 numeric count={nc} hash={nh:016x}");
}
"##,
        0,
        r##"range0-1000 alphabetic count=2749 hash=bbb7deec3366abaa
range0-1000 numeric count=224 hash=54632b85d780842f
"##,
        "",
    );
}

#[test]
fn str_case_conversion_neighbouring_surface() {
    assert_both(
        "str-case",
        r##"fn main() {
    for s in [
        "ΣΣ", "ΑΣΑ", "ΟΣ.", "ΣΊΣΥΦΟΣ", "ΣΑΣ ΣΑΣ", "ΟΔΥΣΣΕΥΣ", "Hello World",
        "İIıi", "ßẞ", "ǅǆǄ", "ﬀﬁ", "Σ", "ΟΣ",
    ] {
        println!("[{s}] lower=[{}] upper=[{}]", s.to_lowercase(), s.to_uppercase());
    }
}
"##,
        0,
        r##"[ΣΣ] lower=[σς] upper=[ΣΣ]
[ΑΣΑ] lower=[ασα] upper=[ΑΣΑ]
[ΟΣ.] lower=[ος.] upper=[ΟΣ.]
[ΣΊΣΥΦΟΣ] lower=[σίσυφος] upper=[ΣΊΣΥΦΟΣ]
[ΣΑΣ ΣΑΣ] lower=[σας σας] upper=[ΣΑΣ ΣΑΣ]
[ΟΔΥΣΣΕΥΣ] lower=[οδυσσευς] upper=[ΟΔΥΣΣΕΥΣ]
[Hello World] lower=[hello world] upper=[HELLO WORLD]
[İIıi] lower=[i̇iıi] upper=[İIII]
[ßẞ] lower=[ßß] upper=[SSẞ]
[ǅǆǄ] lower=[ǆǆǆ] upper=[ǄǄǄ]
[ﬀﬁ] lower=[ﬀﬁ] upper=[FFFI]
[Σ] lower=[σ] upper=[Σ]
[ΟΣ] lower=[ος] upper=[ΟΣ]
"##,
        "",
    );
}
