//! The ZST end-pointer formation retirement under
//! the MIR sysroot (phase 2, Issue #1163): the
//! `vec::IntoIter` constructor, step, back-step,
//! hint and exact-size length kinds retire
//! (`IntoIter`, `IteratorNext`, `IteratorNextBack`,
//! `IteratorSizeHint`, `IteratorLen`; see
//! `mir_std_iter_kind` in `sparagmos-interp`), on
//! the formation judgement that carries a byte
//! displacement over a storage-less sequence
//! instead of absorbing it into the sequence's
//! element index.
//!
//! Over a zero-sized element type, std's own
//! `vec::IntoIter` encoding carries the remaining
//! count in the end pointer's ADDRESS: the
//! constructor forms the end by a
//! `wrapping_byte_add` over the dangling buffer
//! pointer, `next` steps it back one byte at a
//! time, and `size_hint` recovers the count by
//! subtracting the pointers' addresses. The
//! modelled state forms spelled that position as
//! an element index over the zero-sized root,
//! whose address the address model prices at the
//! root's base, so the real bodies read an empty
//! range (hint (0, Some(0)), next None over
//! `vec![(); 4]`, while `count`, driving a
//! different body path, answered exactly). The
//! formation now judges the value form of a
//! zero-sized root -- a fat value on a dangling
//! base with nonzero length, whose elements
//! occupy no storage -- and carries the
//! displacement as a byte offset on the position
//! (see the `RefTarget::Value` arm of
//! `offset_target` in `interp/address.rs`); the
//! pricing paths already honour a byte
//! displacement over such a root, so the real
//! bodies run native-identical. The battery pins
//! the retired surface in both configurations at
//! the native output: the ZST step / back-step /
//! hint / len / count / collect / nth matrix and
//! the sized direct-`next` shape the same
//! retirement cures (the modelled step's
//! real-layout arm declined address-based
//! pointers, and its fallback arm stopped on the
//! six-field state the real constructor builds).
//!
//! Staying behind, with their measured stops:
//!
//! - The drop of a body-built `vec::IntoIter`
//!   whose element type carries drop glue: the
//!   modelled drop plan for the iterator state
//!   declines the real constructor's ADT state
//!   ("type mismatch in drop glue: expected a vec
//!   IntoIter state, found ADT value"). The stop
//!   is pre-existing on the base (the
//!   `driver_iter2_retire` battery pins the same
//!   split for its collect-built guest) and is
//!   identical with the formation reverted; the
//!   step surface above is unaffected. Pinned at
//!   the measured split.
//! - A user-code `as_ptr` / `wrapping_byte_add`
//!   over a `Vec<()>`: the formation itself now
//!   succeeds under the MIR sysroot, but a later
//!   pointer-metadata read projects the fat
//!   value's element position through the place
//!   projector, whose fat arm delegates the index
//!   step onto the storage-less base reference
//!   and stops ("type mismatch in index
//!   projection on constant aggregate: expected
//!   array, byte or string value, found
//!   reference"). That read-side delegation is
//!   the same remainder the `CloneClone` record
//!   keeps as (e2) -- the bulk copy's element
//!   step in the body-served clone of a
//!   zero-sized-element `Vec` stops on it,
//!   unchanged by this lane's formation
//!   judgement -- so `CloneClone` stays claimed
//!   on (e1) and (e2). Pinned at the measured
//!   split.
//!
//! Every expectation below is the native
//! compiler's own output for the same guest
//! unless a limit above says otherwise. The MIR
//! sysroot is a host artifact, not a repo one:
//! the tests locate it through
//! `SPARAGMOS_MIR_SYSROOT`, falling back to
//! `~/sysroot-mir-1.100.0-rel`, and skip when it
//! is absent (CI has none, and its behaviour
//! must stay the default one). The
//! default-configuration tests need no sysroot
//! and always run.

#![cfg(unix)]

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
        "sparagmos-driver-zstform-{}-{tag}",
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

/// One configuration's expected outcome for a guest
/// whose behaviour splits by configuration.
enum Expect {
    /// Exit code, exact stdout, exact stderr.
    Exact(i32, &'static str, &'static str),
    /// A runtime stop after printing `stdout`:
    /// exit code 2 and a stderr naming `needle`.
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
                "guest {tag} printed the wrong stdout"
            );
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains(needle),
                "guest {tag} stderr lacks {needle:?}: {stderr}"
            );
        }
    }
}

fn write_guest(tag: &str, src: &str) -> (PathBuf, PathBuf) {
    let dir = temp_dir(tag);
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let guest = dir.join("guest.rs");
    std::fs::File::create(&guest)
        .unwrap()
        .write_all(src.as_bytes())
        .unwrap();
    (guest, work)
}

/// Write `src` as the guest in a fresh work directory
/// and require the exact exit code and stream
/// contents in both configurations.
fn assert_both(tag: &str, src: &str, code: i32, stdout: &'static str, stderr: &'static str) {
    assert_split(
        tag,
        src,
        &Expect::Exact(code, stdout, stderr),
        &Expect::Exact(code, stdout, stderr),
    );
}

/// Run `src` in both configurations and require a
/// per-configuration outcome.
fn assert_split(tag: &str, src: &str, default: &Expect, mir: &Expect) {
    let (guest, work) = write_guest(tag, src);
    let out = run_driver(&guest, &work, &[]);
    assert_expect(&format!("{tag}/default"), &out, default);
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_driver(
        &guest,
        &work,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
    );
    assert_expect(&format!("{tag}/mir"), &out, mir);
}

#[test]
fn zst_into_iter_hint_minimal() {
    assert_both(
        "zst-minimal",
        r#"fn main() {
    let v = vec![(), (), (), ()];
    let it = v.into_iter();
    println!("hint {:?} len {}", it.size_hint(), it.len());
}
"#,
        0,
        "hint (4, Some(4)) len 4\n",
        "",
    );
}

#[test]
fn zst_into_iter_matrix() {
    assert_both(
        "zst-matrix",
        r#"fn main() {
    let v = vec![(), (), (), ()];
    let mut it = v.into_iter();
    println!("hint {:?} len {}", it.size_hint(), it.len());
    println!("next {:?}", it.next());
    println!("back {:?}", it.next_back());
    println!("left {}", it.len());
    println!("count {}", vec![(), ()].into_iter().count());
    println!("collect-len {}", vec![(), (), ()].into_iter().collect::<Vec<_>>().len());
    println!("nth {:?}", vec![(), (), ()].into_iter().nth(1));
    let mut it2 = vec![1u8, 2, 3].into_iter();
    println!("sized-next {:?} sized-hint {:?}", it2.next(), it2.size_hint());
}
"#,
        0,
        "hint (4, Some(4)) len 4\nnext Some(())\nback Some(())\nleft 2\ncount 2\ncollect-len 3\nnth Some(())\nsized-next Some(1) sized-hint (2, Some(2))\n",
        "",
    );
}

#[test]
fn sized_into_iter_direct_next() {
    assert_both(
        "sized-next",
        r#"fn main() {
    let mut it2 = vec![1u8, 2, 3].into_iter();
    println!("sized-next {:?} sized-hint {:?}", it2.next(), it2.size_hint());
}
"#,
        0,
        "sized-next Some(1) sized-hint (2, Some(2))\n",
        "",
    );
}

#[test]
fn zst_into_iter_drop_remainder() {
    assert_split(
        "zst-drop-glue",
        r#"use std::sync::atomic::{AtomicUsize, Ordering};
static DROPS: AtomicUsize = AtomicUsize::new(0);
struct Z;
impl Drop for Z { fn drop(&mut self) { DROPS.fetch_add(1, Ordering::SeqCst); } }
fn main() {
    let v: Vec<Z> = vec![Z, Z, Z, Z];
    let mut it = v.into_iter();
    println!("hint {:?} len {}", it.size_hint(), it.len());
    let a = it.next();
    println!("next-is-some {} left {}", a.is_some(), it.len());
    drop(a);
    let b = it.next_back();
    println!("back-is-some {} left {}", b.is_some(), it.len());
    drop(b);
    println!("rest-count {}", it.count());
    println!("drops {}", DROPS.load(Ordering::SeqCst));
    let v2: Vec<Z> = vec![Z, Z, Z];
    println!("collected {}", v2.into_iter().collect::<Vec<_>>().len());
    println!("drops2 {}", DROPS.load(Ordering::SeqCst));
}
"#,
        &Expect::Exact(
            0,
            "hint (4, Some(4)) len 4\nnext-is-some true left 3\nback-is-some true left 2\nrest-count 2\ndrops 4\ncollected 3\ndrops2 7\n",
            "",
        ),
        &Expect::StopAfter(
            "hint (4, Some(4)) len 4\nnext-is-some true left 3\nback-is-some true left 2\n",
            "type mismatch in drop glue: expected a vec IntoIter state, found ADT value",
        ),
    );
}

#[test]
fn zst_as_ptr_byte_add_remainder() {
    assert_split(
        "zst-as-ptr",
        r#"fn main() {
    let v: Vec<()> = vec![(), (), (), ()];
    let ptr = v.as_ptr();
    let end = unsafe { ptr.wrapping_byte_add(4) };
    println!("formed");
    std::mem::forget(end);
    std::mem::forget(v);
}
"#,
        &Expect::Exact(0, "formed\n", ""),
        &Expect::StopAfter(
            "",
            "type mismatch in index projection on constant aggregate: expected array, byte or string value, found reference",
        ),
    );
}
