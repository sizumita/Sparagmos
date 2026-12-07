//! The `JoinHandle` round trip through a `Vec`
//! under the MIR sysroot (phase 2, Issue #1241).
//!
//! A spawned thread's handle is a model value --
//! the thread's token word under the one-field
//! wrappers of the real `JoinHandle` layout --
//! and the join model recognises that form. The
//! handle reaches a `Vec`'s buffer as a typed
//! element write; the buffer is a memory-resident
//! element block, and the model form does not
//! encode into the block's bytes at the real
//! layout (the layout's inner record carries
//! fields the model value does not), so the write
//! demotes the block: the value leaves memory and
//! a handle fiction -- a tuple of the elements
//! written so far -- takes its place in the
//! handle table.
//!
//! The demote seeded that fiction from the one
//! patched element, whatever the block's element
//! count: a two-element buffer's fiction ran to
//! one element. Every position past the fiction's
//! end was then misjudged on both sides. On the
//! write side, the handle-held byte route prices
//! an index past the fiction of a demoted block
//! as a byte position, and a wide element whose
//! value fits in a byte -- a handle over a small
//! token word is exactly that, its wrappers
//! unwrapping to the token -- was stored as that
//! one byte in the block's memory: the element
//! write reported success and stored no element.
//! On the read side, the same index priced as
//! past the written region, the read fell back to
//! the block's bytes, which no element write had
//! ever reached, and the codec decoded the real
//! layout out of unwritten bytes -- a
//! `JoinHandle`-shaped value with every leaf
//! uninitialised. That value is what reached the
//! join model, which stopped: `type mismatch in
//! JoinHandle::join: expected a join handle
//! value, found ADT value`.
//!
//! The fix is in the shared demote judgement,
//! not in anything handle-shaped: the fiction of
//! a raw element block is padded to the block's
//! element count with the uninitialised value --
//! the assembly the read side's whole-value load
//! already performs for such a block (see
//! `elem_block_elements`) -- so positions past
//! the first written element are element
//! positions of the fiction, priced as such by
//! the byte route and the projected read alike.
//! Any element kind that demotes out of a
//! memory-resident block takes the same round
//! trip; the guests below pin the measured one.
//!
//! Every expectation is the native compiler's
//! own output for the same guest (exit code,
//! stdout, stderr). The MIR sysroot is a host
//! artifact, not a repo one: the tests locate it
//! through `SPARAGMOS_MIR_SYSROOT`, falling back
//! to `~/sysroot-mir-1.100.0-rel`, and skip when
//! it is absent (CI has none, and its behaviour
//! must stay the default one). The
//! default-configuration runs need no sysroot and
//! always run. Spawned children print nothing:
//! the main thread's line is the whole output.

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
        "sparagmos-driver-joinhandle-{}-{tag}",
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

#[test]
fn vec_two_handles_join_sum() {
    // The minimal repro: the second push into a
    // fresh Vec is the first element past the
    // demote's one-element fiction.
    assert_both(
        "vec-two-join",
        r#"use std::thread;
fn main() {
    let mut hs = Vec::new();
    hs.push(thread::spawn(|| 1));
    hs.push(thread::spawn(|| 2));
    let mut total = 0;
    for h in hs {
        total += h.join().unwrap();
    }
    println!("total={total}");
}
"#,
        0,
        "total=3\n",
        "",
    );
}

#[test]
fn vec_growth_handles_join_sum() {
    // Four pushes cross two capacity growths of
    // the demoted block; the fiction the realloc
    // carries has to keep every element's
    // position.
    assert_both(
        "vec-growth-join",
        r#"use std::thread;
fn main() {
    let mut hs = Vec::new();
    hs.push(thread::spawn(|| 1));
    hs.push(thread::spawn(|| 2));
    hs.push(thread::spawn(|| 3));
    hs.push(thread::spawn(|| 4));
    let mut total = 0;
    for h in hs {
        total += h.join().unwrap();
    }
    println!("total={total}");
}
"#,
        0,
        "total=10\n",
        "",
    );
}

#[test]
fn vec_with_capacity_handles_join() {
    // The block born handle-held (its fiction
    // starts at the full capacity) is the control
    // shape: it served this round trip before the
    // fix and must keep serving it.
    assert_both(
        "vec-capacity-join",
        r#"use std::thread;
fn main() {
    let mut hs = Vec::with_capacity(4);
    hs.push(thread::spawn(|| 1));
    hs.push(thread::spawn(|| 2));
    hs.push(thread::spawn(|| 3));
    let mut total = 0;
    for h in hs {
        total += h.join().unwrap();
    }
    println!("total={total}");
}
"#,
        0,
        "total=6\n",
        "",
    );
}

#[test]
fn array_handles_join_sum() {
    // The same handle form through a fixed array:
    // no Vec machinery between the handles and
    // the joins.
    assert_both(
        "array-join",
        r#"use std::thread;
fn main() {
    let hs: [thread::JoinHandle<i32>; 2] = [
        thread::spawn(|| 7),
        thread::spawn(|| 8),
    ];
    let mut total = 0;
    for h in hs {
        total += h.join().unwrap();
    }
    println!("total={total}");
}
"#,
        0,
        "total=15\n",
        "",
    );
}
