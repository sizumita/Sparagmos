//! The `Clone` / `Deref` / `AsRef` cluster under the
//! MIR sysroot (phase 2, Issue #1163, census family
//! (b)-2 tranche 3): the `Clone::clone`,
//! `Deref::deref`, `DerefMut::deref_mut`,
//! `AsRef::as_ref`, `AsMut::as_mut` and
//! `ToOwned::to_owned` method claims, re-measured on
//! the current main. Three of the six retire via
//! `mir_std_deref_convert_kind` (`Deref`, `AsRef`,
//! `AsMut`): under that configuration the reach walk
//! demands the impl body the compiler selected for
//! every instance a converted body names, and across
//! the measured matrix -- explicit calls, function
//! items demanded as values, the string / vector /
//! boxed / handle / guard receivers -- the bodies
//! agree with the models exactly. The battery pins
//! that surface native-identical in both
//! configurations.
//!
//! The other three claims stay claimed in every
//! configuration, each for a reason measured on this
//! tranche's base:
//!
//! - `Clone::clone`: the model-served surface below
//!   (primitives, collections, boxed values, derived
//!   types) is exact in both configurations, and the
//!   battery pins it as it stands. Serving the bodies
//!   instead corrupts it: a body-served
//!   `Box<String>` clone comes back with the box's
//!   length and capacity read as the string's (the
//!   `clone_box_string` guest returns a one-byte
//!   clone of the five-byte string), a derived clone
//!   reached through a composed place stops, and the
//!   nested-collection clones still stop on the
//!   shared raw-pointer aggregate-write judgement.
//!   The pre-existing stops the model-served
//!   configuration itself shows -- the tuple clone's
//!   assignment mismatch in both configurations, the
//!   `HashMap` clone's freed-allocation read, the
//!   nested-`Vec` and `RefCell` clones' MIR-side
//!   stops -- are pinned below as they stand.
//! - `DerefMut::deref_mut`: the model-served surface
//!   below is exact in both configurations, including
//!   the function-item shape. Serving the body
//!   instead leaves `<String as DerefMut>::deref_mut`'s
//!   result writable for a direct byte write, but a
//!   downstream std body consuming it
//!   (`str::make_ascii_uppercase`, the
//!   `deref_mut_value_items` and
//!   `deref_mut_direct_string` guests) panics in the
//!   std runtime's own cleanup (`RefCell already
//!   borrowed`) in both the direct-call and the
//!   function-item shapes.
//! - `ToOwned::to_owned`: the model-served surface
//!   below is exact, and the battery pins it. Serving
//!   the bodies instead stops the `CStr::to_owned`
//!   case in the `CString` production with an
//!   assignment type mismatch (`expected Uint(Usize),
//!   found unit`) where the model completes the
//!   conversion; the remaining shapes agree under
//!   both servings. The one MIR-side divergence the
//!   model-served configuration itself shows on this
//!   surface -- the `CStr` `Debug` rendering carrying
//!   its NUL terminator, the C-string family's pinned
//!   remainder -- is pinned as it stands.
//!
//! Two MIR-side stops on the `Deref` surface ride on
//! the shared field-write judgement, not on the
//! retired claims (they are identical with the claims
//! served by the models): the lock-guard guest and
//! the guest-`Deref` guest stop on a field write that
//! expects a tuple or ADT value and finds a reference.
//! The `String` deref guest's MIR half ends in the
//! std runtime's own `RefCell already borrowed`
//! cleanup panic after printing its first four lines;
//! both are pinned as they stand.
//!
//! Every expectation below is the native compiler's
//! own output for the same guest (exit code, stdout,
//! and the panic report on stderr) unless a pin above
//! says otherwise. The MIR sysroot is a host artifact,
//! not a repo one: the tests locate it through
//! `SPARAGMOS_MIR_SYSROOT`, falling back to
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
        "sparagmos-driver-cmpt3-{}-{tag}",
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
fn deref_box_receivers() {
    assert_both(
        "deref-box",
        r#"struct Point {
    x: i32,
    y: i32,
}
impl Point {
    fn sum(&self) -> i32 {
        self.x + self.y
    }
    fn bump(&mut self) {
        self.x += 1;
    }
}
fn takes_ref(p: &Point) -> i32 {
    p.sum()
}
fn main() {
    let mut b = Box::new(Point { x: 3, y: 4 });
    println!("field {} {}", b.x, b.y);
    println!("method {}", b.sum());
    b.bump();
    println!("bumped {}", b.x);
    *b = Point { x: 10, y: 20 };
    println!("assigned {} {}", b.x, b.sum());
    println!("coerce {}", takes_ref(&b));
    let mut n = Box::new(5i32);
    *n += 7;
    println!("num {}", *n);
    let s = Box::new(String::from("boxed string"));
    println!("strlen {} {}", s.len(), s.to_uppercase());
    let v = Box::new(vec![1, 2, 3]);
    println!("boxvec {:?} {}", v, v.iter().sum::<i32>());
    let nested = Box::new(Box::new(String::from("deep")));
    println!("nested {}", nested.len());
    // explicit deref() call
    use std::ops::Deref;
    let d: &String = s.deref();
    println!("explicit {}", d);
    println!("done");
}
"#,
        0,
        "field 3 4\n\
         method 7\n\
         bumped 4\n\
         assigned 10 30\n\
         coerce 30\n\
         num 12\n\
         strlen 12 BOXED STRING\n\
         boxvec [1, 2, 3] 6\n\
         nested 4\n\
         explicit boxed string\n\
         done\n",
        "",
    );
}

#[test]
fn deref_vec_and_slice() {
    assert_both(
        "deref-vec",
        r#"fn main() {
    let mut v = vec![10, 20, 30, 40];
    println!("len {} empty {}", v.len(), v.is_empty());
    println!("idx {} first {:?}", v[1], v.first());
    println!("slice {:?}", &v[1..3]);
    println!("contains {} sum {}", v.contains(&30), v.iter().sum::<i32>());
    v.reverse();
    println!("reversed {:?}", v);
    v.sort();
    println!("sorted {:?}", v);
    v[0] = 99;
    println!("indexed write {:?}", v);
    let s: &[i32] = &v;
    println!("coerced {:?}", s);
    println!("done");
}
"#,
        0,
        "len 4 empty false\n\
         idx 20 first Some(10)\n\
         slice [20, 30]\n\
         contains true sum 100\n\
         reversed [40, 30, 20, 10]\n\
         sorted [10, 20, 30, 40]\n\
         indexed write [99, 20, 30, 40]\n\
         coerced [99, 20, 30, 40]\n\
         done\n",
        "",
    );
}

#[test]
fn deref_handles() {
    assert_both(
        "deref-handles",
        r#"use std::rc::Rc;
use std::sync::Arc;
struct Val(i32);
impl Val {
    fn get(&self) -> i32 {
        self.0
    }
}
fn main() {
    let rc = Rc::new(Val(11));
    println!("rc {}", rc.get());
    let rc2 = Rc::new(String::from("rcstr"));
    println!("rcstr {}", rc2.len());
    let arc = Arc::new(Val(12));
    println!("arc {}", arc.get());
    let arc2 = Arc::new(String::from("arcstr"));
    println!("arcstr {}", arc2.to_uppercase());
    println!("done");
}
"#,
        0,
        "rc 11\n\
         rcstr 5\n\
         arc 12\n\
         arcstr ARCSTR\n\
         done\n",
        "",
    );
}

#[test]
fn deref_value_items() {
    assert_both(
        "deref-values",
        r#"fn main() {
    let s = String::from("hello");
    let f = <String as std::ops::Deref>::deref;
    let r: &str = f(&s);
    println!("deref value fn: {} len={}", r, r.len());
    let v = vec![1, 2, 3];
    let g = <Vec<i32> as std::ops::Deref>::deref;
    let sl: &[i32] = g(&v);
    println!("vec deref value fn: {:?}", sl);
    println!("done");
}
"#,
        0,
        "deref value fn: hello len=5\n\
         vec deref value fn: [1, 2, 3]\n\
         done\n",
        "",
    );
}

#[test]
fn deref_refcell_explicit() {
    assert_both(
        "deref-refcell",
        r#"use std::cell::RefCell;
use std::ops::{Deref, DerefMut};
fn main() {
    let rf = RefCell::new(40);
    {
        let r = rf.borrow();
        let v: &i32 = r.deref();
        println!("ref deref {}", v);
    }
    {
        let mut m = rf.borrow_mut();
        let v: &mut i32 = m.deref_mut();
        *v += 2;
        println!("refmut deref_mut done");
    }
    println!("val {}", rf.borrow());
    println!("done");
}
"#,
        0,
        "ref deref 40\n\
         refmut deref_mut done\n\
         val 42\n\
         done\n",
        "",
    );
}

#[test]
fn asref_shapes() {
    assert_both(
        "asref-shapes",
        r#"use std::path::{Path, PathBuf};
fn show_str<S: AsRef<str>>(s: S) -> usize {
    s.as_ref().len()
}
fn show_bytes<S: AsRef<[u8]>>(s: S) -> usize {
    s.as_ref().len()
}
fn show_path<S: AsRef<Path>>(s: S) -> bool {
    s.as_ref().is_absolute()
}
fn show_slice<S: AsRef<[i32]>>(s: S) -> i32 {
    s.as_ref().iter().sum()
}
fn main() {
    let s = String::from("asref string");
    println!("g1 {}", show_str(s.clone()));
    println!("g2 {}", show_str("literal"));
    println!("g3 {}", show_str(&s));
    println!("bytes {}", show_bytes(s.clone()));
    println!("bytes2 {}", show_bytes(vec![1u8, 2, 3]));
    println!("path {}", show_path("/abs/path"));
    println!("path2 {}", show_path(String::from("rel")));
    println!("path3 {}", show_path(PathBuf::from("/x")));
    println!("slice {}", show_slice(vec![1, 2, 3]));
    println!("slice2 {}", show_slice([4, 5]));
    // direct method calls
    let p: &Path = s.as_ref();
    println!("direct path {:?}", p);
    let b: &[u8] = s.as_ref();
    println!("direct bytes {:?}", b);
    let v = vec![7, 8];
    let sl: &[i32] = v.as_ref();
    println!("direct slice {:?}", sl);
    let bx = Box::new(String::from("boxed"));
    let br: &String = bx.as_ref();
    println!("box asref {}", br);
    let bb: &[u8] = (*bx).as_ref();
    println!("box bytes {:?}", bb);
    // &str's own AsRef<str>
    let lit = "lit";
    let lr: &str = lit.as_ref();
    println!("lit {}", lr);
    println!("done");
}
"#,
        0,
        "g1 12\n\
         g2 7\n\
         g3 12\n\
         bytes 12\n\
         bytes2 3\n\
         path true\n\
         path2 false\n\
         path3 true\n\
         slice 6\n\
         slice2 9\n\
         direct path \"asref string\"\n\
         direct bytes [97, 115, 114, 101, 102, 32, 115, 116, 114, 105, 110, 103]\n\
         direct slice [7, 8]\n\
         box asref boxed\n\
         box bytes [98, 111, 120, 101, 100]\n\
         lit lit\n\
         done\n",
        "",
    );
}

#[test]
fn asref_value_items() {
    assert_both(
        "asref-values",
        r#"fn main() {
    let s = String::from("refval");
    let f = <String as AsRef<str>>::as_ref;
    let r: &str = f(&s);
    println!("asref value fn: {}", r);
    let v = vec![4, 5, 6];
    let g = <Vec<i32> as AsRef<[i32]>>::as_ref;
    let sl: &[i32] = g(&v);
    println!("vec asref value fn: {:?}", sl);
    println!("done");
}
"#,
        0,
        "asref value fn: refval\n\
         vec asref value fn: [4, 5, 6]\n\
         done\n",
        "",
    );
}

/// The `AsMut` function-item shape: the default
/// configuration stops on the shared assignment
/// judgement (a pre-existing stop, unchanged by this
/// tranche); under the MIR sysroot the collected body
/// runs exact.
#[test]
fn asmut_value_items() {
    let src = r#"fn main() {
    let mut v = vec![9, 7, 8];
    let f = <Vec<i32> as AsMut<[i32]>>::as_mut;
    let sl: &mut [i32] = f(&mut v);
    sl.sort();
    println!("vec asmut value fn: {:?}", v);
    let mut b = *b"xy";
    let g = <[u8; 2] as AsMut<[u8]>>::as_mut;
    let s2: &mut [u8] = g(&mut b);
    s2[0] = b'z';
    println!("array asmut value fn: {:?}", b);
    println!("done");
}
"#;
    let dir = temp_dir("asmut-values");
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_stop(
        "asmut-values/default",
        &out,
        "type mismatch in assignment: expected Uint(Usize), found unit",
    );
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_run(
        "asmut-values/mir",
        &out,
        0,
        "vec asmut value fn: [7, 8, 9]\n\
         array asmut value fn: [122, 121]\n\
         done\n",
        "",
    );
}

/// The generic `AsMut` surface: the default
/// configuration stops on the same shared assignment
/// judgement as the function-item shape; the MIR half
/// runs the surface and ends in the std runtime's own
/// `RefCell already borrowed` cleanup panic after the
/// `arr` line (its `Box<[i32]>` line carries a
/// pre-existing value divergence). Both halves are
/// pinned as they stand; neither is an `AsMut` claim
/// effect -- the same halves print with the claim
/// served by the model.
#[test]
fn asmut_shapes_pinned() {
    let src = r#"fn bump<S: AsMut<[i32]>>(mut s: S) -> Vec<i32> {
    for x in s.as_mut().iter_mut() {
        *x += 1;
    }
    s.as_mut().to_vec()
}
fn shout<S: AsMut<str>>(mut s: S) {
    s.as_mut().make_ascii_uppercase();
}
fn main() {
    println!("bump {:?}", bump(vec![1, 2, 3]));
    println!("bump2 {:?}", bump([10, 20]));
    let boxed = Box::new([5, 6]);
    println!("bump3 {:?}", bump(*boxed));
    let mut s = String::from("quiet");
    shout(s.clone());
    let mut owned = String::from("loud");
    {
        let m: &mut str = owned.as_mut();
        m.make_ascii_uppercase();
    }
    println!("owned {}", owned);
    let mut v = vec![1, 2];
    {
        let m: &mut [i32] = v.as_mut();
        m[0] = 42;
    }
    println!("v {:?}", v);
    let mut arr = [1, 2, 3];
    {
        let m: &mut [i32] = arr.as_mut();
        m.reverse();
    }
    println!("arr {:?}", arr);
    let mut bs = Box::new(String::from("bs"));
    {
        let m: &mut String = bs.as_mut();
        m.push('x');
    }
    println!("bs {}", bs);
    println!("done");
}
"#;
    let dir = temp_dir("asmut-shapes");
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_stop(
        "asmut-shapes/default",
        &out,
        "type mismatch in assignment: expected Uint(Usize), found unit",
    );
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_eq!(
        out.status.code(),
        Some(101),
        "guest asmut-shapes/mir should end in the cleanup panic: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout)
            .starts_with("bump [2, 3, 4]\nbump2 [11, 21]\n"),
        "guest asmut-shapes/mir printed the wrong stdout head: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("RefCell already borrowed"),
        "guest asmut-shapes/mir should name the cleanup panic: {}",
        String::from_utf8_lossy(&out.stderr)
    );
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
fn clone_boxed() {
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

/// The shape that blocks the `Clone` retirement: a
/// boxed `String` clone read back through `len`,
/// `capacity` and `as_bytes`. The default
/// configuration stops on the `String::capacity` leaf
/// (the abstract string model tracks no capacity -- a
/// pre-existing model limit, not a clone effect). The
/// MIR half is native-exact as the model serves it;
/// with the bodies served instead, the same guest
/// returned length 1, capacity 1 and the single byte
/// `98` -- the box's length and capacity read as the
/// string's.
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

/// A tuple clone whose middle field is a `String`
/// stops in both configurations on the shared
/// assignment judgement (expected a tuple value,
/// found the ADT the field's clone produced); the
/// model-served configuration stops here too, so the
/// pin is the current behaviour, not a retirement
/// effect.
#[test]
fn clone_tuple_adt_stop() {
    assert_stop_both(
        "clone-tuple-stop",
        r#"fn main() {
    let t = (1, String::from("ab"), 3u8);
    let t2 = t.clone();
    println!("tuple {} {} {}", t2.0, t2.1, t2.2);
    println!("orig {} {} {}", t.0, t.1, t.2);
    println!("done");
}
"#,
        "type mismatch in assignment: expected Tuple([Int(I32), Adt(\"std::string::String\"), Uint(U8)]), found ADT value",
    );
}

/// A `HashMap` clone stops in both configurations on
/// a read through a reference into a freed allocation;
/// pinned as it stands.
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

/// The nested-collection clones: exact in the default
/// configuration; the MIR half stops reading an
/// uninitialized place inside the integer `Display`
/// machinery. The stop is identical with the bodies
/// served (the error moves, the stop stays), which is
/// part of why the `Clone` claim stays.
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
/// configuration (the MIR half stopped on a
/// freed-allocation read with the claim modelled;
/// serving the body cured this one shape, but the
/// claim stays for the `clone_box_string` and
/// composed-place blockers above).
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

/// The `DerefMut` surface the model serves exactly,
/// function items included. This is the shape whose
/// MIR half the retirement experiment broke: with the
/// bodies served, the `String` half printed nothing
/// and ended in the std runtime's `RefCell already
/// borrowed` cleanup panic.
#[test]
fn deref_mut_value_items() {
    assert_both(
        "derefmut-values",
        r#"fn main() {
    let mut v = vec![3, 1, 2];
    let f = <Vec<i32> as std::ops::DerefMut>::deref_mut;
    let sl: &mut [i32] = f(&mut v);
    sl.sort();
    println!("vec deref_mut value fn: {:?}", v);
    let mut s = String::from("abc");
    let g = <String as std::ops::DerefMut>::deref_mut;
    let r: &mut str = g(&mut s);
    r.make_ascii_uppercase();
    println!("string deref_mut value fn: {}", s);
    println!("done");
}
"#,
        0,
        "vec deref_mut value fn: [1, 2, 3]\n\
         string deref_mut value fn: ABC\n\
         done\n",
        "",
    );
}

/// The direct-call form of the same blocker shape.
#[test]
fn deref_mut_direct_string() {
    assert_both(
        "derefmut-direct",
        r#"use std::ops::DerefMut;
fn main() {
    let mut s = String::from("abc");
    s.deref_mut().make_ascii_uppercase();
    println!("string deref_mut direct: {}", s);
    println!("done");
}
"#,
        0,
        "string deref_mut direct: ABC\n\
         done\n",
        "",
    );
}

/// The lock-guard surface: exact in the default
/// configuration; the MIR half stops on the shared
/// field-write judgement inside the guard bodies,
/// identically with the `Deref` claim retired or
/// modelled. Pinned as it stands.
#[test]
fn deref_guards_mir_stop() {
    let src = r#"use std::sync::{Mutex, RwLock};
struct Val(i32);
impl Val {
    fn get(&self) -> i32 {
        self.0
    }
    fn bump(&mut self) {
        self.0 += 1;
    }
}
fn main() {
    let m = Mutex::new(Val(21));
    {
        let mut g = m.lock().unwrap();
        println!("mutex guard {}", g.get());
        g.bump();
        println!("mutex bumped {}", g.get());
    }
    let m2 = Mutex::new(vec![1, 2]);
    {
        let mut g = m2.lock().unwrap();
        g.push(3);
        println!("mutex vec {:?}", *g);
    }
    let rw = RwLock::new(String::from("rwv"));
    {
        let r = rw.read().unwrap();
        println!("rw read {}", r.len());
    }
    {
        let mut w = rw.write().unwrap();
        w.push('!');
        println!("rw write {}", *w);
    }
    println!("done");
}
"#;
    let dir = temp_dir("deref-guards");
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_run(
        "deref-guards/default",
        &out,
        0,
        "mutex guard 21\n\
         mutex bumped 22\n\
         mutex vec [1, 2, 3]\n\
         rw read 3\n\
         rw write rwv!\n\
         done\n",
        "",
    );
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_stop(
        "deref-guards/mir",
        &out,
        "expected tuple or ADT value, found reference",
    );
}

/// A guest's own `Deref` / `DerefMut` impls: exact in
/// the default configuration; the MIR half stops on
/// the same shared field-write judgement. Pinned as
/// it stands.
#[test]
fn deref_guest_mir_stop() {
    let src = r#"use std::ops::{Deref, DerefMut};
struct Wrap<T> {
    inner: T,
    tag: i32,
}
impl<T> Deref for Wrap<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.inner
    }
}
impl<T> DerefMut for Wrap<T> {
    fn deref_mut(&mut self) -> &mut T {
        println!("guest deref_mut runs");
        &mut self.inner
    }
}
fn main() {
    let mut w = Wrap { inner: String::from("wrapped"), tag: 1 };
    w.push_str("+");
    println!("pushed {}", w.inner);
    let mut wn = Wrap { inner: 40i32, tag: 2 };
    *wn += 2;
    println!("num {}", wn.inner);
    let d: &String = w.deref();
    println!("explicit {}", d);
    let dm: &mut String = w.deref_mut();
    dm.push_str("?");
    println!("explicit mut {}", w.inner);
    println!("done");
}
"#;
    let dir = temp_dir("deref-guest");
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_run(
        "deref-guest/default",
        &out,
        0,
        "guest deref_mut runs\n\
         pushed wrapped+\n\
         guest deref_mut runs\n\
         num 42\n\
         explicit wrapped+\n\
         guest deref_mut runs\n\
         explicit mut wrapped+?\n\
         done\n",
        "",
    );
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_stop(
        "deref-guest/mir",
        &out,
        "expected tuple or ADT value, found reference",
    );
}

/// The `String` deref surface: exact in the default
/// configuration; the MIR half prints its first four
/// lines and ends in the std runtime's own
/// `RefCell already borrowed` cleanup panic -- the
/// same ending the model-served configuration shows,
/// so the retirement neither causes nor cures it.
/// Pinned as it stands.
#[test]
fn deref_string_mir_panic() {
    let src = r#"fn main() {
    let mut s = String::from("hello");
    println!("str {} {} {:?}", s.len(), s.to_uppercase(), s.as_bytes());
    println!("find {:?}", s.find('l'));
    println!("starts {} ends {}", s.starts_with("he"), s.ends_with("lo"));
    s.make_ascii_uppercase();
    println!("ascii {}", s);
    let mut bs = Box::new(String::from("inbox"));
    bs.push_str("!");
    println!("box push {}", bs);
    bs.make_ascii_uppercase();
    println!("box ascii {}", bs);
    println!("done");
}
"#;
    let dir = temp_dir("deref-string");
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_run(
        "deref-string/default",
        &out,
        0,
        "str 5 HELLO [104, 101, 108, 108, 111]\n\
         find Some(2)\n\
         starts true ends true\n\
         ascii HELLO\n\
         box push inbox!\n\
         box ascii INBOX!\n\
         done\n",
        "",
    );
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_eq!(
        out.status.code(),
        Some(101),
        "guest deref-string/mir should end in the cleanup panic: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "str 5 HELLO [104, 101, 108, 108, 111]\n\
         find Some(2)\n\
         starts true ends true\n\
         ascii HELLO\n",
        "guest deref-string/mir printed the wrong stdout"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("RefCell already borrowed"),
        "guest deref-string/mir should name the cleanup panic: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The `ToOwned` surface: exact in the default
/// configuration; the MIR half is exact except the
/// `CStr` line, whose `Debug` rendering carries the
/// NUL terminator (the C-string family's pinned
/// remainder). With the bodies served instead, this
/// guest stops outright in the `CStr::to_owned`
/// production -- the measured reason the claim stays.
#[test]
fn toowned_shapes_pinned() {
    let src = r#"use std::borrow::Cow;
use std::ffi::{CStr, CString};
use std::path::Path;
fn own_it<T: ?Sized + std::borrow::ToOwned>(v: &T) -> T::Owned {
    v.to_owned()
}
fn main() {
    let s: &str = "owned string";
    let owned: String = s.to_owned();
    println!("str {}", owned);
    let slice: &[i32] = &[1, 2, 3];
    let v: Vec<i32> = slice.to_owned();
    println!("slice {:?}", v);
    let generic: String = own_it("generic");
    println!("generic {}", generic);
    let gv: Vec<u8> = own_it(&[9u8, 8][..]);
    println!("generic vec {:?}", gv);
    let p: &Path = Path::new("/some/path");
    let pb = p.to_owned();
    println!("path {:?}", pb);
    let arr: &[u8; 3] = &[1, 2, 3];
    let av: [u8; 3] = arr.to_owned();
    println!("arr {:?}", av);
    let av2: Vec<u8> = (&arr[..]).to_owned();
    println!("arr slice {:?}", av2);
    // str to_owned through a Cow consumer
    let cow: Cow<str> = Cow::Borrowed("cowtext");
    let cs: String = cow.as_ref().to_owned();
    println!("cow {}", cs);
    // to_owned inside format machinery (display of borrowed then owned)
    let borrowed = "fmt";
    println!("fmt {}", borrowed.to_owned());
    let cs = CString::new("cstr").unwrap();
    let cref: &CStr = &cs;
    let cowned = cref.to_owned();
    println!("cstr {:?}", cowned);
    // [T]::to_owned with Clone elements
    let ss: &[String] = &[String::from("e1"), String::from("e2")];
    let sv: Vec<String> = ss.to_owned();
    println!("strs {:?}", sv);
    println!("done");
}
"#;
    let dir = temp_dir("toowned-shapes");
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[], &[]);
    assert_run(
        "toowned-shapes/default",
        &out,
        0,
        "str owned string\n\
         slice [1, 2, 3]\n\
         generic generic\n\
         generic vec [9, 8]\n\
         path \"/some/path\"\n\
         arr [1, 2, 3]\n\
         arr slice [1, 2, 3]\n\
         cow cowtext\n\
         fmt fmt\n\
         cstr \"cstr\"\n\
         strs [\"e1\", \"e2\"]\n\
         done\n",
        "",
    );
    let Some(out) = run_mir(&guest) else {
        return;
    };
    assert_run(
        "toowned-shapes/mir",
        &out,
        0,
        "str owned string\n\
         slice [1, 2, 3]\n\
         generic generic\n\
         generic vec [9, 8]\n\
         path \"/some/path\"\n\
         arr [1, 2, 3]\n\
         arr slice [1, 2, 3]\n\
         cow cowtext\n\
         fmt fmt\n\
         cstr \"cstr\\0\"\n\
         strs [\"e1\", \"e2\"]\n\
         done\n",
        "",
    );
}

#[test]
fn toowned_value_items() {
    assert_both(
        "toowned-values",
        r#"fn main() {
    let f = <str as std::borrow::ToOwned>::to_owned;
    let s: String = f("owned-val");
    println!("to_owned value fn: {} len={}", s, s.len());
    let g = <[i32] as std::borrow::ToOwned>::to_owned;
    let v: Vec<i32> = g(&[5, 6, 7]);
    println!("slice to_owned value fn: {:?}", v);
    println!("done");
}
"#,
        0,
        "to_owned value fn: owned-val len=9\n\
         slice to_owned value fn: [5, 6, 7]\n\
         done\n",
        "",
    );
}

/// `to_owned` inside `format!` guests: the shape the
/// registry's own notes flag (the optimized
/// `alloc::fmt::format` body reaches `ToOwned` only
/// through a body-less `FnOnce::call_once`), exact in
/// both configurations as the model serves it.
#[test]
fn toowned_format_guests() {
    assert_both(
        "toowned-fmt",
        r#"fn main() {
    let a = format!("{}-{}", "ab".to_owned(), 42);
    println!("fmt1: {}", a);
    let owned = "middle".to_owned();
    let b = format!("[{}|{:?}]", owned, vec![1, 2].to_owned());
    println!("fmt2: {}", b);
    let c = format!("{:>8}", "pad".to_owned());
    println!("fmt3: {}", c);
    println!("done");
}
"#,
        0,
        "fmt1: ab-42\n\
         fmt2: [middle|[1, 2]]\n\
         fmt3:      pad\n\
         done\n",
        "",
    );
}
