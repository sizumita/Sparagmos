//! The scalar-cast `From` / `Into` family: conversions
//! between two primitive scalar types whose core
//! implementations are one-line `as` casts.
//!
//! The defect this battery pins the cure of: in the
//! default configuration the `From::from` / `Into::into`
//! claim kept the conversion model's dispatch as the
//! only execution, and that dispatch serves exactly two
//! shapes -- the identity conversion and the
//! integer-to-integer conversions, where the stored
//! value already denotes the result. Every other scalar
//! pair stopped at the model's fallthrough with
//! "From::from from u8 to char is not runtime-supported"
//! (and its siblings): a `u8` to a `char`, a boolean to
//! an integer, an integer to a float, a `char` to an
//! integer, a narrower float to a wider one. Under a
//! MIR sysroot the claim retires and the same guests
//! ran, so the two configurations disagreed on core's
//! most basic conversions; eight run-make records
//! (the linker-flag and `rust-lld` recipes among them)
//! stopped on the `u8`-to-`char` instance inside their
//! support crates.
//!
//! The cure is a collection judgement, not a model
//! extension: for exactly the scalar pairs the model
//! does not serve, the reach walk collects the core
//! instance body (see `scalar_cast_needs_body` in the
//! driver's reach walk), and call resolution binds the
//! collected body as it does for any other instance.
//! A scalar source with a scalar target is always
//! core's own impl (the orphan rule leaves no other),
//! so no modelled conversion is displaced: the pairs
//! the model serves -- identity and integer-to-integer
//! -- keep the model, pinned below, and every other
//! `From` shape is untouched.
//!
//! Every expectation below is the native compiler's
//! own output for the same guest (exit code, stdout,
//! and stderr). The MIR sysroot is a host artifact, not
//! a repo one: the tests locate it through
//! `SPARAGMOS_MIR_SYSROOT`, falling back to
//! `~/sysroot-mir-1.100.0-rel`, and skip when it is
//! absent (CI has none, and its behaviour must stay the
//! default one). The default-configuration tests need
//! no sysroot and always run.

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
        "sparagmos-driver-fromcast-{}-{tag}",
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

/// The family's namesake: every spelling of the
/// `u8`-to-`char` conversion runs the collected core
/// body in the default configuration, as it always did
/// under a MIR sysroot.
#[test]
fn u8_to_char_spellings() {
    assert_both(
        "u8char",
        r#"fn main() {
    println!("{}", char::from(97u8));
    println!("{}", <char as From<u8>>::from(98u8));
    let c: char = 65u8.into();
    println!("{}", c);
}
"#,
        0,
        "a\nb\nA\n",
        "",
    );
}

/// The conversion named as a function value: the
/// demand through the constant takes the same
/// collection judgement as the direct call.
#[test]
fn u8_to_char_as_function_value() {
    assert_both(
        "fnval",
        r#"fn main() {
    let s: String = (97u8..=99).map(char::from).collect();
    println!("{}", s);
    let f: fn(u8) -> char = <char as From<u8>>::from;
    println!("{}", f(65u8));
}
"#,
        0,
        "abc\nA\n",
        "",
    );
}

/// The remaining scalar pairs the model declines:
/// boolean to integer, integer to float, float to
/// wider float, and `char` to integer all run their
/// core cast bodies now.
#[test]
fn scalar_cast_pairs_the_model_declines() {
    assert_both(
        "pairs",
        r#"fn main() {
    println!("{}", u8::from(true));
    println!("{}", f32::from(97u8));
    println!("{}", f64::from(97u8));
    println!("{}", f64::from(-3i32));
    println!("{}", f64::from(1.5f32));
    println!("{}", u32::from('A'));
    println!("{}", u64::from('\u{2603}'));
}
"#,
        0,
        "1\n97\n97\n-3\n1.5\n65\n9731\n",
        "",
    );
}

/// The pairs the model serves keep the model: the
/// identity conversion and the integer-to-integer
/// conversions are exact in both configurations,
/// unchanged by the collection judgement.
#[test]
fn scalar_pairs_the_model_serves() {
    assert_both(
        "served",
        r#"fn main() {
    println!("{}", u64::from(65535u16));
    println!("{}", i128::from(-5i8));
    println!("{}", u8::from(200u8));
    println!("{}", i64::from(-7i16));
}
"#,
        0,
        "65535\n-5\n200\n-7\n",
        "",
    );
}
