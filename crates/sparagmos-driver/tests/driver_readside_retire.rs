//! Read-side projections over storage-less fat
//! pointers: the place walk's rescue for an index
//! step over a storage-less sequence -- a fat
//! pointer whose base is the dangling address a
//! zero-sized element layout denotes -- already
//! answered the element type's single value when
//! the projector's delegation onto the base
//! reference stopped on a type mismatch, but the
//! spare-capacity element type is `MaybeUninit<T>`,
//! a union, which the strict single-value
//! fabrication refuses. The rescue now also answers
//! a union element type's unwritten form (the
//! union's uninit form, as `storage_less_zst_deref`
//! fabricates for a union pointee), so the spare
//! slot the step denotes is the slot a producer
//! goes on to write.
//!
//! A `Vec` of zero-sized elements never allocates:
//! its buffer pointer is the dangling address and
//! its spare capacity is unbounded. Body-served
//! producers that write the spare slots one by one
//! -- the `ConvertVec::to_vec` body behind a slice
//! `to_vec` (the `ToOwned` route is retired, so the
//! body runs with the `Clone` claim still
//! registered) and the body route of the `Clone`
//! shim itself -- project the spare-capacity slice
//! over that fat pointer, and the walk's index step
//! onto a spare slot stopped on the delegation
//! ("type mismatch in index projection on
//! `_43.*[_13]`: expected array, byte or string
//! value, found reference"). The guests below pin
//! the cure, in the MIR configuration against the
//! exact native output, with the default
//! configuration held to the same output. The
//! `Clone` claim itself stays registered: its last
//! remainder is the consumption-side transmute stop
//! the `driver_elem_copy_denom` guest records, a
//! different ground, so no kind retires here. The
//! sibling stop a user-code `as_ptr` /
//! `wrapping_byte_add` over a `Vec<()>` meets in
//! the slice element reading is likewise not cured
//! here -- its measured cure sites each regress
//! the drop fabrication over elided sequences, as
//! the `CloneClone` record in `builtins/lookup`
//! sets out -- and stays pinned at its split in
//! `driver_zstform_retire`.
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
        "sparagmos-driver-readside-{}-{tag}",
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

/// The drop-counter prelude the drop tests share.
const DROP_PRELUDE: &str = r#"use std::sync::atomic::{AtomicUsize, Ordering};
static DROPS: AtomicUsize = AtomicUsize::new(0);
#[derive(Clone)]
struct Z;
impl Drop for Z {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::SeqCst);
    }
}
fn drops() -> usize {
    DROPS.load(Ordering::SeqCst)
}
"#;

/// A slice `to_vec` over a zero-sized element type:
/// the retired `ToOwned` route runs the
/// `ConvertVec::to_vec` body, which writes the
/// clone's elements into the spare capacity of a
/// buffer that never allocated -- the exact bulk
/// copy index projection the `Clone` record kept
/// as (e2). The production, the consumption and
/// the drop counts are native-identical.
#[test]
fn zst_slice_to_vec_production() {
    let src = format!(
        r#"{DROP_PRELUDE}fn main() {{
    let v: Vec<Z> = vec![Z, Z, Z, Z];
    let s: &[Z] = &v[..];
    let c = s.to_vec();
    println!("to_vec len={{}} index={{}} iter={{}}", c.len(), (&c[..]).len(), c.iter().count());
    drop(c);
    println!("drops={{}}", drops());
    drop(v);
    println!("final drops={{}}", drops());
    let u: &[()] = &[(), (), ()];
    let w = u.to_vec();
    println!("unit to_vec len={{}}", w.len());
}}
"#
    );
    assert_both(
        "readside-to-vec",
        &src,
        "to_vec len=4 index=4 iter=4\ndrops=4\nfinal drops=8\nunit to_vec len=3\n",
    );
}

/// The same spare-capacity slot writes in user
/// code: indexing the spare-capacity slice of a
/// never-allocated vector and writing the slots
/// directly, then adopting them with `set_len`.
#[test]
fn zst_spare_capacity_slot_writes() {
    let src = format!(
        r#"{DROP_PRELUDE}fn main() {{
    let mut v: Vec<Z> = Vec::with_capacity(4);
    let slots = v.spare_capacity_mut();
    slots[0].write(Z);
    slots[1].write(Z);
    unsafe {{ v.set_len(2); }}
    println!("len={{}}", v.len());
    drop(v);
    println!("drops={{}}", drops());
}}
"#
    );
    assert_both("readside-spare", &src, "len=2\ndrops=2\n");
}

/// The spare slots written in user code, adopted
/// with `set_len` and consumed: the iteration over
/// the adopted elements and the drop counts are
/// native-identical.
#[test]
fn zst_spare_capacity_adopt_and_drop() {
    let src = format!(
        r#"{DROP_PRELUDE}fn main() {{
    let mut v: Vec<Z> = Vec::with_capacity(4);
    let slots = v.spare_capacity_mut();
    slots[0].write(Z);
    slots[1].write(Z);
    slots[2].write(Z);
    unsafe {{ v.set_len(3); }}
    println!("len={{}} iter={{}}", v.len(), v.iter().count());
    drop(v);
    println!("drops={{}}", drops());
}}
"#
    );
    assert_both(
        "readside-spare-adopt",
        &src,
        "len=3 iter=3\ndrops=3\n",
    );
}
