//! `array::map`'s element hand-off and the case
//! conversions that ride it, under the MIR sysroot
//! (phase 2, Issue #1163).
//!
//! The defect this battery pins was shared by every
//! configuration: `array::map`'s machinery
//! (`try_map` -> `Drain::new` -> `try_from_fn` ->
//! `FnMut::call_mut`) reads the current element out of
//! the `ManuallyDrop<[T; N]>` local through an element
//! pointer, as a shaped load over the wrapper place.
//! The byte view prices that place by its declared
//! type, which names the wrapper definition alone --
//! and when the program records two instantiations of
//! the one definition (a `ManuallyDrop<[u16; 3]>`
//! beside the `ManuallyDrop<u16>` the element read's
//! own machinery mentions), the bare name decides no
//! layout, every byte walk over the place declines,
//! and the element place's assignment rejects the
//! whole wrapper aggregate (`type mismatch in
//! assignment: expected Uint(U16), found ADT value`).
//! The byte view now prices such a place by the
//! instance the owning body's own instance table
//! records for the name, falling back to the instance
//! the local's recorded size denotes -- the two
//! witnesses are needed because two instantiations
//! can span the same size (a `ManuallyDrop<[u16; 8]>`
//! and a `ManuallyDrop<[i32; 4]>` in one program, both
//! sixteen bytes, pinned below). A name the
//! program-wide resolution already decides keeps its
//! denomination, so the fix only ever composes walks
//! that declined before.
//!
//! With the hand-off exact, census family (b)-4's
//! `ToUppercase` / `ToLowercase` retire into
//! `mir_std_str_surface_kind`: their bodies run the
//! real conversion tables, including the packed
//! multi-character branch (U+FB00, U+1FB3 and their
//! kin) whose `[u16; 3]` mapping is an `array::map`
//! over the packed units. The kinds also claim the
//! `char` spellings: the model never served those (a
//! `char` argument is not string data, and the claim
//! refuses it in every configuration, on the base
//! commit as here), and under the MIR sysroot the
//! constructor body builds the real iterator state --
//! the shapes that consume it whole (`count`) are
//! exact, and the shapes that step it stop at the
//! modelled iterator state machine's runtime-support
//! gate, which is the iterator enrolment family's
//! surface, not this one. Both halves are pinned
//! below.
//!
//! Census effect: family (b)-4's remainder falls
//! from six kinds to four (`StrContains`,
//! `StrAsBytesMut`, `StrMakeAsciiCase`,
//! `OsStringIntoBoxedOsStr`), and the retireable
//! backlog from 75 to 73.
//!
//! Every expectation below is the native compiler's
//! own output for the same guest (exit code, stdout,
//! stderr), required in the default configuration and
//! under the MIR sysroot alike, except where a test
//! says otherwise. The MIR sysroot is a host artifact,
//! not a repo one: the tests locate it through
//! `SPARAGMOS_MIR_SYSROOT`, falling back to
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
        "sparagmos-driver-arraymap-{}-{tag}",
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

/// Run `src` under the MIR sysroot only (skipped when
/// this host has none) and require a conversion stop:
/// exit code 2, empty stdout, and a stderr naming
/// `needle`.
fn assert_stop_mir(tag: &str, src: &str, needle: &str) {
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
    assert_eq!(
        out.status.code(),
        Some(2),
        "guest {tag}/mir exited wrong: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "",
        "guest {tag}/mir printed on a stop"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(needle),
        "guest {tag}/mir stopped on the wrong error: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The minimal defect shape: a `[u16; 3]` mapped
/// element-wise. On the base commit this stops in
/// every configuration with the aggregate assignment
/// mismatch named in the module docs.
#[test]
fn map_u16_elements() {
    assert_both(
        "map-u16",
        r#"fn main() {
    let a: [u16; 3] = [1, 2, 3];
    let b = a.map(|x| x + 10);
    println!("{:?}", b);
}
"#,
        0,
        "[11, 12, 13]\n",
        "",
    );
}

/// The mapped array consumed as a value: the hand-off
/// runs once per element and the result feeds an
/// ordinary slice iteration.
#[test]
fn map_u16_sum() {
    assert_both(
        "map-u16-sum",
        r#"fn main() {
    let a: [u16; 3] = [1, 2, 3];
    let b = a.map(|x| x + 10);
    println!("{}", b.iter().sum::<u16>());
}
"#,
        0,
        "36\n",
        "",
    );
}

/// The hand-off at other denominations: a `u32`
/// element, the identity closure, and a closure
/// capturing its environment.
#[test]
fn map_denominations() {
    assert_both(
        "map-denominations",
        r#"fn main() {
    let a: [u32; 3] = [1, 2, 3];
    println!("{}", a.map(|x| x + 10).iter().sum::<u32>());
    let b: [u16; 3] = [1, 2, 3];
    println!("{}", b.map(|x| x).iter().sum::<u16>());
    let base = 10u16;
    let c: [u16; 3] = [1, 2, 3];
    println!("{}", c.map(|x| x + base).iter().sum::<u16>());
}
"#,
        0,
        "36\n6\n36\n",
        "",
    );
}

/// Two maps in one program: each `try_map` body prices
/// its own wrapper local, and neither map's instance
/// resolution disturbs the other's.
#[test]
fn map_twice() {
    assert_both(
        "map-twice",
        r#"fn main() {
    let a: [u16; 3] = [1, 2, 3];
    let b = a.map(|x| x + 10);
    println!("{:?}", b);
    let c: [u16; 3] = [4, 5, 6];
    let d = c.map(|x| x * 2);
    println!("{:?}", d);
}
"#,
        0,
        "[11, 12, 13]\n[8, 10, 12]\n",
        "",
    );
}

/// The witness-collision shape: one program holding
/// `ManuallyDrop<u16>` and `ManuallyDrop<[u16; 3]>`
/// beside maps over `[u16; 3]`, `[u16; 8]` and
/// `[i32; 4]` -- the two array wrappers span sixteen
/// bytes each, so the recorded size alone cannot
/// decide between them and the owning body's instance
/// table is the deciding witness. The plain wrapper
/// reads ride along as controls.
#[test]
fn map_wrapper_size_collision() {
    assert_both(
        "map-collision",
        r#"use std::mem::ManuallyDrop;
fn main() {
    let a: [u16; 3] = [1, 2, 3];
    let b = a.map(|x| x + 10);
    println!("{:?}", b);
    let mut m = ManuallyDrop::new(41u16);
    let p: *const u16 = &*m;
    println!("{}", unsafe { *p });
    let mut w = ManuallyDrop::new([5u16, 6, 7]);
    let q: *const u16 = w.as_ptr() as *const u16;
    println!("{}", unsafe { *q });
    let c: [u16; 8] = [1, 2, 3, 4, 5, 6, 7, 8];
    let d = c.map(|x| x * x);
    println!("{}", d.iter().sum::<u16>());
    let e: [i32; 4] = [-3, 0, 7, 100];
    let f = e.map(|x| x.abs());
    println!("{:?}", f);
}
"#,
        0,
        "[11, 12, 13]\n41\n5\n204\n[3, 0, 7, 100]\n",
        "",
    );
}

/// The packed multi-character mappings the retirement
/// turns on: ligatures and the U+1FB3 / U+1FBC /
/// U+1F88 rows, whose conversions assemble a
/// `[u16; 3]` through `array::map` in the packed
/// branch. Exact through the model in the default
/// configuration and through the bodies under the MIR
/// sysroot.
#[test]
fn case_packed_mappings() {
    assert_both(
        "case-packed",
        r#"fn main() {
    println!("{}", "\u{FB00}".to_uppercase());
    println!("{}", "\u{FB01}".to_uppercase());
    println!("{}", "\u{FB03}".to_uppercase());
    println!("{}", "\u{FB06}".to_uppercase());
    println!("{}", "\u{1FB3}".to_uppercase());
    println!("{}", "\u{149}".to_uppercase());
    println!("{}", "\u{1F0}".to_uppercase());
    println!("{}", "a\u{FB00}b".to_uppercase());
    println!("{}", "\u{1FBC}".to_lowercase());
    println!("{}", "\u{130}".to_lowercase());
    println!("{}", "\u{1F88}".to_lowercase());
    println!("{}", "X\u{1FB3}Y".to_uppercase());
}
"#,
        0,
        "FF\nFI\nFFI\nST\nΑΙ\nʼN\nJ̌\nAFFB\nᾳ\ni̇\nᾀ\nXΑΙY\n",
        "",
    );
}

/// The wider case battery over owned and borrowed
/// strings: the fast-table rows (final sigma, the
/// dotted I, the ǆ/Ǆ pair) plus packed rows inside a
/// longer string, exact in both configurations.
#[test]
fn case_mixed_battery() {
    assert_both(
        "case-mixed",
        r#"fn main() {
    println!("{}", "Hello World".to_uppercase());
    println!("{}", "Hello World".to_lowercase());
    println!("{}", "ß".to_uppercase());
    println!("{}", "ΣΊΣΥΦΟΣ".to_lowercase());
    println!("{}", "Σ".to_lowercase());
    println!("{}", "ΟΣ".to_lowercase());
    println!("{}", "I".to_lowercase());
    println!("{}", "i\u{307}".to_uppercase());
    println!("{}", "ǆeněk".to_uppercase());
    println!("{}", "ǄENĚK".to_lowercase());
    println!("{}", "aBc123XyZ".to_uppercase());
    println!("{}", "ΣΑΣ".to_lowercase());
    let owned = String::from("mixed ß \u{FB00} text");
    println!("{}", owned.to_uppercase());
    println!("{}", owned.to_lowercase());
}
"#,
        0,
        "HELLO WORLD\nhello world\nSS\nσίσυφος\nσ\nος\ni\nİ\nǄENĚK\nǆeněk\nABC123XYZ\nσας\nMIXED SS FF TEXT\nmixed ß ﬀ text\n",
        "",
    );
}

/// The `char` spellings under the MIR sysroot: the
/// constructor body builds the real iterator state and
/// the whole-value consumer (`count`) reads it
/// exactly, packed rows included. (In the default
/// configuration the claim refuses a `char` argument
/// outright, as it does on the base commit.)
#[test]
fn char_case_count() {
    assert_mir(
        "char-case-count",
        r#"fn main() {
    println!("{}", 'ß'.to_uppercase().count());
    println!("{}", 'K'.to_lowercase().count());
    println!("{}", '\u{FB00}'.to_uppercase().count());
}
"#,
        0,
        "2\n1\n2\n",
    );
}

/// The `char` spellings' stepping stays at the
/// modelled iterator state machine's runtime-support
/// gate under the MIR sysroot: stepping a
/// body-built `char::ToUppercase` belongs to the
/// iterator enrolment family. The same guest stops in
/// the default configuration too, at the model's
/// refusal of a `char` argument.
#[test]
fn char_case_stepping_gate() {
    assert_stop_mir(
        "char-case-step",
        r#"fn main() {
    for c in 'a'.to_uppercase() { print!("{}", c); }
    println!();
}
"#,
        "IntoIterator::into_iter for std::char::ToUppercase is not runtime-supported",
    );
}
