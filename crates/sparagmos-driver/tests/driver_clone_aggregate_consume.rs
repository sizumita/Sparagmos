//! The modelled `Clone` of a named aggregate whose
//! fields own counted or boxed storage.
//!
//! A `Clone::clone` call with no converted body is
//! served by the model's clone (`clone_modelled_value`).
//! For a tuple, an array, a closure or a container the
//! model clones each part with the part's own tag, so a
//! counted part moves its count and a boxed part
//! re-boxes. A named aggregate (a struct value) used to
//! keep the plain value copy instead: every owned field
//! was duplicated without being acquired, so the two
//! copies' drops released the same counted allocation
//! twice -- the first drop freed it and the second
//! drop's handle release dereferenced a reference into
//! the freed allocation (the stop the run-make recipes
//! `pass-linker-flags` and its siblings converged on,
//! where a `regex_automata::meta::regex::RegexInfo`
//! clone duplicated its `Arc` field the same way). The
//! modelled clone now routes a named aggregate through
//! the same typed aggregate clone the container element
//! routes use, and falls back to the copy only for a
//! shape that clone does not cover.
//!
//! The guests reach the modelled clone through the
//! `Cloned` iterator adapter: the adapter is itself
//! modelled, so the item clone it performs is the
//! model's, whatever body the guest's own derived
//! `Clone` has. Every expectation below is the native
//! compiler's own output for the same guest. The last
//! guest is the control: a genuinely dangling
//! dereference still stops -- the fix is in the clone's
//! count discipline, not in the freed-dereference
//! judgement.
//!
//! The battery pins the default configuration, the one
//! whose claims serve the modelled clone. Under the
//! MIR sysroot configuration the same guests stop
//! earlier on that configuration's own body-served
//! iterator judgements (a `Cloned` step over a counted
//! element meets an address-only pointer in the served
//! bodies), measured on the base this lane branched
//! from, so they are not pinned there.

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
        "sparagmos-driver-cloneagg-{tag}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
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

/// Run `src` in the default configuration and require
/// the exact exit code and stream contents; `stderr`
/// names the guest file with the placeholder `{path}`.
fn assert_default(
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
}

/// A guest the driver refuses (exit code 2) with
/// `fragment` in its report.
fn assert_stop(tag: &str, out: &Output, fragment: &str) {
    assert_eq!(
        out.status.code(),
        Some(2),
        "guest {tag} should stop: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(fragment),
        "guest {tag} stop should name {fragment:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A struct with an `Arc` field, cloned through the
/// modelled `Cloned` adapter: the clone must acquire
/// the `Arc`, so dropping the source leaves the
/// clone's pointee alive, and dropping the clone
/// afterwards releases it exactly once.
#[test]
fn cloned_struct_with_arc_field() {
    assert_default(
        "cloned-arc-field",
        r#"use std::sync::Arc;

#[derive(Clone)]
struct Holder {
    shared: Arc<String>,
    n: u32,
}

fn main() {
    let items = vec![Holder {
        shared: Arc::new(String::from("shared-config")),
        n: 7,
    }];
    let cloned: Vec<Holder> = items.iter().cloned().collect();
    drop(items);
    println!("{} {}", cloned[0].n, cloned[0].shared);
    drop(cloned);
    println!("done");
}
"#,
        0,
        "7 shared-config\ndone\n",
        "",
    );
}

/// The same discipline one level down: a struct whose
/// field is a struct holding an `Rc`. The typed
/// aggregate clone recurses with each field's own tag,
/// so the inner counted handle moves its count too.
#[test]
fn cloned_struct_with_nested_rc_field() {
    assert_default(
        "cloned-nested-rc",
        r#"use std::rc::Rc;

#[derive(Clone)]
struct Inner {
    shared: Rc<Vec<u32>>,
}

#[derive(Clone)]
struct Outer {
    inner: Inner,
    tag: u32,
}

fn main() {
    let items = vec![Outer {
        inner: Inner {
            shared: Rc::new(vec![1, 2, 3, 4]),
        },
        tag: 9,
    }];
    let cloned: Vec<Outer> = items.iter().cloned().collect();
    drop(items);
    let sum: u32 = cloned[0].inner.shared.iter().sum();
    println!("{} {}", cloned[0].tag, sum);
    drop(cloned);
    println!("done");
}
"#,
        0,
        "9 10\ndone\n",
        "",
    );
}

/// A boxed field re-boxes under the modelled clone:
/// writing through the clone's box leaves the source's
/// pointee untouched, and the two boxes free distinct
/// storage.
#[test]
fn cloned_struct_with_box_field() {
    assert_default(
        "cloned-box-field",
        r#"#[derive(Clone)]
struct Boxed {
    v: Box<u32>,
}

fn main() {
    let items = vec![Boxed { v: Box::new(41) }];
    let mut cloned: Vec<Boxed> = items.iter().cloned().collect();
    *cloned[0].v += 1;
    println!("{} {}", items[0].v, cloned[0].v);
    drop(items);
    drop(cloned);
    println!("done");
}
"#,
        0,
        "41 42\ndone\n",
        "",
    );
}

/// The control: two handles minted from one raw
/// pointer over a single count -- the genuinely
/// dangling shape, built by hand rather than by a
/// clone. Dropping the first handle frees the
/// allocation, and the dereference through the second
/// still stops. The fix moves counts at clone time;
/// it does not soften the freed-dereference judgement.
#[test]
fn dangling_deref_still_stops() {
    let dir = temp_dir("dangling-deref");
    let guest = fixture(
        &dir,
        "guest.rs",
        r#"use std::rc::Rc;

fn main() {
    let raw = Rc::into_raw(Rc::new(41u32));
    unsafe {
        let a = Rc::from_raw(raw);
        let b = Rc::from_raw(raw);
        drop(a);
        println!("{}", *b);
    }
}
"#,
    );
    let out = run_driver(&guest, &[], &[]);
    assert_stop("dangling-deref", &out, "into freed allocation");
}
