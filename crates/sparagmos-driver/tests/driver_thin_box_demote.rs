//! The demote fiction's padding, judged (fix-forward
//! for the `thin_new` regression PR #1242 brought).
//!
//! A projected write that no byte pricing judges
//! demotes a memory-resident raw element block: the
//! value leaves memory and a fiction -- a tuple the
//! projected writes patch -- takes its place in the
//! handle table. PR #1242 (Issue #1241) padded that
//! fiction to the block's element count with the
//! uninitialised value, so positions past the first
//! written element price as element positions of the
//! fiction on both the write side and the read side.
//! The padding took its width from whichever source
//! answered first, ending at the element-width record
//! an access left on the block (`elem_block_width`).
//!
//! That record names how one access priced the block,
//! not what the block's elements are, and the official
//! record `tests/ui/box/thin_new.rs` is the measured
//! counterexample. A thin box's slice allocation is a
//! header word ahead of a payload (eight bytes of
//! length, then the elements): the header's write
//! demotes the block with no type on record and no
//! caller type (it comes through a raw pointer), the
//! fiction is the one-item slot tuple holding the
//! length word, and an access had recorded the
//! block's width as that word's eight bytes. The
//! padding extended the fiction to two items,
//! claiming the payload's byte range for a store that
//! does not hold it; the fiction's new length repriced
//! the construction's own judgements (the byte route
//! derives a fiction's element width from the extent
//! over its length), the payload never landed in guest
//! memory, and the byte-slot read of the value region
//! found the padding's uninitialised item in the
//! fiction and nothing in memory: the run stopped
//! with `read of uninitialized place`, where the base
//! had printed the slice. Measured on the head PR
//! #1242 landed on: the default configuration stops
//! on the two- and four-element slice guests below
//! and on the full guest; with the padding gated as
//! below, all three are native-exact.
//!
//! The gate is the padding's own meaning. The padding
//! claims the fiction as the block's element store
//! for the whole extent -- every position an element
//! position, the unwritten ones uninitialised
//! elements -- and the claim stands only where a type
//! denominates the block's elements: the type on
//! record for the block, or the demoting write's own
//! type, with the fiction's items that type's values
//! (the validation the read side's whole-value load
//! applies to a held tuple in `elem_block_elements`).
//! A block its other accesses denominate in bytes
//! keeps the positions past the fiction's end for the
//! read side's memory fallback. The `JoinHandle`
//! round trip below is the counterweight: its buffer's
//! record is the element type itself, the padding
//! fires, and the read-back stays exact in both
//! configurations (the `driver_join_handle_vec`
//! battery carries that family's own shapes).
//!
//! The MIR-configuration pins of the slice guests are
//! the base's own behaviour, unchanged by this pass
//! and measured identical on the pre-#1242 base: the
//! body-served `WithHeader` value region reads through
//! a pointer displaced by the header's width, and the
//! run stops mid-print (`displaced 4 bytes from a
//! value boundary`). That stop is a different family's
//! remainder, pinned here so this pass's gate is seen
//! to leave it exactly as it stood.
//!
//! Every default-configuration expectation is the
//! native compiler's own output for the same guest
//! (exit code, stdout, stderr). The MIR sysroot is a
//! host artifact, not a repo one: the tests locate it
//! through `SPARAGMOS_MIR_SYSROOT`, falling back to
//! `~/sysroot-mir-1.100.0-rel`, and skip when it is
//! absent (CI has none, and its behaviour must stay
//! the default one). The default-configuration runs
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
        "sparagmos-driver-thinbox-{}-{tag}",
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
        .env("RUSTC_BOOTSTRAP", "1")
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

enum Expect {
    /// Exit code, exact stdout, exact stderr.
    Exact(i32, &'static str, &'static str),
    /// A stop after partial stdout: exit code 2, the
    /// exact stdout the guest printed before the stop,
    /// and a stderr naming `needle`.
    StopAfter(&'static str, &'static str),
}

fn assert_expect(tag: &str, out: &Output, expect: &Expect) {
    match expect {
        Expect::Exact(code, stdout, stderr) => {
            assert_run(tag, out, *code, stdout, stderr)
        }
        Expect::StopAfter(stdout, needle) => {
            assert_eq!(
                out.status.code(),
                Some(2),
                "guest {tag} exited wrong: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                *stdout,
                "guest {tag} printed the wrong stdout before the stop"
            );
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains(needle),
                "guest {tag} stderr lacks {needle:?}: {stderr}"
            );
        }
    }
}

/// Run `src` in both configurations and require the
/// same exact outcome.
fn assert_both(tag: &str, src: &str, code: i32, stdout: &str, stderr: &str) {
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

/// Run `src` in both configurations and require a
/// per-configuration outcome.
fn assert_split(
    tag: &str,
    src: &str,
    default: &Expect,
    mir: &Expect,
) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_expect(&format!("{tag}/default"), &out, default);
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_driver(
        &guest,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
        &[],
    );
    assert_expect(&format!("{tag}/mir"), &out, mir);
}

#[test]
fn slice_box_two_elements() {
    // The minimal regression shape: a thin box over a
    // two-element slice, printed. The default
    // configuration stopped with `read of
    // uninitialized place` on the head PR #1242 landed
    // on; the MIR configuration keeps the base's
    // displaced-pointer stop mid-print.
    assert_split(
        "slice-two",
        r##"#![feature(thin_box)]
use std::boxed::ThinBox;
fn main() {
    let thin_slice = ThinBox::<[i32]>::new_unsize([7, 8]);
    println!("{:?}", thin_slice);
}
"##,
        &Expect::Exact(0, "[7, 8]\n", ""),
        &Expect::StopAfter(
            "[7, ",
            "displaced 4 bytes from a value boundary",
        ),
    );
}

#[test]
fn slice_box_four_elements() {
    // The official record's own slice case.
    assert_split(
        "slice-four",
        r##"#![feature(thin_box)]
use std::boxed::ThinBox;
fn main() {
    let thin_slice = ThinBox::<[i32]>::new_unsize([1, 2, 3, 4]);
    println!("{:?}", thin_slice);
}
"##,
        &Expect::Exact(0, "[1, 2, 3, 4]\n", ""),
        &Expect::StopAfter(
            "[1, ",
            "displaced 4 bytes from a value boundary",
        ),
    );
}

#[test]
fn thin_new_official_guest() {
    // `tests/ui/box/thin_new.rs` verbatim: the record
    // the official measurement lost to the padding and
    // this pass restores.
    assert_split(
        "thin-new",
        r##"#![feature(thin_box)]
//@ run-pass
use std::boxed::ThinBox;
use std::error::Error;
use std::{fmt, mem};

fn main() {
    let thin_error: ThinBox<dyn Error> = ThinBox::new_unsize(Foo);
    assert_eq!(mem::size_of::<*const i32>(), mem::size_of_val(&thin_error));
    println!("{:?}", thin_error);

    let thin = ThinBox::new(42i32);
    assert_eq!(mem::size_of::<*const i32>(), mem::size_of_val(&thin));
    println!("{:?}", thin);

    let thin_slice = ThinBox::<[i32]>::new_unsize([1, 2, 3, 4]);
    assert_eq!(mem::size_of::<*const i32>(), mem::size_of_val(&thin_slice));
    println!("{:?}", thin_slice);
}

#[derive(Debug)]
struct Foo;

impl fmt::Display for Foo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "boooo!")
    }
}

impl Error for Foo {}
"##,
        &Expect::Exact(0, "Foo\n42\n[1, 2, 3, 4]\n", ""),
        &Expect::StopAfter(
            "Foo\n42\n[1, ",
            "displaced 4 bytes from a value boundary",
        ),
    );
}

#[test]
fn dyn_error_box() {
    // The thin box over a trait object: exact in both
    // configurations, before and after this pass.
    assert_both(
        "dyn-error",
        r##"#![feature(thin_box)]
use std::boxed::ThinBox;
use std::error::Error;
use std::fmt;
#[derive(Debug)]
struct Foo;
impl fmt::Display for Foo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "boooo!")
    }
}
impl Error for Foo {}
fn main() {
    let thin_error: ThinBox<dyn Error> = ThinBox::new_unsize(Foo);
    println!("{:?}", thin_error);
}
"##,
        0,
        "Foo\n",
        "",
    );
}

#[test]
fn sized_scalar_box() {
    // The sized thin box over a scalar: its unit header
    // is the zero-sized write the demote must find the
    // block pristine after; exact in both
    // configurations.
    assert_both(
        "sized-scalar",
        r##"#![feature(thin_box)]
use std::boxed::ThinBox;
fn main() {
    let thin = ThinBox::new(42i32);
    println!("{:?}", thin);
}
"##,
        0,
        "42\n",
        "",
    );
}

#[test]
fn vec_join_handle_round_trip() {
    // The counterweight: the padding's own case. A
    // vector buffer's record is the element type, the
    // gate lets the padding fire, and handles read back
    // out of the vector join exactly in both
    // configurations (Issue #1241, PR #1242).
    assert_both(
        "join-handles",
        r#"use std::sync::atomic::{AtomicUsize, Ordering};
static COUNT: AtomicUsize = AtomicUsize::new(0);
fn main() {
    let mut v = Vec::new();
    for _ in 0..3 {
        v.push(std::thread::spawn(|| {
            COUNT.fetch_add(1, Ordering::SeqCst);
        }));
    }
    for h in v {
        h.join().unwrap();
    }
    println!("count={}", COUNT.load(Ordering::SeqCst));
}
"#,
        0,
        "count=3\n",
        "",
    );
}
