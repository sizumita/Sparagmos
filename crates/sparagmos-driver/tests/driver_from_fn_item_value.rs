//! Regression battery for the fn-item-value `From` /
//! `Into` demand family (the family
//! `tests/run-make/repr128-dwarf` was gated on after
//! PR #1372): a trait-method instance demanded only as
//! a function-item value -- a `From::from` handed to a
//! combinator, the shape of gimli's `Section::load`
//! passing each section type's `from` to `Result::map`
//! -- collected no body, because the conversion model
//! claims the definition name and the reach walk
//! excluded builtin-claimed instances from collection
//! unless a direct-call judgement demanded the body.
//! A call through the value then stopped as an unknown
//! function under the instance name PR #1372's
//! `fn_def_value_key` guard produces.
//!
//! The reach walk now collects a `From` / `Into`
//! instance body under a value demand for every pair
//! (`value_demand_needs_body`), and the conversion
//! pre-emption (`value_demand_builtin_preempts`) keeps
//! direct calls on the model for exactly the pairs the
//! model serves, so the collected body binds the value
//! call and the pairs the model declines (whose bodies
//! a direct call already binds).
//!
//! The guest exercises, in one program:
//! - two guest-crate `From` instances demanded only as
//!   values (a `u32` wrapper and a `String` wrapper,
//!   through `Option::map` / `Result::map`);
//! - a model-served pair (`Vec<u8>` from `&[u8]`)
//!   demanded as a value and called directly, pinning
//!   that the direct call keeps the model and the
//!   value call the body, with equal results;
//! - direct calls of the two guest instances, pinning
//!   that their direct calls keep binding the body.
//!
//! On the unfixed base the run stops at a value call
//! with an unknown-function error naming the instance
//! (the `Vec<u8>` value is the one reported: "unknown
//! function `<std::vec::Vec<u8, std::alloc::Global> as
//! std::convert::From>::from`", exit 2).

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn driver_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_sparagmos-driver"))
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

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-from-fn-item-{}-{tag}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_driver(src: &Path, cwd: &Path, extra: &[&str]) -> Output {
    Command::new(driver_bin())
        .arg("run")
        .arg(src)
        .args(extra)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("failed to run sparagmos-driver")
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

const GUEST: &str = r#"#[derive(Debug, PartialEq)]
struct Wrap(u32);

impl From<u32> for Wrap {
    fn from(v: u32) -> Self {
        Wrap(v + 1)
    }
}

#[derive(Debug, PartialEq)]
struct Named(String);

impl From<String> for Named {
    fn from(v: String) -> Self {
        Named(v + "!")
    }
}

fn main() {
    let w = Some(41u32).map(<Wrap as From<u32>>::from).unwrap();
    let n = Ok::<String, ()>(String::from("hi"))
        .map(<Named as From<String>>::from)
        .unwrap();
    let bytes: &[u8] = b"ab";
    let v1 = std::iter::once(bytes)
        .map(<Vec<u8> as From<&[u8]>>::from)
        .next()
        .unwrap();
    let w2 = Wrap::from(9u32);
    let v2 = Vec::from(bytes);
    println!("{w:?} {n:?} {v1:?} {w2:?} {v2:?}");
}
"#;

const EXPECTED: &str = "Wrap(42) Named(\"hi!\") [97, 98] Wrap(10) [97, 98]\n";

#[test]
fn from_fn_item_value() {
    let dir = temp_dir("value");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let guest = dir.join("guest.rs");
    std::fs::File::create(&guest)
        .unwrap()
        .write_all(GUEST.as_bytes())
        .unwrap();
    let out = run_driver(&guest, &work, &[]);
    assert_run("default", &out, 0, EXPECTED, "");
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_driver(
        &guest,
        &work,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
    );
    assert_run("mir", &out, 0, EXPECTED, "");
}
