//! `Cell` / `RefCell` served by std's own MIR, end to end:
//! with a MIR sysroot configured (`--mir-sysroot`), the cell
//! family's builtin claims (`Cell::new` / `get` / `set` /
//! `replace` / `into_inner`, `RefCell::new` / `borrow` /
//! `borrow_mut` / `try_borrow` / `try_borrow_mut` /
//! `get_mut` / `replace` / `as_ptr`) are retired, so the real
//! bodies — field accesses over the real `UnsafeCell` +
//! borrow-flag layout — are converted from the sysroot's MIR
//! and executed by the interpreter. `Ref` / `RefMut` drops
//! release the flag through the real guard bodies, and the
//! borrow-conflict panics raise through the real
//! `panic_already_mutably_borrowed` leaf, whose `BorrowError`
//! payload the structural fmt engine renders.
//!
//! The MIR sysroot is a host artifact, not a repo one: the
//! tests locate it through `SPARAGMOS_MIR_SYSROOT`, falling
//! back to `~/sysroot-mir-1.100.0-rel`, and skip when it is
//! absent (CI has none, and its behaviour must stay the
//! default one). The default-configuration tests at the end
//! need no sysroot and always run.
//!
//! One shape is excluded as a retirement-exposed remainder:
//! formatting a `Ref` / `RefMut` guard itself (`Display` /
//! `Debug`) through the converted fmt bodies, while the
//! cell's value still sits in the form aggregate
//! construction stored (the `UnsafeCell` as a one-field
//! wrapper aggregate at its place). The converted bodies
//! read the guard's value through the inlined `NonNull`
//! deref, which denotes the `UnsafeCell` place itself, and
//! misread the wrapper as the value; the modelled guard's
//! deeper spelling made that route work by construction.
//! Pointer writes through the same place (`replace`,
//! `borrow_mut` mutation) store the bare value there, and
//! guards over it format correctly, as do scalar pointees
//! and every codec-mediated read. The structural fmt
//! engine's guard forwarding (panic payloads, modelled
//! consumers) normalizes the spelling and is pinned below.
//!
//! Two further shapes stay excluded, broken identically
//! before this retirement on pristine main (both
//! configurations):
//! writing a `String` field through a `RefMut` deref
//! (`*s.borrow_mut() += "!"` stops on a field write through
//! a reference), and dropping a guard of a one-element
//! `Vec<RefCell<T>>` (the borrow-flag read misreads the
//! flag's denomination through the one-element element
//! block). A third default-configuration-only defect: the
//! modelled `Cell::set` does not drop the replaced value;
//! the real body under the MIR sysroot does.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Fixture directories this test process created under the
/// system temp directory, removed when the process exits.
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
        "sparagmos-driver-cell-refcell-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

/// The MIR sysroot to test against, when this host has one.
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

fn run_driver(src: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .args(extra)
        .output()
        .expect("failed to run sparagmos-driver")
}

/// Run `src` under the MIR sysroot and require success with
/// exactly `expected` on stdout. Skips (returns) when the
/// host has no MIR sysroot.
fn assert_mir_output(tag: &str, src: &str, expected: &str) {
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &["--mir-sysroot", sysroot.to_str().unwrap()]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "guest {tag} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "guest {tag} printed the wrong text"
    );
}

/// Run `src` under the MIR sysroot and require the guest
/// panic exit code (101) with `expected` as the panic
/// message line on stderr. Skips when the host has no MIR
/// sysroot.
fn assert_mir_panic(tag: &str, src: &str, expected: &str) {
    let Some(sysroot) = mir_sysroot() else {
        return;
    };
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &["--mir-sysroot", sysroot.to_str().unwrap()]);
    assert_eq!(
        out.status.code(),
        Some(101),
        "guest {tag} did not panic: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.lines().any(|line| line == expected),
        "guest {tag} panic message mismatch: {stderr}"
    );
}

/// Run `src` with no MIR sysroot and require success with
/// exactly `expected` on stdout. Always runs.
fn assert_default_output(tag: &str, src: &str, expected: &str) {
    let dir = temp_dir(tag);
    let guest = fixture(&dir, "guest.rs", src);
    let out = run_driver(&guest, &[]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "guest {tag} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected,
        "guest {tag} printed the wrong text"
    );
}

#[test]
fn mir_cell_scalar_ops() {
    assert_mir_output(
        "cell-scalar",
        r#"use std::cell::Cell;
fn main() {
    let c = Cell::new(std::hint::black_box(3));
    println!("get {}", c.get());
    c.set(4);
    println!("after set {}", c.get());
    let old = c.replace(9);
    println!("replace old {} now {}", old, c.get());
    println!("into_inner {}", c.into_inner());
    let a = Cell::new(1);
    let b = Cell::new(2);
    a.swap(&b);
    println!("swap {} {}", a.get(), b.get());
    let t = Cell::new(String::from("x"));
    let taken = t.take();
    println!("take {taken} rest {:?}", t.into_inner());
}
"#,
        "get 3\nafter set 4\nreplace old 4 now 9\ninto_inner 9\nswap 2 1\ntake x rest \"\"\n",
    );
}

#[test]
fn mir_cell_string_and_nested() {
    assert_mir_output(
        "cell-string",
        r#"use std::cell::Cell;
struct Wrap { c: Cell<i32>, name: Cell<String> }
fn main() {
    let w = Wrap { c: Cell::new(1), name: Cell::new(String::from("a")) };
    w.c.set(2);
    let old = w.name.replace(String::from("b"));
    println!("wrap {} {} {old}", w.c.get(), w.name.take());
    let v = vec![Cell::new(1), Cell::new(2), Cell::new(3)];
    v[1].set(20);
    println!("vec {} {} {}", v[0].get(), v[1].get(), v[2].get());
}
"#,
        "wrap 2 b a\nvec 1 20 3\n",
    );
}

#[test]
fn mir_refcell_borrow_and_flag_release() {
    assert_mir_output(
        "refcell-borrow",
        r#"use std::cell::RefCell;
fn main() {
    let r = RefCell::new(vec![1, 2, 3]);
    println!("borrow {:?}", r.borrow());
    {
        let mut g = r.borrow_mut();
        g.push(4);
        g[0] = 9;
    }
    println!("after mut {:?}", r.borrow());
    {
        let g = r.borrow();
        println!("read [0] via guard {}", g[0]);
    }
    let mut g2 = r.borrow_mut();
    *g2.get_mut(1).unwrap() = 7;
    drop(g2);
    println!("final {:?}", r.borrow());
}
"#,
        "borrow [1, 2, 3]\nafter mut [9, 2, 3, 4]\nread [0] via guard 9\nfinal [9, 7, 3, 4]\n",
    );
}

#[test]
fn mir_refcell_try_borrow_and_errors() {
    assert_mir_output(
        "refcell-try",
        r#"use std::cell::RefCell;
fn main() {
    let r = RefCell::new(1);
    println!("try ok {}", r.try_borrow().is_ok());
    let e1;
    let e2;
    {
        let _g = r.borrow_mut();
        e1 = r.try_borrow().err().unwrap();
        e2 = r.try_borrow_mut().err().unwrap();
        println!("try mut while mut {}", r.try_borrow_mut().is_err());
    }
    println!("err display: {}", e1);
    println!("errm display: {}", e2);
    println!("err debug: {:?}", e1);
    println!("after drop {}", r.try_borrow().is_ok());
}
"#,
        "try ok true\ntry mut while mut true\nerr display: RefCell already mutably borrowed\nerrm display: RefCell already borrowed\nerr debug: BorrowError\nafter drop true\n",
    );
}

#[test]
fn mir_refcell_get_mut_replace_as_ptr() {
    assert_mir_output(
        "refcell-getmut",
        r#"use std::cell::RefCell;
fn main() {
    let mut r = RefCell::new(10);
    *r.get_mut() += 5;
    println!("get_mut {}", r.into_inner());
    let r2 = RefCell::new(String::from("a"));
    let old = r2.replace(String::from("b"));
    println!("replace {old} {}", r2.borrow());
    let r3 = RefCell::new(41);
    let p = r3.as_ptr();
    unsafe { *p += 1; }
    println!("as_ptr {}", r3.borrow());
    let mut v = RefCell::new(vec![1, 2]);
    v.get_mut().push(3);
    println!("vec get_mut {:?}", v.borrow());
}
"#,
        "get_mut 15\nreplace a b\nas_ptr 42\nvec get_mut [1, 2, 3]\n",
    );
}

#[test]
fn mir_refcell_map_and_nested() {
    assert_mir_output(
        "refcell-map",
        r#"use std::cell::{Ref, RefCell, RefMut};
struct Wrap { r: RefCell<Vec<i32>> }
fn main() {
    let w = Wrap { r: RefCell::new(vec![5, 6]) };
    {
        let g = Ref::map(w.r.borrow(), |v| &v[1]);
        println!("map {}", *g);
    }
    {
        let mut g = RefMut::map(w.r.borrow_mut(), |v| &mut v[0]);
        *g = 50;
    }
    println!("after map mut {:?}", w.r.borrow());
    let v = vec![RefCell::new(1), RefCell::new(2), RefCell::new(3)];
    *v[2].borrow_mut() += 30;
    println!("vec elem {} {} {}", v[0].borrow(), v[1].borrow(), v[2].borrow());
}
"#,
        "map 6\nafter map mut [50, 6]\nvec elem 1 2 33\n",
    );
}

#[test]
fn mir_refcell_rc_and_thread_local() {
    assert_mir_output(
        "refcell-rc-tls",
        r#"use std::cell::{Cell, RefCell};
use std::rc::Rc;
thread_local! {
    static TL: Cell<i32> = Cell::new(7);
    static TR: RefCell<Vec<i32>> = RefCell::new(vec![1]);
}
fn main() {
    TL.with(|c| { c.set(8); });
    TL.with(|c| println!("tl cell {}", c.get()));
    TR.with(|r| { r.borrow_mut().push(2); println!("tl ref {:?}", r.borrow()); });
    let rc = Rc::new(RefCell::new(vec![1]));
    rc.borrow_mut().push(2);
    *rc.borrow_mut().get_mut(0).unwrap() = 5;
    println!("rc {:?}", rc.borrow());
}
"#,
        "tl cell 8\ntl ref [1, 2]\nrc [5, 2]\n",
    );
}

#[test]
fn mir_cell_set_drops_old_value() {
    assert_mir_output(
        "cell-set-drop",
        r#"use std::cell::{Cell, RefCell};
use std::rc::Rc;
struct DropLog(Rc<RefCell<Vec<&'static str>>>, &'static str);
impl Drop for DropLog {
    fn drop(&mut self) { self.0.borrow_mut().push(self.1); }
}
fn main() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let cc = Cell::new(DropLog(log.clone(), "old"));
    cc.set(DropLog(log.clone(), "new"));
    println!("after set {:?}", log.borrow());
    drop(cc);
    println!("after drop {:?}", log.borrow());
    let log2 = Rc::new(RefCell::new(Vec::new()));
    {
        let cell = RefCell::new(DropLog(log2.clone(), "value"));
        { let _g = cell.borrow(); }
        drop(cell);
    }
    println!("guard then drop {:?}", log2.borrow());
}
"#,
        "after set [\"old\"]\nafter drop [\"old\", \"new\"]\nguard then drop [\"value\"]\n",
    );
}

#[test]
fn mir_refcell_borrow_panics() {
    assert_mir_panic(
        "panic-borrow",
        r#"use std::cell::RefCell;
fn main() {
    let r = RefCell::new(1);
    let _g = r.borrow_mut();
    let _h = r.borrow();
}
"#,
        "RefCell already mutably borrowed",
    );
    assert_mir_panic(
        "panic-borrow-mut",
        r#"use std::cell::RefCell;
fn main() {
    let r = RefCell::new(1);
    let _g = r.borrow();
    let _h = r.borrow_mut();
}
"#,
        "RefCell already borrowed",
    );
    // A guard value formatted into a panic payload rides
    // the structural fmt engine, whose guard forwarding
    // normalizes the body-built guard's spelling.
    assert_mir_panic(
        "panic-guard-payload",
        r#"use std::cell::RefCell;
fn main() {
    let r = RefCell::new(vec![1, 2, 3]);
    panic!("guard is {:?}", r.borrow());
}
"#,
        "guard is [1, 2, 3]",
    );
}

#[test]
fn default_cell_refcell_controls() {
    assert_default_output(
        "default-scalar",
        r#"use std::cell::{Cell, RefCell};
fn main() {
    let c = Cell::new(3);
    c.set(4);
    println!("cell {}", c.replace(9));
    let r = RefCell::new(vec![1, 2, 3]);
    r.borrow_mut().push(4);
    println!("refcell {:?}", r.borrow());
    println!("try {}", r.try_borrow().is_ok());
}
"#,
        "cell 4\nrefcell [1, 2, 3, 4]\ntry true\n",
    );
    assert_default_output(
        "default-try-errors",
        r#"use std::cell::RefCell;
fn main() {
    let r = RefCell::new(1);
    let e1;
    {
        let _g = r.borrow_mut();
        e1 = r.try_borrow().err().unwrap();
    }
    println!("err display: {}", e1);
}
"#,
        "err display: RefCell already mutably borrowed\n",
    );
}
#[test]
fn mir_refcell_guard_formatting() {
    // Formatting a guard itself through the converted fmt
    // bodies: the guard's value pointer denotes the cell's
    // `UnsafeCell` place (the wrapper-only denotation the
    // transmute that forms the guard's `NonNull` keeps), and
    // the pointee is a `String` held in its data form, so the
    // dereference entry must judge the wrapper by that
    // collapsed payload form. Before that judgement the walk
    // entered the string's buffer chain at the wrapper
    // position and the format read a fabricated buffer (the
    // guest stopped, or panicked `RefCell already borrowed`
    // from the stdout cleanup at exit).
    assert_mir_output(
        "mir-guard-display",
        r#"use std::cell::RefCell;
fn main() {
    let c = RefCell::new(String::from("hello"));
    let b = c.borrow();
    println!("[{}] {}", b, b.len());
}
"#,
        "[hello] 5\n",
    );
    assert_mir_output(
        "mir-guard-mut-display",
        r#"use std::cell::RefCell;
fn main() {
    let c = RefCell::new(String::from("hello"));
    let b = c.borrow_mut();
    println!("[{}]", b);
}
"#,
        "[hello]\n",
    );
    assert_mir_output(
        "mir-guard-debug",
        r#"use std::cell::RefCell;
fn main() {
    let c = RefCell::new(String::from("hello"));
    let b = c.borrow();
    println!("[{:?}]", b);
}
"#,
        "[\"hello\"]\n",
    );
    assert_mir_output(
        "mir-guard-clone-display",
        r#"use std::cell::RefCell;
fn main() {
    let c = RefCell::new(String::from("hello"));
    let b = c.borrow();
    let b2 = std::cell::Ref::clone(&b);
    println!("[{}]", b2);
}
"#,
        "[hello]\n",
    );
    assert_mir_output(
        "mir-guard-display-via-fn",
        r#"use std::cell::RefCell;
fn show<T: std::fmt::Display>(x: &T) { println!("[{}]", x); }
fn main() {
    let c = RefCell::new(String::from("hello"));
    let b = c.borrow();
    show(&b);
}
"#,
        "[hello]\n",
    );
    assert_mir_output(
        "mir-guard-format-string",
        r#"use std::cell::RefCell;
fn main() {
    let c = RefCell::new(String::from("hello"));
    let b = c.borrow();
    let s = format!("[{}]", b);
    println!("{}", s);
}
"#,
        "[hello]\n",
    );
    // The same guard over a vector: the payload is the
    // vector's aggregate form, the entry's original evidence.
    assert_mir_output(
        "mir-guard-vec-display",
        r#"use std::cell::RefCell;
fn main() {
    let c = RefCell::new(vec![1, 2, 3]);
    let b = c.borrow();
    println!("{:?}", b);
}
"#,
        "[1, 2, 3]\n",
    );
}
