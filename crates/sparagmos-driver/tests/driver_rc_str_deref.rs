//! The counted handles to an unsized pointee (`Rc<str>` /
//! `Arc<str>`) as a program's sole demand for the family:
//! the deref chain that only the bodies themselves perform
//! (a `to_string`, a formatting call, a trait method whose
//! body dereferences the handle) runs end to end under the
//! MIR sysroot.
//!
//! The shapes pinned by the earlier lanes realised the
//! pointee through a guest-level deref coercion first (the
//! `let rc_ref: &str = &rc;` form in
//! `driver_tostring.rs`). With no such coercion, the first
//! dereference is the one inside std's own bodies --
//! `<Rc<str> as Display>::fmt` above all -- and that chain
//! builds a slice iterator over the pointee's bytes: the
//! iterator's start pointer is the fat data pointer's
//! first-element spelling (the shared prefix into the
//! counted allocation's value field, then an index step),
//! and its end pointer is the same base advanced by the
//! length, a step the pointer arithmetic carries as a byte
//! displacement instead. The pair's order is what the
//! iterator's length computation asks for (the
//! `offset_from_unsigned` precondition: `end >= ptr`), and
//! the positions' own address pricing cannot denominate
//! their shared prefix -- the handle-held allocation the
//! counted constructors leave records neither a root type
//! nor a layout, and the value walk cannot denominate the
//! prefix's fields either (the two count cells are scalar
//! leaves under wrappers, and a scalar leaf carries no
//! width in the value) -- so both pointers fell back to
//! unrelated identity carves, whose order is arbitrary, and
//! the precondition aborted the guest. The order is now
//! decided from the projection steps themselves
//! (`positional_order`): a zero index step is the sequence
//! position itself, zero displacement in every
//! denomination, so a byte displacement against it is
//! decided by its sign. That is the whole fix; the guests
//! below pin the family it closes, in both configurations
//! (the default configuration's claims answer the same
//! outcomes).
//!
//! Deliberately not in this battery, each recorded with
//! the mechanism that blocks it (all measured identical on
//! the base commit, in the MIR configuration and, where
//! noted, in both): `str::to_owned` through the handle --
//! the modelled `String` it returns lets its drop release
//! the handle's own allocation, so a later use of the
//! still-live handle (its scope-end drop included) meets
//! a freed allocation, in both configurations; `Rc<str>`
//! built from a `String` local after an `as_str` borrow of
//! it -- the `From` model's input judgement refuses the
//! aggregate form the borrow's preparation leaves in the
//! local (the unborrowed move is pinned below); `split`
//! through the handle -- the modelled `Split` iterator's
//! `next` refuses the state the handle-derived haystack
//! builds (a plain `&str` haystack's state is served);
//! and the
//! `into_raw` / `from_raw` round trip of an unsized
//! handle, whose conversion stops on a `Cast Transmute`
//! in the `from_raw` chain (the sized round trips are
//! pinned in `driver_rc_raw_roundtrip.rs`).
//!
//! The MIR sysroot is a host artifact, not a repo one:
//! the tests locate it through `SPARAGMOS_MIR_SYSROOT`,
//! falling back to `~/sysroot-mir-1.100.0-rel`, and skip
//! when it is absent (CI has none, and its behaviour must
//! stay the default one). The default-configuration
//! halves need no sysroot and always run.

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
        "sparagmos-driver-rc-str-{}-{tag}",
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

/// Run `src` in both configurations and require the
/// same exact outcome in each.
fn assert_both(tag: &str, src: &str, stdout: &str) {
    assert_default_run(tag, src, 0, stdout, "");
    assert_mir_run(tag, src, 0, stdout, "");
}

/// The sole-demand form itself: nothing in the program
/// dereferences the handle before `to_string` (and the
/// formatting machinery) dereference it inside the
/// bodies.
const RC_STR_SOLE_DEMAND_GUEST: &str = r#"use std::rc::Rc;
fn main() {
    let rc: Rc<str> = Rc::from("rcstr");
    println!("[{}]", rc.to_string());
    println!("{}", format!("<{}>", rc));
    println!("[{}]", rc);
}
"#;

#[test]
fn rc_str_sole_demand_to_string() {
    assert_both(
        "rcstr-sole-demand",
        RC_STR_SOLE_DEMAND_GUEST,
        concat!("[rcstr]\n", "<rcstr>\n", "[rcstr]\n"),
    );
}

const ARC_STR_SOLE_DEMAND_GUEST: &str = r#"use std::sync::Arc;
fn main() {
    let arc: Arc<str> = Arc::from("arcstr");
    println!("[{}]", arc.to_string());
    println!("upper={}", arc.to_uppercase());
    println!("chars={}", arc.chars().count());
}
"#;

#[test]
fn arc_str_sole_demand_to_string() {
    assert_both(
        "arcstr-sole-demand",
        ARC_STR_SOLE_DEMAND_GUEST,
        concat!("[arcstr]\n", "upper=ARCSTR\n", "chars=6\n"),
    );
}

/// The construction routes: from a `String` (moved,
/// and read back), from an owned `String` produced in
/// place, and from the `&str` of an `Rc<String>`.
const RC_STR_FROM_STRING_GUEST: &str = r#"use std::rc::Rc;
fn main() {
    let r: Rc<str> = Rc::from(String::from("from-string"));
    println!("{} {}", r.len(), r.to_string());
    let owned = String::from("owned-move");
    let r3: Rc<str> = Rc::from(owned);
    println!("{}", r3.to_string());
    let rc: Rc<String> = Rc::new(String::from("coerced"));
    let rs: Rc<str> = Rc::from(rc.as_str());
    println!("{} {}", rs.to_string(), rc.to_string());
}
"#;

#[test]
fn rc_str_from_string_routes() {
    assert_both(
        "rcstr-from-string",
        RC_STR_FROM_STRING_GUEST,
        concat!(
            "11 from-string\n",
            "owned-move\n",
            "coerced coerced\n",
        ),
    );
}

const RC_STR_FROM_BOXED_GUEST: &str = r#"use std::rc::Rc;
fn main() {
    let b: Box<str> = Box::from("boxed");
    let r: Rc<str> = Rc::from(b);
    println!("len={} val={}", r.len(), r.to_string());
}
"#;

#[test]
fn rc_str_from_boxed_str() {
    assert_both(
        "rcstr-from-boxed",
        RC_STR_FROM_BOXED_GUEST,
        "len=5 val=boxed\n",
    );
}

/// Clone, drop and the counters over the unsized
/// pointee, with a downgrade / upgrade round trip.
const RC_STR_COUNTS_GUEST: &str = r#"use std::rc::Rc;
fn main() {
    let r: Rc<str> = Rc::from("counted");
    let c = r.clone();
    println!("strong={}", Rc::strong_count(&r));
    println!("{}", c.to_string());
    drop(c);
    println!("strong={}", Rc::strong_count(&r));
    let w = Rc::downgrade(&r);
    println!("weak={} up={}", Rc::weak_count(&r), w.upgrade().unwrap().to_string());
}
"#;

#[test]
fn rc_str_counts_and_weak() {
    assert_both(
        "rcstr-counts",
        RC_STR_COUNTS_GUEST,
        concat!(
            "strong=2\n",
            "counted\n",
            "strong=1\n",
            "weak=1 up=counted\n",
        ),
    );
}

const ARC_STR_COUNTS_GUEST: &str = r#"use std::sync::Arc;
fn main() {
    let r: Arc<str> = Arc::from(String::from("arc-owned"));
    println!("{}", r.to_string());
    let c = r.clone();
    println!("strong={}", Arc::strong_count(&r));
    drop(c);
    println!("strong={}", Arc::strong_count(&r));
    let w = Arc::downgrade(&r);
    println!("up={}", w.upgrade().unwrap().to_string());
}
"#;

#[test]
fn arc_str_counts_and_weak() {
    assert_both(
        "arcstr-counts",
        ARC_STR_COUNTS_GUEST,
        concat!(
            "arc-owned\n",
            "strong=2\n",
            "strong=1\n",
            "up=arc-owned\n",
        ),
    );
}

/// The handle passed by value (and by reference) into a
/// function whose own body performs the dereference.
const RC_STR_BY_VALUE_GUEST: &str = r#"use std::rc::Rc;
fn render(r: Rc<str>) -> String { r.to_string() }
fn show(r: &Rc<str>) -> String { r.to_string() }
fn main() {
    let out = render(Rc::from("by-value"));
    println!("{}", out);
    let rc: Rc<str> = Rc::from("by-ref");
    println!("{}", show(&rc));
}
"#;

#[test]
fn rc_str_passed_by_value() {
    assert_both(
        "rcstr-by-value",
        RC_STR_BY_VALUE_GUEST,
        concat!("by-value\n", "by-ref\n"),
    );
}

/// The handle held in a guest struct's field, read and
/// dereferenced through the field.
const RC_STR_FIELD_GUEST: &str = r#"use std::rc::Rc;
struct Holder { r: Rc<str> }
fn main() {
    let h = Holder { r: Rc::from("in-field") };
    println!("{}", h.r.to_string());
    println!("len={}", h.r.len());
}
"#;

#[test]
fn rc_str_in_struct_field() {
    assert_both(
        "rcstr-field",
        RC_STR_FIELD_GUEST,
        concat!("in-field\n", "len=8\n"),
    );
}

/// Comparisons through the deref: against a string
/// literal, and handle against handle (`PartialEq`,
/// `PartialOrd`, `Ord` all dereference inside their
/// bodies).
const RC_STR_COMPARE_GUEST: &str = r#"use std::rc::Rc;
fn main() {
    let r: Rc<str> = Rc::from("hello world");
    println!("eq={}", &*r == "hello world");
    println!("ne={}", &*r != "hello worle");
    println!("lt={}", &*r < "hello worle");
    println!("cmp={:?}", r.cmp(&Rc::from("hello world")));
    println!("pcmp={:?}", r.partial_cmp(&Rc::from("hellp world")));
    let other: Rc<str> = Rc::from("hello world");
    println!("req={}", r == other);
}
"#;

#[test]
fn rc_str_comparisons() {
    assert_both(
        "rcstr-compare",
        RC_STR_COMPARE_GUEST,
        concat!(
            "eq=true\n",
            "ne=true\n",
            "lt=true\n",
            "cmp=Equal\n",
            "pcmp=Some(Less)\n",
            "req=true\n",
        ),
    );
}

/// The `str` surface through the deref: char and byte
/// iteration, search, and a case conversion (whose body
/// iterates the chars of the dereferenced string).
const RC_STR_METHODS_GUEST: &str = r#"use std::rc::Rc;
fn main() {
    let r: Rc<str> = Rc::from("aXbXc");
    let mut it = r.chars();
    println!("first={:?}", it.next());
    println!("count={}", r.chars().count());
    println!("bytes={}", r.bytes().count());
    println!("contains={}", r.contains('X'));
    println!("trimmed={}", Rc::<str>::from("  pad  ").trim().to_string());
}
"#;

#[test]
fn rc_str_str_methods() {
    assert_both(
        "rcstr-methods",
        RC_STR_METHODS_GUEST,
        concat!(
            "first=Some('a')\n",
            "count=5\n",
            "bytes=5\n",
            "contains=true\n",
            "trimmed=pad\n",
        ),
    );
}

/// The edge shapes: an empty pointee, a multi-byte
/// pointee (byte positions and char positions both
/// exercised), and mutation through `get_mut` while
/// the handle is unique.
const RC_STR_EDGE_GUEST: &str = r#"use std::rc::Rc;
fn main() {
    let e: Rc<str> = Rc::from("");
    println!("empty=[{}] len={}", e.to_string(), e.len());
    let m: Rc<str> = Rc::from("héllo→world");
    println!("mb={} chars={}", m.to_string(), m.chars().count());
    let mut g: Rc<str> = Rc::from("mutable");
    if let Some(s) = Rc::get_mut(&mut g) {
        s.make_ascii_uppercase();
    }
    println!("g={}", g.to_string());
    let shared: Rc<str> = Rc::from("shared");
    let mut cl = shared.clone();
    println!("get_mut_on_shared={}", Rc::get_mut(&mut cl).is_none());
}
"#;

#[test]
fn rc_str_empty_multibyte_get_mut() {
    assert_both(
        "rcstr-edge",
        RC_STR_EDGE_GUEST,
        concat!(
            "empty=[] len=0\n",
            "mb=héllo→world chars=11\n",
            "g=MUTABLE\n",
            "get_mut_on_shared=true\n",
        ),
    );
}

/// The sized controls beside the family: the same
/// in-body deref chains over an `Rc<[u8]>`, an
/// `Rc<String>` and an `Rc<i32>` answer as before.
const COUNTED_CONTROLS_GUEST: &str = r#"use std::rc::Rc;
fn main() {
    let r: Rc<[u8]> = Rc::from(&b"bytes"[..]);
    println!("{:?}", &*r);
    println!("len={}", r.len());
    let s: Rc<String> = Rc::new(String::from("sized"));
    println!("{}", s.to_string());
    let i: Rc<i32> = Rc::new(7);
    println!("{}", i.to_string());
}
"#;

#[test]
fn counted_sized_controls() {
    assert_both(
        "counted-controls",
        COUNTED_CONTROLS_GUEST,
        concat!("[98, 121, 116, 101, 115]\n", "len=5\n", "sized\n", "7\n"),
    );
}
