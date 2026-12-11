//! The `CloneClone` claim's last remainder, (e1),
//! pinned at its measured boundary. With the claim
//! experimentally lifted, the body-built product of
//! `Vec<(Vec<u8>, u32, bool)>::clone` is exact under
//! index-rooted and local-rooted consumption, but
//! consumption through the outer iterator's yielded
//! element reference stops: the cloned buffer's held
//! fiction diverges from the storage the body built
//! (element 0's stored form collapses the tuple
//! layer and its inner header names the interned
//! source element allocation, while the clone body's
//! own fresh buffer stands orphaned), the header
//! read through the yielded reference misprices on
//! that fiction, and the shaped load over the chain
//! stops in `header_element_bits` on the transmute
//! shape judgement -- the full record is on
//! `mir_std_deref_convert_kind` in
//! `builtins/lookup`. The modelled clone serves no
//! call in these guests; every clone call runs its
//! collected body once the claim is lifted, so the
//! guests below are the guards a lift must keep
//! green: with the claim registered (the state this
//! battery runs in) the model serves the calls and
//! every guest is native-identical in both
//! configurations, and an uncured lift turns the
//! iterator-consumption and capacity guests red
//! under the MIR configuration. The
//! `slice::to_vec`-built inner product, consumed
//! through the same iterator, is exact even with
//! the claim lifted, and pins the boundary from the
//! other side.
//!
//! The MIR sysroot is a host artifact, not a repo
//! one: the tests locate it through
//! `SPARAGMOS_MIR_SYSROOT`, falling back to
//! `~/sysroot-mir-1.100.0-rel`, and skip when it is
//! absent (CI has none, and its behaviour must stay
//! the default one). The default-configuration
//! tests need no sysroot and always run.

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
        "sparagmos-driver-clonedbg-{}-{tag}",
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

/// Run `src` in the default configuration and require
/// the exact exit code and stream contents.
fn assert_default_run(tag: &str, src: &str, code: i32, stdout: &str, stderr: &str) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_run(tag, &out, code, stdout, stderr);
}

/// Run `src` under the MIR sysroot and require the exact
/// exit code and stream contents. Skips (returns) when
/// the host has no MIR sysroot.
fn assert_mir_run(tag: &str, src: &str, code: i32, stdout: &str, stderr: &str) {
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
    assert_run(tag, &out, code, stdout, stderr);
}

fn assert_both(tag: &str, src: &str, stdout: &str) {
    assert_default_run(tag, src, 0, stdout, "");
    assert_mir_run(tag, src, 0, stdout, "");
}

/// The (e1) product's source shape, shared by the
/// guests below.
const CLONE_PRELUDE: &str = r#"fn build() -> Vec<(Vec<u8>, u32, bool)> {
    vec![(vec![1, 2, 3], 7, true), (vec![4, 5], 8, false)]
}
"#;

/// The (e1) product consumed by index: exact in both
/// configurations. The index-rooted reading decodes
/// the body-built storage directly, so this guest
/// also stays exact with the claim lifted; it pins
/// that the (e1) split is specific to the
/// iterator-yielded reference's chain.
#[test]
fn cloned_product_index_consumption() {
    let src = format!(
        r#"{CLONE_PRELUDE}fn main() {{
    let c = build();
    let c2 = c.clone();
    println!("len={{}}", c2.len());
    println!("e0: {{:?}} {{}} {{}}", c2[0].0, c2[0].1, c2[0].2);
    println!("e1: {{:?}} {{}} {{}}", c2[1].0, c2[1].1, c2[1].2);
}}
"#
    );
    assert_both(
        "clonedbg-index",
        &src,
        "len=2\ne0: [1, 2, 3] 7 true\ne1: [4, 5] 8 false\n",
    );
}

/// The (e1) guest itself: the product consumed
/// through the outer iterator, formatting the inner
/// vector through the yielded element reference.
/// Native-identical with the claim registered; with
/// the claim lifted and (e1) uncured, the MIR half
/// stops after printing the first element's opening
/// bracket, so this pin is the guard on the lift.
#[test]
fn cloned_product_iterator_debug_consumption() {
    let src = format!(
        r#"{CLONE_PRELUDE}fn main() {{
    let c = build();
    let c2 = c.clone();
    for (v, n, b) in &c2 {{
        println!("c: {{:?}} {{}} {{}}", v, n, b);
    }}
}}
"#
    );
    assert_both(
        "clonedbg-iter-debug",
        &src,
        "c: [1, 2, 3] 7 true\nc: [4, 5] 8 false\n",
    );
}

/// The same consumption with no formatting at all:
/// plain iteration over the inner vector through
/// the yielded reference. The (e1) stop is not
/// `Debug`-specific -- with the claim lifted this
/// guest's MIR half stops the same way -- so the
/// pin guards the lift on the plain-iteration
/// surface too.
#[test]
fn cloned_product_iterator_plain_consumption() {
    let src = format!(
        r#"{CLONE_PRELUDE}fn main() {{
    let c = build();
    let c2 = c.clone();
    for (v, n, b) in &c2 {{
        let mut s = 0u32;
        for x in v {{
            s += *x as u32;
        }}
        println!("sum={{}} {{}} {{}}", s, n, b);
    }}
}}
"#
    );
    assert_both(
        "clonedbg-iter-plain",
        &src,
        "sum=6 7 true\nsum=9 8 false\n",
    );
}

/// The header read through the two routes: the
/// capacity the index route and the
/// iterator-yielded reference each report for the
/// cloned inner vector. Both name the same buffer
/// and the same capacity with the claim registered;
/// with the claim lifted the yielded reference's
/// header read misprices on the buffer's held
/// fiction (it reports the outer container's count,
/// 2, for the true 3), so this pin guards the lift
/// on the header surface.
#[test]
fn cloned_product_capacity_by_route() {
    let src = format!(
        r#"{CLONE_PRELUDE}fn main() {{
    let c = build();
    let c2 = c.clone();
    println!("cap idx={{}}", c2[0].0.capacity());
    for (v, _, _) in &c2 {{
        println!("cap iter={{}}", v.capacity());
        break;
    }}
}}
"#
    );
    assert_both("clonedbg-capacity", &src, "cap idx=3\ncap iter=3\n");
}

/// The boundary from the other side: the inner
/// vectors built by `slice::to_vec` and the outer
/// vector then cloned, consumed through the same
/// iterator. This product is exact in both
/// configurations even with the claim lifted --
/// the (e1) stop needs the body-built inner
/// product itself, not the consumption route
/// alone.
#[test]
fn to_vec_product_iterator_consumption() {
    let src = r#"fn main() {
    let a: &[u8] = &[1, 2, 3];
    let b: &[u8] = &[4, 5];
    let c: Vec<(Vec<u8>, u32, bool)> =
        vec![(a.to_vec(), 7, true), (b.to_vec(), 8, false)];
    let c2 = c.clone();
    for (v, n, b) in &c2 {
        println!("c: {:?} {} {}", v, n, b);
    }
}
"#;
    assert_both(
        "clonedbg-to-vec",
        src,
        "c: [1, 2, 3] 7 true\nc: [4, 5] 8 false\n",
    );
}
