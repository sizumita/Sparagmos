//! The `Clone::clone` claim under the MIR sysroot
//! (phase 2, Issue #1163, census family (b)-2):
//! re-measured on the current main with the claim
//! experimentally lifted so std's own bodies serve
//! the calls, on the strength of the judgements that
//! landed after the tranche-3 measurement (the
//! fat-pointer transmute chain, the header-priced
//! element reading, the one-field wrapper
//! transparency) and, in the latest re-measurement,
//! the demote-seed judgement of
//! `driver_clone_singleinst.rs`, which cured the
//! `clone_to_uninit` blocker below. The claim stays
//! claimed in every configuration, for the one
//! measured blocker that remains; the battery pins
//! the model-served surface both configurations
//! share today, which is the surface the tranche-3
//! battery first recorded and these re-measurements
//! confirm.
//!
//! What the lifted measurement showed: most of the
//! matrix is exact body-served now -- primitives,
//! plain `String` / `Vec` clones, array clones,
//! derived clones through plain references, the
//! function-item / generic / closure routes,
//! `clone_from`, the `Cow` / `Rc` / `Arc` /
//! boxed-slice / `Option` / `Result` receivers, and
//! nested-collection production -- and body service
//! cures the `RefCell` clone's MIR-side stop the
//! model shows (pinned below as it stands). The
//! blockers:
//!
//! - The `Box` clone body -- the `clone_to_uninit`
//!   composition (`new_uninit` plus
//!   `CopySpec::clone_one` writing the pointee's
//!   clone through a raw pointer into the uninit
//!   box) -- corrupted buffer-bearing pointees: a
//!   boxed `String` of five bytes came back with
//!   length 1, capacity 1 and the single first byte,
//!   a boxed `Vec<u8>` of four elements came back
//!   with length 2 and capacity 2, and a struct
//!   pointee's `String` field read back
//!   uninitialised. The corruption was
//!   program-composition dependent: the identical
//!   guest plus one more distinct `Vec<T>` clone
//!   demand (any element type, boxed or plain)
//!   came out exact, elements included, and the
//!   clone bodies' own reads were exact (under the
//!   debugger the slice `to_vec` receives has the
//!   right length). The root was the demote seed of
//!   a projected write, not the clone bodies'
//!   semantics: the fiction a projected write into
//!   a value-less block patches was seeded by a
//!   lenient load at the write's own root type (the
//!   type at the projection's end) whenever the
//!   bare ADT name resolved to a single sized
//!   instance, and the write navigated the
//!   pointee-shaped hole by the block's slot
//!   projection, storing a self-referential `Vec`.
//!   The seed judgement is cured (see
//!   `driver_clone_singleinst.rs`); with it, clone
//!   production is body-exact across this battery's
//!   matrix.
//! - Production and consumption of a body-served
//!   `Vec<String>` clone (the slice `to_vec`
//!   production): cured. Iteration over the
//!   product summed 4 where the native sum is 5
//!   (every element read back with length 2), the
//!   `Debug` list walk stopped on a transmute
//!   (expected a value of the source shape, found
//!   ADT value), and a later print panicked in the
//!   print machinery (`RefCell already borrowed`).
//!   The root was the string-position
//!   materialisation's denomination, not the
//!   production: the position walk named a
//!   `MaybeUninit` shell's slot as the `String`
//!   position and the chain conversion rewrote the
//!   payload as if the shell were the string (see
//!   the record at `mir_std_deref_convert_kind`).
//!   The consumption surface is pinned by
//!   `driver_clonevec_consume.rs`; the nested and
//!   `RefCell` guests below now also complete
//!   body-served, so their pins record the
//!   model-served surface alone.
//! - The hashbrown table clones (`HashMap` /
//!   `HashSet`): with the bodies served, consumption
//!   of the product reads uninitialised buckets,
//!   where the modelled clone completes the guest's
//!   output and stops only in the exit cleanup (the
//!   pin below). The table clone's bucket copy is
//!   the bulk-copy destination family's ground.
//!
//! The stops the model-served configuration itself
//! shows -- the tuple clone's assignment mismatch
//! in both configurations, the `HashMap` clone's
//! freed-allocation read in the exit cleanup, the
//! nested-`Vec` and `RefCell` clones' MIR-side
//! stops, the default configuration's `clone_from`
//! terminator and its ADT `Debug` limit -- are
//! pinned below as they stand.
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
        "sparagmos-driver-clone-{}-{tag}",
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

/// Run `src` in both configurations and require the
/// same refusal in each.
fn assert_stop_both(tag: &str, src: &str, fragment: &str) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_stop(&format!("{tag}/default"), &out, fragment);
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_stop(&format!("{tag}/mir"), &out, fragment);
}

#[test]
fn clone_primitives() {
    assert_both(
        "clone-prims",
        r#"fn main() {
    let a: i32 = 41;
    println!("i32 {}", a.clone() + 1);
    let u: u64 = 1 << 40;
    println!("u64 {}", u.clone());
    let f: f64 = 2.5;
    println!("f64 {}", f.clone() * 2.0);
    let c: char = 'x';
    println!("char {}", c.clone());
    let t = (1, 2u8, true);
    let t2 = t.clone();
    println!("tuple {:?} {}", t2, t2 == t);
    println!("done");
}
"#,
        0,
        "i32 42\n\
         u64 1099511627776\n\
         f64 5\n\
         char x\n\
         tuple (1, 2, true) true\n\
         done\n",
        "",
    );
}

#[test]
fn clone_collections() {
    assert_both(
        "clone-colls",
        r#"fn main() {
    let s = String::from("hello world");
    println!("string {}", s.clone());
    let v = vec![1, 2, 3];
    println!("vec {:?}", v.clone());
    let e: Vec<String> = Vec::new();
    println!("empty {:?}", e.clone());
    println!("done");
}
"#,
        0,
        "string hello world\n\
         vec [1, 2, 3]\n\
         empty []\n\
         done\n",
        "",
    );
}

#[test]
fn clone_boxed_display() {
    assert_both(
        "clone-boxed",
        r#"fn main() {
    let b = Box::new(String::from("boxed"));
    println!("box {}", b.clone());
    let bv = Box::new(vec![7, 8, 9]);
    println!("boxvec {:?}", bv.clone());
    let bn = Box::new((3, String::from("t")));
    println!("boxtuple {:?}", bn.clone());
    println!("done");
}
"#,
        0,
        "box boxed\n\
         boxvec [7, 8, 9]\n\
         boxtuple (3, \"t\")\n\
         done\n",
        "",
    );
}

/// A boxed `String` clone read back through `len`,
/// `capacity` and `as_bytes`. The default
/// configuration stops on the `String::capacity`
/// leaf (the abstract string model tracks no
/// capacity -- a pre-existing model limit, not a
/// clone effect). The MIR half is native-exact as
/// the model serves it; with the bodies served
/// instead, the same guest returned length 1,
/// capacity 1 and the single byte `98` on the base
/// -- the `clone_to_uninit` blocker recorded in
/// the header, cured since by the demote-seed
/// judgement (see `driver_clone_singleinst.rs`).
#[test]
fn clone_box_string() {
    let src = r#"fn main() {
    let b = Box::new(String::from("boxed"));
    let b2 = b.clone();
    println!("len {} cap {}", b2.len(), b2.capacity());
    println!("bytes {:?}", b2.as_bytes());
    println!("done");
}
"#;
    let dir = temp_dir("clone-box-string");
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_stop(
        "clone-box-string/default",
        &out,
        "std::string::String::capacity: allocation capacity is not tracked",
    );
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_run(
        "clone-box-string/mir",
        &out,
        0,
        "len 5 cap 5\n\
         bytes [98, 111, 120, 101, 100]\n\
         done\n",
        "",
    );
}

#[test]
fn clone_derived() {
    assert_both(
        "clone-derived",
        r#"#[derive(Clone, Debug)]
struct Inner {
    x: i32,
    s: String,
}
#[derive(Clone, Debug)]
struct Outer {
    inner: Inner,
    v: Vec<Inner>,
    o: Option<Box<Inner>>,
}
#[derive(Clone, Debug)]
enum Shape {
    Unit,
    Tup(i32, String),
    Stru { a: u8, b: Vec<i32> },
}
fn main() {
    let o = Outer {
        inner: Inner { x: 1, s: String::from("in") },
        v: vec![Inner { x: 2, s: String::from("v") }],
        o: Some(Box::new(Inner { x: 3, s: String::from("o") })),
    };
    println!("outer {:?}", o.clone());
    println!("shape {:?}", Shape::Stru { a: 7, b: vec![1, 2] }.clone());
    println!("shape2 {:?}", Shape::Tup(4, String::from("t")).clone());
    println!("shape3 {:?}", Shape::Unit.clone());
    println!("done");
}
"#,
        0,
        "outer Outer { inner: Inner { x: 1, s: \"in\" }, v: [Inner { x: 2, s: \"v\" }], o: Some(Inner { x: 3, s: \"o\" }) }\n\
         shape Stru { a: 7, b: [1, 2] }\n\
         shape2 Tup(4, \"t\")\n\
         shape3 Unit\n\
         done\n",
        "",
    );
}

#[test]
fn clone_arrays() {
    assert_both(
        "clone-arrays",
        r#"fn main() {
    let arr = [String::from("p"), String::from("q")];
    println!("arr {:?}", arr.clone());
    let arr2 = [1, 2, 3];
    println!("arr2 {:?}", arr2.clone());
    println!("done");
}
"#,
        0,
        "arr [\"p\", \"q\"]\n\
         arr2 [1, 2, 3]\n\
         done\n",
        "",
    );
}

/// The receiver zoo: handle, borrowed and sum-type
/// receivers. Exact under the MIR sysroot; the
/// default configuration stops at the owned `Cow`
/// slice's `Debug` (the model's ADT formatting
/// limit), a pre-existing model limit the MIR half
/// does not share.
#[test]
fn clone_receivers() {
    let src = r#"use std::borrow::Cow;
use std::rc::Rc;
use std::sync::Arc;
fn main() {
    let s = String::from("hello world");
    println!("string {}", s.clone());
    let v = vec![1, 2, 3];
    println!("vec {:?}", v.clone());
    let e: Vec<String> = Vec::new();
    println!("empty {:?}", e.clone());
    let rc = Rc::new(String::from("rc"));
    let rc2 = rc.clone();
    println!("rc {} {}", rc2, Rc::strong_count(&rc));
    let arc = Arc::new(vec![9, 8]);
    println!("arc {:?}", arc.clone());
    let cow: Cow<str> = Cow::Borrowed("cow");
    println!("cow {}", cow.clone());
    let cow2: Cow<[i32]> = Cow::Owned(vec![4, 5]);
    println!("cow2 {:?}", cow2.clone());
    let bs: Box<[i32]> = Box::new([6, 7, 8]);
    println!("boxslice {:?}", bs.clone());
    let bstr: Box<str> = Box::from("boxed str");
    println!("boxstr {}", bstr.clone());
    let opt = Some(String::from("opt"));
    println!("opt {:?}", opt.clone());
    let res: Result<Vec<i32>, String> = Ok(vec![1]);
    println!("res {:?}", res.clone());
    println!("done");
}
"#;
    let dir = temp_dir("clone-receivers");
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_stop(
        "clone-receivers/default",
        &out,
        "Debug formatting for an ADT value",
    );
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_run(
        "clone-receivers/mir",
        &out,
        0,
        "string hello world\n\
         vec [1, 2, 3]\n\
         empty []\n\
         rc rc 2\n\
         arc [9, 8]\n\
         cow cow\n\
         cow2 [4, 5]\n\
         boxslice [6, 7, 8]\n\
         boxstr boxed str\n\
         opt Some(\"opt\")\n\
         res Ok([1])\n\
         done\n",
        "",
    );
}

#[test]
fn clone_fn_routes() {
    assert_both(
        "clone-routes",
        r#"fn dup<T: Clone>(x: &T) -> T {
    x.clone()
}
fn main() {
    let f: fn(&String) -> String = Clone::clone;
    let s = String::from("fnitem");
    println!("fnitem {}", f(&s));
    let v = vec![String::from("a")];
    let v2: Vec<String> = v.iter().map(Clone::clone).collect();
    println!("mapclone {:?}", v2);
    println!("generic {}", dup(&s));
    let cl = {
        let base = String::from("captured");
        move || base.clone()
    };
    println!("closure {}", cl());
    println!("done");
}
"#,
        0,
        "fnitem fnitem\n\
         mapclone [\"a\"]\n\
         generic fnitem\n\
         closure captured\n\
         done\n",
        "",
    );
}

/// `clone_from`: the default configuration has no
/// converted body for the terminator and stops;
/// the MIR half serves the bodies and is exact.
#[test]
fn clone_from_route() {
    let src = r#"fn main() {
    let s = String::from("fnitem");
    let mut dst = String::from("old");
    dst.clone_from(&s);
    println!("clone_from {}", dst);
    let mut dv = vec![0];
    dv.clone_from(&vec![7, 8, 9]);
    println!("vec clone_from {:?}", dv);
    println!("done");
}
"#;
    let dir = temp_dir("clone-from");
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_stop(
        "clone-from/default",
        &out,
        "std::clone::Clone::clone_from",
    );
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_run(
        "clone-from/mir",
        &out,
        0,
        "clone_from fnitem\n\
         vec clone_from [7, 8, 9]\n\
         done\n",
        "",
    );
}

/// A tuple clone whose middle field is a `String`:
/// the field-wise body builds its result through
/// field-projection writes, leaving the value in
/// the single-variant aggregate form, and the
/// assignment normalisation now takes that form
/// into the tuple-typed place as the tuple value
/// it denotes (see blocker (d) in the record at
/// `mir_std_deref_convert_kind`), so the guest is
/// native-exact in both configurations. (It
/// previously stopped in both configurations on
/// that judgement.)
#[test]
fn clone_tuple_adt() {
    assert_both(
        "clone-tuple-adt",
        r#"fn main() {
    let t = (1, String::from("ab"), 3u8);
    let t2 = t.clone();
    println!("tuple {} {} {}", t2.0, t2.1, t2.2);
    println!("orig {} {} {}", t.0, t.1, t.2);
    println!("done");
}
"#,
        0,
        "tuple 1 ab 3\norig 1 ab 3\ndone\n",
        "",
    );
}

/// A `HashMap` clone stops in both configurations
/// on a read through a reference into a freed
/// allocation (the stop surfaces in the exit
/// cleanup, after the guest's own output); pinned
/// as it stands.
#[test]
fn clone_hashmap_freed_stop() {
    assert_stop_both(
        "clone-hashmap-stop",
        r#"use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
fn main() {
    let mut hm = HashMap::new();
    hm.insert(String::from("k"), 3);
    println!("hashmap {}", hm.clone()["k"]);
    let mut bt = BTreeMap::new();
    bt.insert(2, String::from("two"));
    bt.insert(1, String::from("one"));
    println!("btree {:?}", bt.clone());
    let mut hs = HashSet::new();
    hs.insert(5);
    hs.insert(6);
    let mut hv: Vec<_> = hs.clone().into_iter().collect();
    hv.sort();
    println!("hashset {:?}", hv);
    let dq = VecDeque::from([1, 2, 3]);
    println!("deque {:?}", dq.clone());
    println!("done");
}
"#,
        "reference into freed allocation",
    );
}

/// The nested-collection clones: exact in the
/// default configuration; the MIR half stops on an
/// uninitialized read inside the integer `Display`
/// machinery. With the bodies served the whole
/// guest now completes (the `Vec<String>` product's
/// `Debug` walk was blocker (b) of the header,
/// cured since), so the pin below records the
/// model-served surface as it stands.
#[test]
fn clone_nested_vec_mir_stop() {
    let src = r#"fn main() {
    let nested = vec![vec![1, 2], vec![3]];
    println!("nested {:?}", nested.clone());
    let vs = vec![String::from("a"), String::from("bb")];
    println!("vecS {:?}", vs.clone());
    let vt = vec![(1, String::from("x")), (2, String::from("y"))];
    println!("vecT {:?}", vt.clone());
    println!("done");
}
"#;
    let dir = temp_dir("clone-nested");
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_run(
        "clone-nested/default",
        &out,
        0,
        "nested [[1, 2], [3]]\n\
         vecS [\"a\", \"bb\"]\n\
         vecT [(1, \"x\"), (2, \"y\")]\n\
         done\n",
        "",
    );
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_stop("clone-nested/mir", &out, "read of uninitialized place");
}

/// The `RefCell` clone: exact in the default
/// configuration; the MIR half stops on a
/// freed-allocation read with the claim modelled.
/// Serving the body cures this shape (it is part of
/// why the claim was re-measured), but the claim
/// stays for the hashbrown blocker in the header.
#[test]
fn clone_refcell_mir_stop() {
    let src = r#"use std::cell::{Cell, RefCell};
fn main() {
    let cell = Cell::new(17);
    let cell2 = cell.clone();
    println!("cell {}", cell2.get());
    cell.set(18);
    println!("cell after set {} {}", cell.get(), cell2.get());
    let rf = RefCell::new(vec![4, 5]);
    let rf2 = rf.clone();
    println!("refcell {:?}", rf2.borrow());
    rf.borrow_mut().push(6);
    println!("refcell orig {:?} clone {:?}", rf.borrow(), rf2.borrow());
    let rfs = RefCell::new(String::from("cell text"));
    println!("refcellS {:?}", rfs.clone().borrow().clone());
    println!("done");
}
"#;
    let dir = temp_dir("clone-refcell");
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_run(
        "clone-refcell/default",
        &out,
        0,
        "cell 17\n\
         cell after set 18 17\n\
         refcell [4, 5]\n\
         refcell orig [4, 5, 6] clone [4, 5]\n\
         refcellS \"cell text\"\n\
         done\n",
        "",
    );
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_stop(
        "clone-refcell/mir",
        &out,
        "reference into freed allocation",
    );
}
