//! The bulk-copy destination denomination family
//! (phase 2, Issue #1163): the counted handles'
//! `From` / `Into` conversion bodies fill the
//! handle inner's value field with one bulk copy
//! (`ptr::copy_nonoverlapping`), and the copy
//! machinery's denomination of that destination is
//! what this family's work prices. Three
//! judgements in `exec_copy_nonoverlapping` close
//! the two measured blockers in the conversion
//! bodies:
//!
//! - The byte path's one-slot tree write presumes a
//!   whole-value position. `Rc::from(Vec<T>)`'s
//!   copy destination is the inner's slice field,
//!   whose pointer the projection spells with the
//!   field's first element; the write stored the
//!   whole source sequence AS that element, so the
//!   field's length priced as one. A destination
//!   projection ending in an element step (an
//!   index, a subslice, a byte displacement, the
//!   vector length) now routes the copy to the
//!   element path, whose sequence writes
//!   denominate the base by its elements.
//! - A bare-scalar source base under a byte copy
//!   (sized `Rc::from(Box<T>)`: `from_box_in` reads
//!   the pointee whole, denominated in its own
//!   wider element) carries no width in the value,
//!   so the snapshot's single-element judgement
//!   priced it as one element of the copy's type
//!   and read the following elements out of the
//!   source position's own denomination, off its
//!   end (an uninitialised read of the box's
//!   allocation). When the byte path denominated
//!   the copy exactly but no branch there consumed
//!   it, the snapshot now denominates from that
//!   byte image.
//! - A snapshot of one whole value followed by
//!   uninitialised units, at a destination holding
//!   no live content in a whole-value position, is
//!   a whole-value move (the pointer-bearing
//!   products: a boxed `String` byte-copied into
//!   the inner's value field), and is stored as it
//!   stands instead of as element zero plus
//!   uninitialised bytes.
//!
//! `FromFrom` / `IntoInto` stay claimed (see
//! `mir_std_deref_convert_kind` in
//! `sparagmos-interp`). With the claims
//! experimentally lifted on these judgements, the
//! construction surface -- vector, box, slice,
//! `str`, `String` and array sources for `Rc` /
//! `Arc`, the `Into` twins, clone counts and drop
//! glue -- runs native-identical under the bodies.
//! The lift also exposes the next family over, the
//! consumption of body-built counted-handle
//! products: seventeen compositions pinned in the
//! neighbouring batteries stop on body-built
//! `Rc<str>` / `Arc<str>` products (the
//! downgrade / upgrade walk's read through a
//! pointer displaced -16 bytes from a value
//! boundary, `to_string`, comparisons, `get_mut`,
//! struct-field storage, the boxed enum cast
//! surface), identically with the claims lifted on
//! the base before this family's work, so the
//! kinds retire when that family closes, not
//! before.
//!
//! The pins below hold what is exact today: the
//! box and reference sources in both
//! configurations (the model's service in the MIR
//! configuration, the bodies' construction
//! measured exact in the lift experiment), the
//! vector sources and the `Into` twins in the
//! default configuration (their MIR remainders --
//! the model's product consumed by the bodies --
//! are pinned in `driver_nested_handle.rs`), and
//! the manual byte-copy replica that prices the
//! second judgement directly in both
//! configurations.
//!
//! Every expectation below is the native compiler's
//! own output for the same guest (exit code, stdout,
//! and the panic report on stderr) unless a limit
//! above says otherwise. The MIR sysroot is a host
//! artifact, not a repo one: the tests locate it
//! through `SPARAGMOS_MIR_SYSROOT`, falling back to
//! `~/sysroot-mir-1.100.0-rel`, and skip when it is
//! absent (CI has none, and its behaviour must stay
//! the default one). The default-configuration tests
//! need no sysroot and always run.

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
        "sparagmos-driver-bulkcopy-{}-{tag}",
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

/// Require the exact exit code and stream contents
/// in both configurations.
fn assert_both(tag: &str, src: &str, code: i32, stdout: &str, stderr: &str) {
    let (guest, work) = write_guest(tag, src);
    let out = run_driver(&guest, &work, &[]);
    assert_run(&format!("{tag}/default"), &out, code, stdout, stderr);
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_driver(
        &guest,
        &work,
        &["--mir-sysroot", sysroot.to_str().unwrap()],
    );
    assert_run(&format!("{tag}/mir"), &out, code, stdout, stderr);
}

/// Require the exact exit code and stream contents
/// in the default configuration only.
fn assert_default(tag: &str, src: &str, code: i32, stdout: &str, stderr: &str) {
    let (guest, work) = write_guest(tag, src);
    let out = run_driver(&guest, &work, &[]);
    assert_run(&format!("{tag}/default"), &out, code, stdout, stderr);
}

#[test]
fn vec_sources_default() {
    assert_default(
        "vec-sources",
        r#"use std::rc::Rc;
use std::sync::Arc;

fn main() {
    let rc: Rc<[u8]> = Rc::from(vec![5u8, 6, 7, 8]);
    println!("rc vec len={} first={} last={}", rc.len(), rc[0], rc[3]);
    let arc: Arc<[u8]> = Arc::from(vec![9u8, 10]);
    println!("arc vec len={} first={}", arc.len(), arc[0]);
    let rc32: Rc<[u32]> = Rc::from(vec![100u32, 200, 300]);
    println!("rc32 len={} mid={}", rc32.len(), rc32[1]);
    let rcs: Rc<[String]> = Rc::from(vec![String::from("ab"), String::from("cde")]);
    println!("rcs len={} s0={} s1={}", rcs.len(), rcs[0], rcs[1]);
    let mut sum = 0u32;
    for b in rc.iter() {
        sum += *b as u32;
    }
    println!("sum={} strong={}", sum, Rc::strong_count(&rc));
}
"#,
        0,
        "rc vec len=4 first=5 last=8\n\
         arc vec len=2 first=9\n\
         rc32 len=3 mid=200\n\
         rcs len=2 s0=ab s1=cde\n\
         sum=26 strong=1\n",
        "",
    );
}

#[test]
fn box_sources() {
    assert_both(
        "box-sources",
        r#"use std::rc::Rc;
use std::sync::Arc;

fn main() {
    let rcb: Rc<u32> = Rc::from(Box::new(42u32));
    println!("rc box deref={} strong={}", *rcb, Rc::strong_count(&rcb));
    let arb: Arc<u32> = Arc::from(Box::new(7u32));
    println!("arc box deref={}", *arb);
    let rcbs: Rc<String> = Rc::from(Box::new(String::from("boxed")));
    println!("rc box string={} len={}", rcbs, rcbs.len());
    let rcp: Rc<(u8, u16)> = Rc::from(Box::new((3u8, 1000u16)));
    println!("rc box pair={} {}", rcp.0, rcp.1);
    let rcst: Rc<str> = Rc::from(Box::from("hello"));
    println!("rc boxed str len={} b0={}", rcst.len(), rcst.as_bytes()[0]);
}
"#,
        0,
        "rc box deref=42 strong=1\n\
         arc box deref=7\n\
         rc box string=boxed len=5\n\
         rc box pair=3 1000\n\
         rc boxed str len=5 b0=104\n",
        "",
    );
}

#[test]
fn reference_sources() {
    assert_both(
        "reference-sources",
        r#"use std::rc::Rc;
use std::sync::Arc;

fn main() {
    let r1: Rc<str> = Rc::from("abc");
    println!("rc str len={} chars={} b1={}", r1.len(), r1.chars().count(), r1.as_bytes()[1]);
    let r2: Rc<[u8]> = Rc::from(&[4u8, 5][..]);
    println!("rc slice len={} first={}", r2.len(), r2[0]);
    let r3: Rc<String> = Rc::from(String::from("owned"));
    println!("rc string={} len={}", r3, r3.len());
    let r4: Rc<[u8]> = Rc::from([7u8, 8, 9]);
    println!("rc array len={} last={}", r4.len(), r4[2]);
    let a1: Arc<str> = Arc::from("arcstr");
    println!("arc str len={} chars={}", a1.len(), a1.chars().count());
    let boxed: Rc<[u8]> = Rc::from(Box::from(&[1u8, 2, 3][..]));
    println!("rc boxed slice len={} debug={:?}", boxed.len(), boxed);
}
"#,
        0,
        "rc str len=3 chars=3 b1=98\n\
         rc slice len=2 first=4\n\
         rc string=owned len=5\n\
         rc array len=3 last=9\n\
         arc str len=6 chars=6\n\
         rc boxed slice len=3 debug=[1, 2, 3]\n",
        "",
    );
}

#[test]
fn into_twins_and_counts_default() {
    assert_default(
        "into-twins",
        r#"use std::rc::Rc;
use std::sync::Arc;

fn main() {
    let i1: Rc<[u8]> = vec![11u8, 12].into();
    println!("into vec len={} first={}", i1.len(), i1[0]);
    let i2: Rc<u64> = Box::new(99u64).into();
    println!("into box deref={}", *i2);
    let i3: Arc<[u16]> = vec![21u16, 22, 23].into();
    println!("into arc vec len={} mid={}", i3.len(), i3[1]);
    let base: Rc<[u8]> = Rc::from(vec![1u8, 2]);
    let clone = Rc::clone(&base);
    println!("clone strong={} len={}", Rc::strong_count(&base), clone.len());
    drop(clone);
    println!("after drop strong={}", Rc::strong_count(&base));
}
"#,
        0,
        "into vec len=2 first=11\n\
         into box deref=99\n\
         into arc vec len=3 mid=22\n\
         clone strong=2 len=2\n\
         after drop strong=1\n",
        "",
    );
}

/// The `from_box_in` steps replicated through the
/// public surface: `size_of_val`, the layout, and
/// the byte copy of the pointee into a scalar slot.
/// The copy's source base is the pointee whole,
/// denominated in its own wider element -- the
/// shape the byte-image snapshot judgement prices.
#[test]
fn manual_byte_copy_of_boxed_scalar() {
    assert_both(
        "manual-byte-copy",
        r#"fn main() {
    let src = Box::new(42u32);
    let size = std::mem::size_of_val(&*src);
    println!("size={}", size);
    let layout = std::alloc::Layout::for_value(&*src);
    println!("layout size={} align={}", layout.size(), layout.align());
    let mut dst = 0u32;
    unsafe {
        std::ptr::copy_nonoverlapping(
            (&*src) as *const u32 as *const u8,
            (&mut dst) as *mut u32 as *mut u8,
            size,
        );
    }
    println!("copied dst={}", dst);
    let p = Box::into_raw(src);
    let b2 = unsafe { Box::from_raw(p as *mut std::mem::ManuallyDrop<u32>) };
    drop(b2);
    println!("survived");
}
"#,
        0,
        "size=4\n\
         layout size=4 align=4\n\
         copied dst=42\n\
         survived\n",
        "",
    );
}
