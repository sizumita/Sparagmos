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
//!
//! The reference the body receives must denote the pointee
//! itself: when the argument slot holds a reference value (the
//! argument is a `&self` / `&mut self` parameter forwarded to
//! `format!`, as in a `Drop` impl printing `self`), the slot's
//! own reference denotes the slot, and a body projecting its
//! fields through it reads them against the reference value --
//! the stored reference is the one that denotes the pointee,
//! so the receiver is the innermost reference of the chain
//! the slot holds.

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

const DISPLAY_THROUGH_MUT_SELF_IN_DROP_SRC: &str = r#"
use std::fmt;

struct D {
    name: &'static str,
    i: u32,
}

impl fmt::Display for D {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "D({}_{})", self.name, self.i)
    }
}

impl Drop for D {
    fn drop(&mut self) {
        println!("dropping {}", self);
    }
}

fn main() {
    let _d = D { name: "da", i: 7 };
    println!("alive");
}
"#;

#[test]
fn display_body_through_mut_self_in_drop() {
    run_ok(
        "fmt-body-display-mut-self-drop",
        DISPLAY_THROUGH_MUT_SELF_IN_DROP_SRC,
        "alive\ndropping D(da_7)\n",
    );
}

const DEBUG_THROUGH_BORROWED_PARAM_SRC: &str = r#"
#[derive(Debug)]
struct Pair(u32, u32);

fn show(p: &Pair) -> String {
    format!("{:?}", p)
}

fn main() {
    assert_eq!(show(&Pair(3, 4)), "Pair(3, 4)");
    println!("done");
}
"#;

#[test]
fn debug_body_through_borrowed_param() {
    run_ok(
        "fmt-body-debug-borrowed-param",
        DEBUG_THROUGH_BORROWED_PARAM_SRC,
        "done\n",
    );
}

const DISPLAY_THROUGH_BORROWED_SELF_SRC: &str = r#"
use std::fmt;

struct D {
    name: &'static str,
    i: u32,
}

impl fmt::Display for D {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "D({}_{})", self.name, self.i)
    }
}

impl D {
    fn render(&self) -> String {
        format!("{}", self)
    }
}

fn main() {
    assert_eq!(D { name: "da", i: 9 }.render(), "D(da_9)");
    println!("done");
}
"#;

#[test]
fn display_body_through_borrowed_self() {
    run_ok(
        "fmt-body-display-borrowed-self",
        DISPLAY_THROUGH_BORROWED_SELF_SRC,
        "done\n",
    );
}

const DEBUG_CELL_SET_THROUGH_BORROWED_PARAM_SRC: &str = r#"
use std::cell::Cell;
use std::fmt;

struct Foo(Cell<isize>);

impl fmt::Debug for Foo {
    fn fmt(&self, _fmt: &mut fmt::Formatter) -> fmt::Result {
        self.0.set(self.0.get() + 1);
        Ok(())
    }
}

fn show(f: &Foo) {
    println!("{:?}", f);
}

fn main() {
    let f = Foo(Cell::new(0));
    show(&f);
    assert_eq!(f.0.get(), 1);
    println!("done");
}
"#;

#[test]
fn debug_body_cell_set_through_borrowed_param_lands_in_place() {
    run_ok(
        "fmt-body-cell-set-borrowed",
        DEBUG_CELL_SET_THROUGH_BORROWED_PARAM_SRC,
        "\ndone\n",
    );
}
