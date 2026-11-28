//! Run-mode tests for a guest `fmt` body that writes through
//! `&self`: the modelled formatting path reads the argument's
//! pointee out of its place to format it, and the body must run
//! against the argument's own reference so interior-mutability
//! writes (`Cell`/`RefCell` under `&self`) land in the guest's
//! storage. Running the body against a reference to the detached
//! read copy stopped the write with "type mismatch in
//! assignment: expected mutable place, found constant aggregate"
//! (the shape `tests/ui/fmt/debug-single-call.rs` pins: a
//! `Debug` impl that sets a `Cell` exactly once per formatting).

use super::run_ok;

const DEBUG_CELL_SET_SRC: &str = r#"
use std::cell::Cell;
use std::fmt;

struct Foo(Cell<isize>);

impl fmt::Debug for Foo {
    fn fmt(&self, _fmt: &mut fmt::Formatter) -> fmt::Result {
        let Foo(ref f) = *self;
        assert_eq!(f.get(), 0);
        f.set(1);
        Ok(())
    }
}

fn main() {
    let mut f = Foo(Cell::new(0));
    println!("{:?}", f);
    let Foo(ref mut f) = f;
    assert_eq!(f.get(), 1);
    println!("done");
}
"#;

#[test]
fn debug_body_cell_set_through_self_lands_in_place() {
    run_ok("fmt-body-cell-set", DEBUG_CELL_SET_SRC, "\ndone\n");
}

const DEBUG_REFCELL_PUSH_SRC: &str = r#"
use std::cell::RefCell;
use std::fmt;

struct Log(RefCell<Vec<i32>>);

impl fmt::Debug for Log {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        self.0.borrow_mut().push(7);
        write!(f, "logged")
    }
}

fn main() {
    let log = Log(RefCell::new(Vec::new()));
    println!("{:?}", log);
    assert_eq!(*log.0.borrow(), vec![7]);
    println!("done");
}
"#;

#[test]
fn debug_body_refcell_push_through_self_lands_in_place() {
    run_ok("fmt-body-refcell-push", DEBUG_REFCELL_PUSH_SRC, "logged\ndone\n");
}

const DISPLAY_CELL_SET_SRC: &str = r#"
use std::cell::Cell;
use std::fmt;

struct Counter(Cell<i32>);

impl fmt::Display for Counter {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        self.0.set(self.0.get() + 1);
        write!(f, "{}", self.0.get())
    }
}

fn main() {
    let c = Counter(Cell::new(41));
    println!("{}", c);
    assert_eq!(c.0.get(), 42);
    println!("done");
}
"#;

#[test]
fn display_body_cell_set_through_self_lands_in_place() {
    run_ok("fmt-body-display-cell", DISPLAY_CELL_SET_SRC, "42\ndone\n");
}

const DEBUG_CELL_SET_THREADED_SRC: &str = r#"
use std::cell::Cell;
use std::{fmt, thread};

struct Foo(Cell<isize>);

impl fmt::Debug for Foo {
    fn fmt(&self, _fmt: &mut fmt::Formatter) -> fmt::Result {
        let Foo(ref f) = *self;
        assert_eq!(f.get(), 0);
        f.set(1);
        Ok(())
    }
}

pub fn main() {
    thread::spawn(move || {
        let mut f = Foo(Cell::new(0));
        println!("{:?}", f);
        let Foo(ref mut f) = f;
        assert_eq!(f.get(), 1);
    })
    .join()
    .ok()
    .unwrap();
    println!("done");
}
"#;

#[test]
fn debug_body_cell_set_in_spawned_thread() {
    run_ok(
        "fmt-body-cell-thread",
        DEBUG_CELL_SET_THREADED_SRC,
        "\ndone\n",
    );
}
