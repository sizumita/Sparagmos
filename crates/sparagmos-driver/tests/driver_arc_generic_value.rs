//! Regression battery for the Arc generic-serving family:
//! `Rc::new` / `Arc::new` taken as function-item values
//! and the layout helper behind `Arc::new_uninit`.
//!
//! Arc serving was keyed to monomorphized direct-call
//! arrivals; generic-form references fell through:
//!
//! * A constructor handed to a combinator as a value
//!   (`Result::map(Arc::new)`, gimli's abbreviation-cache
//!   shape in `tests/run-make/repr128-dwarf`) is keyed by
//!   conversion under its generic definition name
//!   (`std::sync::Arc::<T>::new`), the driver collects no
//!   body for the builtin-owned definition, and the
//!   run-time name fallback refused the kind: the value
//!   call stopped as an unknown function. `RcNew` /
//!   `ArcNew` are now admitted to `runtime_name_fallback`
//!   (their model builds the counted allocation from the
//!   argument value alone, so the fallback serves the
//!   call exactly as a direct call is served).
//!
//! * `Arc::new_uninit` runs the generically kept
//!   `Arc::<T>::allocate_for_layout` body, whose first
//!   call targets the private non-generic helper
//!   `alloc::sync::arcinner_layout_for_value_layout` --
//!   no MIR body is available for it, so conversion
//!   stopped with `Call to
//!   alloc::sync::arcinner_layout_for_value_layout (no
//!   converted body)` (the `tests/run-make/libtest-json`
//!   stop). The helper is now a builtin claim: the fixed
//!   `ArcInner` header layout extended by the argument
//!   layout and padded to the combined alignment.
//!
//! The guest exercises, in one program: both constructors
//! as values through `Result::map` / `Option::map` inside
//! generic functions, an iterator `map(Arc::new)`, a
//! constructor bound to a function pointer, and the
//! uninit allocation path (`new_uninit` + `write` +
//! `assume_init`, including an over-aligned value).
//! Before the fix the program stops
//! at the first value-form call (unknown function,
//! exit 2); with only the fallback half it stops in
//! conversion on the uninit path.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn driver_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_sparagmos-driver"))
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-arc-generic-{}-{tag}",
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

const GUEST: &str = r##"use std::rc::Rc;
use std::sync::Arc;

fn via_result<T>(r: Result<T, ()>) -> Result<Arc<T>, ()> {
    r.map(Arc::new)
}

fn via_option<T>(o: Option<T>) -> Option<Rc<T>> {
    o.map(Rc::new)
}

#[repr(align(16))]
#[derive(Debug, PartialEq)]
struct A16(u64);

fn main() {
    // Value-form constructors through combinators, named
    // from generic bodies.
    let a = via_result(Ok::<i32, ()>(41)).unwrap();
    assert_eq!(*a, 41);
    assert_eq!(Arc::strong_count(&a), 1);

    let r = via_option(Some(7)).unwrap();
    assert_eq!(*r, 7);
    assert_eq!(Rc::strong_count(&r), 1);

    let v: Vec<Arc<i32>> = vec![1, 2, 3].into_iter().map(Arc::new).collect();
    assert_eq!(*v[2], 3);

    let f: fn(i32) -> Arc<i32> = Arc::new;
    let g = f(9);
    assert_eq!(*g, 9);

    // The uninit allocation path: `new_uninit` runs the
    // generically kept `allocate_for_layout` body, whose
    // layout helper has no MIR body of its own.
    let mut un = Arc::new_uninit();
    Arc::get_mut(&mut un).unwrap().write(123);
    let done = unsafe { un.assume_init() };
    assert_eq!(*done, 123);

    // An over-aligned value: the header extension must
    // honour the value's 16-byte alignment.
    let mut un = Arc::new_uninit();
    Arc::get_mut(&mut un).unwrap().write(A16(5));
    let done = unsafe { un.assume_init() };
    assert_eq!(*done, A16(5));

    println!("arc generic serving ok");
}
"##;

const EXPECTED: &str = "arc generic serving ok\n";

#[test]
fn arc_generic_value_and_uninit() {
    let dir = temp_dir("value");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let guest = dir.join("guest.rs");
    std::fs::File::create(&guest)
        .unwrap()
        .write_all(GUEST.as_bytes())
        .unwrap();
    let out = run_driver(&guest, &work, &[]);
    assert_run("default", &out, 0, EXPECTED, "");
}
