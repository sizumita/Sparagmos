//! Phase 2, pass 101: the `dyn Any` leaf family
//! retires under a MIR sysroot -- `is`,
//! `downcast_ref` / `downcast_mut` and the
//! by-value `downcast` of the `dyn Any` types
//! (`DynAnyIs`, `DynAnyDowncastRef` and
//! `DynAnyDowncast`, see `mir_std_dyn_any_kind`
//! in `sparagmos-interp`'s builtin lookup).
//!
//! The three bodies judge through a virtual
//! `Any::type_id` call on the receiver. Over a
//! body-built receiver that call always
//! resolved: the receiver's vtable is a
//! collected constant naming the concrete
//! `type_id` body. Over a caught panic payload
//! it did not: the payload's `Box<dyn Any + Send>`
//! is fabricated by the modelled panic path (the
//! shim boundary), no unsizing cast in any
//! collected body names its vtable, and the
//! concrete `type_id` body was not in the
//! program, so the dispatch stopped at the
//! virtual call. The driver's dyn demand now
//! names the payload vtables itself (see
//! `payload_trait_refs` in the driver): for
//! every payload type a scanned body can raise
//! -- a `panic_any` / `begin_panic` call's
//! argument type, and the `&str` / `String` pair
//! of the modelled message panics, which a
//! `catch_unwind` call in the body also names --
//! it demands the `Any` vtable's method bodies,
//! and the dispatch over a caught payload
//! resolves exactly as over a body-built
//! receiver. The matrix below is pinned
//! native-identical in both configurations:
//! literal, const-folded-formatted and
//! runtime-formatted message payloads, the
//! assert payload, `panic_any` payloads of
//! primitive, guest and `String` types, the
//! by-value downcast in its match, mismatch and
//! re-downcast shapes, a std body's own payload
//! (`Vec::remove`), a resumed payload, a
//! thread-joined payload, `downcast_mut`, and a
//! payload whose destructor runs when its box
//! drops.
//!
//! Two payload compositions stop under a MIR
//! sysroot, identically with the claims modelled
//! and with them retired (both A/B-verified
//! against the pre-retirement main), for reasons
//! outside this family, and are pinned at their
//! splits below:
//!
//! - dropping a caught `panic_any` payload's
//!   box when the payload type has a recorded
//!   drop glue: the glue calls a destructor body
//!   holding a Drop terminator the conversion
//!   cannot plan (`String` is the measured
//!   shape; an assert payload's box, which has
//!   no recorded glue, drops by shape and
//!   completes, as does a guest payload type's
//!   recorded glue). The default configuration
//!   completes the same guest.
//! - a panic hook's `payload()` downcast: the
//!   hook info the modelled path fabricates
//!   carries the payload as an address-only
//!   pointer in this model, and the dereference
//!   stops before any judgement, modelled or
//!   body-served. The default configuration
//!   completes the same guest.
//!
//! Each test writes a guest program, runs it
//! under the default configuration and under
//! `--mir-sysroot` and checks the exact stdout
//! both runs produce (or the recorded split).
//! The MIR sysroot is a host artifact, not a
//! repo one: the tests locate it through
//! `SPARAGMOS_MIR_SYSROOT`, falling back to
//! `~/sysroot-mir-1.100.0-rel`. The default
//! half always runs; the MIR half runs where a
//! sysroot is built (CI has none, and its
//! behaviour must stay the default one).

#![cfg(unix)]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn driver_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_sparagmos-driver"))
}

/// The MIR sysroot to test against: the
/// `SPARAGMOS_MIR_SYSROOT` environment variable,
/// or the conventional build location when it
/// exists. `None` runs only the default half.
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
        "sparagmos-driver-dynany-{}-{tag}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Run the driver on the guest at `src`.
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

/// Write `src` as the guest in a fresh work
/// directory tagged `tag`, run it in one
/// configuration and return the raw output.
fn run_guest(tag: &str, src: &str, mir: Option<&PathBuf>) -> Output {
    let dir = temp_dir(tag);
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let guest = dir.join("guest.rs");
    std::fs::File::create(&guest)
        .unwrap()
        .write_all(src.as_bytes())
        .unwrap();
    match mir {
        None => run_driver(&guest, &work, &[]),
        Some(sysroot) => run_driver(
            &guest,
            &work,
            &["--mir-sysroot", sysroot.to_str().unwrap()],
        ),
    }
}

/// The guest runs to completion with exactly
/// `expected` on stdout under both the default
/// configuration and a MIR sysroot (when one is
/// available). The guest panics and catches, so
/// its stderr carries the panic report: only
/// its presence is pinned (its text names the
/// guest's own path).
fn assert_both_report(tag: &str, src: &str, expected: &str) {
    for (name, mir) in [("default", None), ("mir", mir_sysroot())] {
        if name == "mir" && mir.is_none() {
            continue;
        }
        let out = run_guest(&format!("{tag}-{name}"), src, mir.as_ref());
        assert_eq!(
            out.status.code(),
            Some(0),
            "guest {tag}/{name} exited wrong: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            expected,
            "guest {tag}/{name} printed the wrong stdout"
        );
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("panicked at"),
            "guest {tag}/{name} stderr lacks the panic report"
        );
    }
}

/// The recorded split of a composition outside
/// this family: the default configuration runs
/// the guest to completion with exactly
/// `expected` on stdout; under a MIR sysroot
/// the run produces exactly `mir_stdout` and
/// then stops with a diagnostic containing
/// `needle`. Both halves describe behaviour
/// that predates the retirement and is
/// unchanged by it.
fn assert_split(
    tag: &str,
    src: &str,
    expected: &str,
    mir_stdout: &str,
    needle: &str,
) {
    let out = run_guest(&format!("{tag}-default"), src, None);
    assert_eq!(
        out.status.code(),
        Some(0),
        "guest {tag}/default exited wrong: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "guest {tag}/default printed the wrong stdout"
    );
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let out = run_guest(&format!("{tag}-mir"), src, Some(&sysroot));
    assert_ne!(
        out.status.code(),
        Some(0),
        "guest {tag}/mir unexpectedly completed"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        mir_stdout,
        "guest {tag}/mir printed the wrong stdout"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(needle),
        "guest {tag}/mir stderr lacks {needle:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The payload downcast matrix: every payload
/// source the modelled panic path fabricates,
/// judged by `is`, `downcast_ref` and the
/// by-value `downcast` under the collected
/// bodies. The `panic_any` `String` payload's
/// box is forgotten rather than dropped: its
/// drop is the recorded-glue split pinned by
/// `payload_box_drop_split` below, not a
/// downcast operation.
#[test]
fn payload_downcast_matrix() {
    assert_both_report(
        "payload-downcast-matrix",
        r##"use std::any::Any;

struct Guest(i32);

fn show(tag: &str, e: &(dyn Any + Send)) {
    println!("{tag}: is i32={} is String={} is &str={} is Guest={}",
        e.is::<i32>(), e.is::<String>(), e.is::<&str>(), e.is::<Guest>());
    if let Some(v) = e.downcast_ref::<i32>() { println!("{tag}: i32={v}"); }
    if let Some(v) = e.downcast_ref::<String>() { println!("{tag}: String={v}"); }
    if let Some(v) = e.downcast_ref::<&str>() { println!("{tag}: &str={v}"); }
    if let Some(v) = e.downcast_ref::<Guest>() { println!("{tag}: Guest={}", v.0); }
}

fn main() {
    let r = std::panic::catch_unwind(|| panic!("literal boom"));
    show("lit", &*r.unwrap_err());
    let r = std::panic::catch_unwind(|| panic!("fmt {}", 7));
    show("fmtc", &*r.unwrap_err());
    let r = std::panic::catch_unwind(|| panic!("n {}", std::hint::black_box(7)));
    show("fmtr", &*r.unwrap_err());
    let r = std::panic::catch_unwind(|| std::panic::panic_any(42i32));
    show("any-i32", &*r.unwrap_err());
    let r = std::panic::catch_unwind(|| std::panic::panic_any(Guest(9)));
    show("any-guest", &*r.unwrap_err());
    let r = std::panic::catch_unwind(|| std::panic::panic_any(String::from("owned")));
    let e = r.unwrap_err();
    show("any-string", &*e);
    std::mem::forget(e);
    let r = std::panic::catch_unwind(|| std::panic::panic_any(123i32));
    let e = r.unwrap_err();
    match e.downcast::<i32>() {
        Ok(v) => println!("byval i32 ok: {v}"),
        Err(_) => println!("byval i32 err"),
    }
    let r = std::panic::catch_unwind(|| std::panic::panic_any(55i32));
    let e = r.unwrap_err();
    match e.downcast::<String>() {
        Ok(_) => println!("byval wrong ok"),
        Err(back) => {
            println!("byval wrong err, back is i32: {}", back.is::<i32>());
            match back.downcast::<i32>() {
                Ok(v) => println!("byval second ok: {v}"),
                Err(_) => println!("byval second err"),
            }
        }
    }
    let r = std::panic::catch_unwind(|| { let mut v = vec![1, 2]; v.remove(9); });
    show("remove", &*r.unwrap_err());
    println!("done");
}
"##,
        "lit: is i32=false is String=false is &str=true is Guest=false\n\
         lit: &str=literal boom\n\
         fmtc: is i32=false is String=false is &str=true is Guest=false\n\
         fmtc: &str=fmt 7\n\
         fmtr: is i32=false is String=true is &str=false is Guest=false\n\
         fmtr: String=n 7\n\
         any-i32: is i32=true is String=false is &str=false is Guest=false\n\
         any-i32: i32=42\n\
         any-guest: is i32=false is String=false is &str=false is Guest=true\n\
         any-guest: Guest=9\n\
         any-string: is i32=false is String=true is &str=false is Guest=false\n\
         any-string: String=owned\n\
         byval i32 ok: 123\n\
         byval wrong err, back is i32: true\n\
         byval second ok: 55\n\
         remove: is i32=false is String=true is &str=false is Guest=false\n\
         remove: String=removal index (is 9) should be < len (is 2)\n\
         done\n",
    );
}

/// The assert payload: a formatted `String`
/// payload raised by a modelled panic entry in
/// a guest body, downcast under the bodies.
#[test]
fn assert_payload_downcast() {
    assert_both_report(
        "assert-payload-downcast",
        r##"fn main() {
    let r = std::panic::catch_unwind(|| {
        assert_eq!(10, 20);
    });
    match r {
        Ok(()) => println!("no panic"),
        Err(e) => {
            if let Some(s) = e.downcast_ref::<String>() {
                println!("caught String: {s}");
            } else if let Some(s) = e.downcast_ref::<&str>() {
                println!("caught &str: {s}");
            } else {
                println!("caught other");
            }
            println!("is String: {}", e.is::<String>());
            println!("is &str: {}", e.is::<&str>());
        }
    }
    println!("continued");
}
"##,
        "caught String: assertion `left == right` failed\n  \
         left: 10\n \
         right: 20\n\
         is String: true\n\
         is &str: false\n\
         continued\n",
    );
}

/// The payload in motion: a std body's own
/// payload dropped by shape, a resumed payload
/// judged again at its second catch, a
/// thread-joined payload, `downcast_mut` over
/// a body-built box, and a guest payload type
/// whose recorded glue runs its destructor
/// when the caught box drops.
#[test]
fn payload_in_motion() {
    assert_both_report(
        "payload-in-motion",
        r##"use std::any::Any;

struct WithDrop(i32);
impl Drop for WithDrop {
    fn drop(&mut self) { println!("dropped WithDrop({})", self.0); }
}

fn main() {
    let r = std::panic::catch_unwind(|| { let mut v = vec![1, 2]; v.remove(9); });
    let e = r.unwrap_err();
    println!("remove is String: {}", e.is::<String>());
    println!("remove text: {:?}", e.downcast_ref::<String>());
    drop(e);
    let r = std::panic::catch_unwind(|| std::panic::panic_any(77i32));
    let e = r.unwrap_err();
    let r2 = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| std::panic::resume_unwind(e)));
    let e2 = r2.unwrap_err();
    println!("resumed i32: {:?}", e2.downcast_ref::<i32>());
    drop(e2);
    let h = std::thread::spawn(|| std::panic::panic_any(31i32));
    let e = h.join().unwrap_err();
    println!("thread i32: {:?}", e.downcast_ref::<i32>());
    drop(e);
    let mut b: Box<dyn Any + Send> = Box::new(5i32);
    if let Some(v) = b.downcast_mut::<i32>() { *v = 6; }
    println!("mut: {:?}", b.downcast_ref::<i32>());
    drop(b);
    let r = std::panic::catch_unwind(|| std::panic::panic_any(WithDrop(3)));
    let e = r.unwrap_err();
    println!("withdrop is: {}", e.is::<WithDrop>());
    drop(e);
    println!("done");
}
"##,
        "remove is String: true\n\
         remove text: Some(\"removal index (is 9) should be < len (is 2)\")\n\
         resumed i32: Some(77)\n\
         thread i32: Some(31)\n\
         mut: Some(6)\n\
         withdrop is: true\n\
         dropped WithDrop(3)\n\
         done\n",
    );
}

/// The recorded-glue split (see the module
/// docs): dropping a caught `panic_any`
/// payload's box whose type has a recorded
/// drop glue stops under a MIR sysroot, in a
/// destructor body the conversion cannot plan.
/// The split predates the retirement and is
/// unchanged by it: the same guest stops at
/// the same point with the claims modelled.
/// The downcast itself completes first in both
/// configurations.
#[test]
fn payload_box_drop_split() {
    assert_split(
        "payload-box-drop",
        r##"fn main() {
    let r = std::panic::catch_unwind(|| std::panic::panic_any(String::from("x")));
    let e = r.unwrap_err();
    println!("is String: {}", e.is::<String>());
    println!("done");
}
"##,
        "is String: true\ndone\n",
        "is String: true\ndone\n",
        "unsupported terminator: Drop",
    );
}

/// The hook split (see the module docs): a
/// panic hook's `payload()` downcast stops
/// under a MIR sysroot, because the fabricated
/// hook info carries the payload as an
/// address-only pointer. The split predates
/// the retirement and is unchanged by it.
#[test]
fn hook_payload_downcast_split() {
    assert_split(
        "hook-payload-downcast",
        r##"fn main() {
    std::panic::set_hook(Box::new(|info| {
        if let Some(s) = info.payload().downcast_ref::<String>() {
            println!("hook String: {s}");
        } else if let Some(s) = info.payload().downcast_ref::<&str>() {
            println!("hook &str: {s}");
        } else {
            println!("hook other");
        }
    }));
    let r = std::panic::catch_unwind(|| assert_eq!(1, 2));
    println!("caught: {}", r.is_err());
    let r = std::panic::catch_unwind(|| panic!("hook lit"));
    println!("caught2: {}", r.is_err());
}
"##,
        "hook String: assertion `left == right` failed\n  \
         left: 1\n \
         right: 2\n\
         caught: true\n\
         hook &str: hook lit\n\
         caught2: true\n",
        "",
        "no pointee in this model",
    );
}
