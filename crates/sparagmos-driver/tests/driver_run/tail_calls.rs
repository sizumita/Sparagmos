use super::{fixture, run_driver, temp_dir};

// ----- rewritten tail calls (`become`) execute by frame replacement
// (tests/ui/explicit-tail-calls/recursion-etc.rs and drop-order.rs)

const TAIL_COUNT_SRC: &str = r#"
#![expect(incomplete_features)]
#![feature(explicit_tail_calls)]

use std::hint::black_box;

pub fn count(curr: u64, top: u64) -> u64 {
    if black_box(curr) >= top {
        curr
    } else {
        become count(curr + 1, top)
    }
}

fn main() {
    println!("{}", count(0, black_box(1000000)));
}
"#;

#[test]
fn run_mode_deep_tail_recursion_completes() {
    // A `become` chain a million calls deep: the driver's
    // tail-call rewrite turns each `become` into a call into the
    // return place with a bare-return continuation, and the
    // interpreter executes that shape by replacing the current
    // frame, so the chain runs in constant frame depth and
    // stack charge. Executed as ordinary stacked calls it dies
    // against the stack budget long before finishing (the
    // record's native run prints the count and exits 0).
    let dir = temp_dir("tail-count");
    let src = fixture(&dir, "case.rs", TAIL_COUNT_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "deep tail recursion must complete; stderr={stderr}"
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "1000000\n");
}

const TAIL_DROP_ORDER_SRC: &str = r#"
#![expect(incomplete_features)]
#![feature(explicit_tail_calls)]

use std::cell::RefCell;

struct DropCounter<'a>(u8, &'a RefCell<Vec<u8>>);

impl Drop for DropCounter<'_> {
    fn drop(&mut self) {
        self.1.borrow_mut().push(self.0);
    }
}

fn tail_recursive(n: u8, order: &RefCell<Vec<u8>>) {
    if n >= 128 {
        return;
    }
    let _local = DropCounter(n, order);
    become tail_recursive(n + 1, order)
}

fn main() {
    let counter = RefCell::new(Vec::new());
    tail_recursive(0, &counter);
    assert_eq!(counter.into_inner(), (0..128).collect::<Vec<u8>>());
}
"#;

#[test]
fn run_mode_tail_call_drop_order_is_forward() {
    // The local alive across a `become` drops before the
    // tail-called invocation runs (the body's drop schedule
    // precedes the rewritten call), so the counters land in
    // forward order -- the same order the frame replacement
    // must preserve (a stacked call would observe the reverse
    // order, as the record's `simply_recursive` control does).
    let dir = temp_dir("tail-drop-order");
    let src = fixture(&dir, "case.rs", TAIL_DROP_ORDER_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "tail-call drop order must hold; stderr={stderr}"
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "");
}
