//! Drop glue of an `option::IntoIter` state (and of the
//! `Once` state wrapping one) -- Issue #513, the
//! `for-loop-lifetime-of-unbound-values` record. The state a
//! converted core body builds (`once`'s body builds
//! `Once { inner: IntoIter { inner: Item { opt } } }`) is the
//! real wrapper layout around the `Option`, but the drop plan
//! was the modelled owned state's (`[elements, cursor]`): its
//! `Each` ran the element's destructor against the `Option`
//! slot itself, variant unchecked. After `next()` took the
//! element out, dropping the iterator called the element's
//! destructor a second time, against the `None` value -- the
//! run stopped in the destructor's first field read with
//! "type mismatch in assignment: expected Ref(Cell), found
//! ADT value". Each fixture runs end to end through
//! `sparagmos-driver run` and pins the exact stdout.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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

fn run_driver(src: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(src)
        .arg("--edition")
        .arg("2021")
        .env("RUSTC_BOOTSTRAP", "1")
        .output()
        .expect("failed to run sparagmos-driver")
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-once-drop-glue-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

fn assert_run(tag: &str, src: &str, expected_stdout: &str) {
    let dir = temp_dir(tag);
    let src = fixture(&dir, "prog.rs", src);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "program must run to completion; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        expected_stdout,
        "stdout must match the native run"
    );
}

const FLAG_PRELUDE: &str = r#"
use std::cell::Cell;

struct Flag<'a>(&'a Cell<bool>);

impl<'a> Drop for Flag<'a> {
    fn drop(&mut self) {
        self.0.set(false)
    }
}
"#;

/// The target record's shape: a `Flag` yielded by
/// `iter::once` in a for loop, bound and unbound. The flag
/// must be alive in the loop body and dead after it -- the
/// second assertion is the one the broken glue failed, when
/// the loop iterator's own drop re-ran `Flag::drop` against
/// the taken state's `None`.
#[test]
fn for_loop_over_once_drops_flag_once() {
    assert_run(
        "for-loop-once",
        &format!(
            r#"{FLAG_PRELUDE}
fn main() {{
    let alive2 = Cell::new(true);
    for _i in std::iter::once(Flag(&alive2)) {{
        assert_eq!(alive2.get(), true);
    }}
    assert_eq!(alive2.get(), false);

    let alive = Cell::new(true);
    for _ in std::iter::once(Flag(&alive)) {{
        assert_eq!(alive.get(), true);
    }}
    assert_eq!(alive.get(), false);
    println!("ok");
}}
"#
        ),
        "ok\n",
    );
}

/// The taken `Once`, dropped explicitly after its element:
/// the element's destructor runs for the element, and the
/// iterator's drop runs nothing.
#[test]
fn once_drop_after_next() {
    assert_run(
        "once-drop-after-next",
        &format!(
            r#"{FLAG_PRELUDE}
fn main() {{
    let alive = Cell::new(true);
    let mut it = std::iter::once(Flag(&alive));
    let x = it.next();
    println!("first some={{}} alive={{}}", x.is_some(), alive.get());
    drop(x);
    println!("after drop x alive={{}}", alive.get());
    drop(it);
    println!("after drop it alive={{}}", alive.get());
}}
"#
        ),
        "first some=true alive=true\nafter drop x alive=false\nafter drop it alive=false\n",
    );
}

/// A `Once` dropped with its element still inside: the
/// element's destructor runs, once, from the real layout's
/// `Some` payload.
#[test]
fn once_drop_without_next() {
    assert_run(
        "once-drop-without-next",
        &format!(
            r#"{FLAG_PRELUDE}
fn main() {{
    let alive = Cell::new(true);
    let it = std::iter::once(Flag(&alive));
    drop(it);
    println!("alive={{}}", alive.get());
}}
"#
        ),
        "alive=false\n",
    );
}

/// The same two shapes through `next_back` (the back step
/// takes through the same wrapper chain).
#[test]
fn once_drop_after_next_back() {
    assert_run(
        "once-drop-after-next-back",
        &format!(
            r#"{FLAG_PRELUDE}
fn main() {{
    let alive = Cell::new(true);
    let mut it = std::iter::once(Flag(&alive));
    let y = it.next_back();
    println!("some={{}} alive={{}}", y.is_some(), alive.get());
    drop(y);
    drop(it);
    println!("alive={{}}", alive.get());
}}
"#
        ),
        "some=true alive=true\nalive=false\n",
    );
}

/// An `option::IntoIter` the builtin built (the modelled
/// owned state) still drops its unyielded element, and drops
/// nothing after the element was taken: the shape dispatch
/// keeps both state forms exact.
#[test]
fn option_into_iter_drop_shapes() {
    assert_run(
        "option-into-iter-drop",
        &format!(
            r#"{FLAG_PRELUDE}
fn main() {{
    let alive = Cell::new(true);
    let it = Some(Flag(&alive)).into_iter();
    drop(it);
    println!("untaken alive={{}}", alive.get());

    let alive2 = Cell::new(true);
    let mut it2 = Some(Flag(&alive2)).into_iter();
    let x = it2.next();
    drop(x);
    println!("taken alive={{}}", alive2.get());
    drop(it2);
    println!("done");
}}
"#
        ),
        "untaken alive=false\ntaken alive=false\ndone\n",
    );
}
