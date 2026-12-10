//! The single-`Vec`-instance raw-pointer write shapes
//! behind the `CloneClone` census record (phase 2,
//! Issue #1163, census family (b)-2): the `Box` clone
//! body's `clone_to_uninit` composition writes the
//! pointee's clone through a raw pointer into a fresh
//! `new_uninit` box, and on the base that write -- and
//! the same write shape through any helper -- stored a
//! self-referential `Vec` (buffer = the box block
//! itself, length and capacity 2 for a `Vec`, 1 for a
//! `String`) whenever the guest demanded a single
//! `Vec` clone instance, while one more distinct
//! `Vec<T>` demand anywhere made the identical guest
//! exact. The root was the demote seed of a projected
//! write in `write_resolved_typed`: the fiction a
//! projected write patches was seeded by a lenient
//! load at the write's own root type -- the type at
//! the projection's end, past the pointer's baked-in
//! slot and wrapper steps -- whenever the bare ADT
//! name resolved to a single sized instance, and the
//! write then navigated the pointee-shaped hole by
//! the block's slot projection. The write's root type
//! now seeds the fiction only when the projection
//! walks the type's own declared structure (the
//! storage-offset walk); otherwise the seed is the
//! block's own record or the uninitialised hole the
//! projected write grows along the projection.
//!
//! The MIR halves below pin the cured shapes with the
//! `Clone::clone` claim experimentally lifted during
//! the measurement and modelled in the shipped
//! configuration (the claim stays for the hashbrown
//! table-clone blocker recorded in
//! `builtins/lookup.rs`); the box-clone guests are
//! native-exact in both configurations as shipped.
//! The raw-pointer guests also pin, as it stands, the
//! default configuration's own remainder of the same
//! shape: through the modelled box's held form the
//! readback still answers length 1, capacity 1 with
//! the buffer at the box block itself, pristine-
//! identical with and without this lane's judgement
//! (its seed comes through a different branch), while
//! the direct `ptr::read` of the same storage is
//! exact in both configurations.
//!
//! The last guest pins the shipped surface of the
//! consumption remainder the census record carried:
//! with the claim experimentally lifted, a
//! body-served `Vec<String>` clone's product read
//! an element back with the wrong length (iteration
//! summed 4 of 5), its `Debug` list walk stopped on
//! a transmute, and a later print panicked in the
//! print machinery -- while the un-cloned source was
//! native-exact in every consumption, for push-built
//! and `vec!`-built sources alike. That remainder
//! is cured (the string-position wrapper entry; see
//! `driver_clonevec_consume.rs` and the lookup
//! record). As shipped the claim is modelled and
//! the guest is native-exact in both
//! configurations.
//!
//! Every expectation below is the native compiler's
//! own output for the same guest unless a paragraph
//! above says otherwise. The MIR sysroot is a host
//! artifact, not a repo one: the tests locate it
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
        "sparagmos-driver-singleinst-{}-{tag}",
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
/// exact exit code and stream contents.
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

/// The write shape itself, with no clone anywhere:
/// a `Vec<u8>` written through `ptr::write` into a
/// fresh `new_uninit` box, once from a plain helper
/// and once from a generic one, in a guest demanding
/// a single `Vec` instance family. Native-exact
/// under the MIR sysroot with this lane's judgement;
/// on the base both halves read back length 2,
/// capacity 2 (the self-referential product). The
/// default configuration pins its own remainder as
/// it stands (length 1, capacity 1 through both
/// helpers), pristine-identical with and without
/// the judgement.
#[test]
fn ptr_write_through_helper_single_vec() {
    let src = r#"fn write_vec(val: Vec<u8>, dst: *mut Vec<u8>) {
    unsafe { std::ptr::write(dst, val) }
}
fn write_gen<T>(val: T, dst: *mut T) {
    unsafe { std::ptr::write(dst, val) }
}
fn main() {
    let mut ub = Box::new_uninit();
    write_vec(vec![10u8, 20, 30, 40], ub.as_mut_ptr());
    let b = unsafe { ub.assume_init() };
    println!("nongeneric cap={} len={}", b.capacity(), b.len());
    std::mem::forget(b);
    let mut ub2 = Box::new_uninit();
    write_gen(vec![10u8, 20, 30, 40], ub2.as_mut_ptr());
    let b2 = unsafe { ub2.assume_init() };
    println!("generic cap={} len={}", b2.capacity(), b2.len());
    std::mem::forget(b2);
}
"#;
    let dir = temp_dir("ptr-write-helper");
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_run(
        "ptr-write-helper/default",
        &out,
        0,
        "nongeneric cap=1 len=1\n\
         generic cap=1 len=1\n",
        "",
    );
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_run(
        "ptr-write-helper/mir",
        &out,
        0,
        "nongeneric cap=4 len=4\n\
         generic cap=4 len=4\n",
        "",
    );
}

/// The same storage read two ways after the helper
/// write: through the box (the deref read that
/// consulted the corrupted fiction) and through a
/// direct `ptr::read` (which always read the stored
/// bytes exactly). Under the MIR sysroot both agree
/// with the native output; the default configuration
/// pins its remainder on the box read only.
#[test]
fn ptr_write_box_readback() {
    let src = r#"fn write_vec(val: Vec<u8>, dst: *mut Vec<u8>) {
    unsafe { std::ptr::write(dst, val) }
}
fn main() {
    let mut ub = Box::new_uninit();
    let dst = ub.as_mut_ptr();
    write_vec(vec![10u8, 20, 30, 40], dst);
    let b = unsafe { ub.assume_init() };
    println!("via-box cap={} len={}", b.capacity(), b.len());
    std::mem::forget(b);
    let via_ptr: Vec<u8> = unsafe { std::ptr::read(dst) };
    println!("via-ptr cap={} len={}", via_ptr.capacity(), via_ptr.len());
    std::mem::forget(via_ptr);
}
"#;
    let dir = temp_dir("ptr-write-readback");
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_run(
        "ptr-write-readback/default",
        &out,
        0,
        "via-box cap=1 len=1\n\
         via-ptr cap=4 len=4\n",
        "",
    );
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_run(
        "ptr-write-readback/mir",
        &out,
        0,
        "via-box cap=4 len=4\n\
         via-ptr cap=4 len=4\n",
        "",
    );
}

/// The `clone_to_uninit` product itself: a boxed
/// `Vec<u8>` clone in a guest with no other `Vec`
/// clone demand. Native-exact in both
/// configurations as shipped (the claim modelled);
/// with the claim experimentally lifted the MIR
/// half corrupted to length 2, capacity 2 on the
/// base and is native-exact with this lane's
/// judgement.
#[test]
fn box_clone_single_vec() {
    assert_both(
        "box-clone-vec",
        r#"fn main() {
    let b = Box::new(vec![10u8, 20, 30, 40]);
    let c = b.clone();
    println!("len {} cap {} val {:?}", c.len(), c.capacity(), c);
}
"#,
        0,
        "len 4 cap 4 val [10, 20, 30, 40]\n",
        "",
    );
}

/// A boxed struct pointee whose `String` field read
/// back uninitialised through the body-served clone
/// on the base (the guest panicked in the print
/// machinery); native-exact in both configurations
/// as shipped, and body-exact under the MIR sysroot
/// with this lane's judgement when the claim is
/// lifted.
#[test]
fn box_clone_single_struct() {
    assert_both(
        "box-clone-struct",
        r#"#[derive(Clone, Debug)]
struct Holder {
    name: String,
    nums: Vec<u8>,
    tag: u32,
}
fn main() {
    let b = Box::new(Holder {
        name: String::from("boxed"),
        nums: vec![7u8, 8, 9],
        tag: 42,
    });
    let c = b.clone();
    println!("name {} len {} nums {:?} tag {}", c.name, c.name.len(), c.nums, c.tag);
}
"#,
        0,
        "name boxed len 5 nums [7, 8, 9] tag 42\n",
        "",
    );
}

/// The shipped surface of the consumption
/// remainder recorded with the `CloneClone` claim
/// in `builtins/lookup.rs`: a `Vec<String>` clone
/// consumed by `Debug` and by iteration. Native-
/// exact in both configurations as shipped (the
/// claim modelled). With the claim experimentally
/// lifted the body-served product once read an
/// element back with the wrong length (the
/// iteration below summed 4 of 5), the `Debug`
/// walk stopped on a transmute, and a later print
/// panicked in the print machinery -- the
/// string-position materialisation's denomination
/// of a `MaybeUninit`-wrapped element, cured by
/// the wrapper entry in `find_string_position`
/// (see `driver_clonevec_consume.rs`), independent
/// of this lane's seed judgement (A/B identical
/// with it reverted).
#[test]
fn vec_string_clone_consumption() {
    assert_both(
        "vec-string-clone",
        r#"fn main() {
    let v = vec![String::from("aa"), String::from("bbb")];
    let c = v.clone();
    println!("debug {:?}", c);
    let mut n = 0;
    for s in &c {
        n += s.len();
    }
    println!("total {}", n);
}
"#,
        0,
        "debug [\"aa\", \"bbb\"]\n\
         total 5\n",
        "",
    );
}
