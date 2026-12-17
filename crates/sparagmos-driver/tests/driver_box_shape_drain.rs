//! Draining a `Vec` held in an enum-variant field of a
//! struct whose other field is a one-field `Box` wrapper:
//! the run-make shape behind the rust-lld recipes, whose
//! recipes parse linker output with `regex-syntax` and
//! drop `Hir` values -- a two-field struct whose first
//! field is an enum holding a `Vec` of the struct itself
//! and whose second field is a one-field struct wrapping
//! a `Box`.
//!
//! The drain body's `from_raw_parts` slice reaches
//! `Iter::new`'s fat-to-thin `as_ptr` cast, which asks
//! whether the fat base (the vector's buffer pointer,
//! ending in its element-0 step) already denotes the
//! first element or denotes the sequence's storage. That
//! judgement reads the element value against the element
//! type's recorded shape (`value_matches_adt_shape`): the
//! declared record for `Box` carries two fields (the
//! pointer and the allocator), but the model's box value
//! is the pointer alone in a one-field aggregate, so the
//! shape check failed for every struct holding a `Box`
//! field, the storage judgement fell back to counting
//! the element's fields (two fields against a two-element
//! slice: a coincidence), and the cast appended a second
//! element step to a base that already denoted element
//! zero. The drain then read the element's own fields as
//! the slice's elements -- the first drained "element"
//! was the node's kind, the second its props -- and the
//! drop of the reconstructed node stopped with
//! `unsupported terminator: Drop` (plan fields 2, value
//! items 1).
//!
//! These tests pin the shape judgement end to end: the
//! guests drain a vector out of an enum-variant field of
//! a box-holding struct and use the drained elements.

use std::process::Command;

/// The Hir-shaped guest: a two-field node (an enum kind
/// holding a `Vec` of nodes, and a props field wrapping a
/// `Box`), dropped by the iterative stack dance the real
/// `Hir::drop` performs -- `mem::replace` the root into a
/// stack vector, pop and drain each concat node's
/// children onto the stack, drop every popped node.
const DANCE_SRC: &str = r#"
use std::mem;

struct Inner { a: u64, b: u64 }
struct Props(Box<Inner>);

enum Kind {
    Empty,
    Concat(Vec<Node>),
    Leaf(u32),
}

struct Node {
    kind: Kind,
    props: Props,
}

impl Node {
    fn empty() -> Node {
        Node { kind: Kind::Empty, props: Props(Box::new(Inner { a: 0, b: 0 })) }
    }
    fn leaf(n: u32) -> Node {
        Node { kind: Kind::Leaf(n), props: Props(Box::new(Inner { a: n as u64, b: 1 })) }
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        match self.kind {
            Kind::Empty | Kind::Leaf(_) => return,
            Kind::Concat(ref x) if x.is_empty() => return,
            _ => {}
        }
        let mut stack = vec![mem::replace(self, Node::empty())];
        while let Some(mut expr) = stack.pop() {
            match expr.kind {
                Kind::Empty | Kind::Leaf(_) => {}
                Kind::Concat(ref mut x) => {
                    stack.extend(x.drain(..));
                }
            }
        }
    }
}

fn main() {
    let tree = Node {
        kind: Kind::Concat(vec![
            Node::leaf(1),
            Node { kind: Kind::Concat(vec![Node::leaf(2), Node::leaf(3)]), props: Props(Box::new(Inner { a: 9, b: 9 })) },
            Node::leaf(4),
        ]),
        props: Props(Box::new(Inner { a: 7, b: 7 })),
    };
    drop(tree);
    println!("dance-done");
}
"#;

/// The direct drain read: the drained elements themselves
/// are inspected, so a misread element fails on its own
/// values, not only at its drop.
const DRAIN_READ_SRC: &str = r#"
struct Inner { a: u64, b: u64 }
struct Props(Box<Inner>);

enum Kind {
    Empty,
    Concat(Vec<Node>),
    Leaf(u32),
}

struct Node {
    kind: Kind,
    props: Props,
}

impl Node {
    fn leaf(n: u32) -> Node {
        Node { kind: Kind::Leaf(n), props: Props(Box::new(Inner { a: n as u64, b: 1 })) }
    }
}

fn main() {
    let mut tree = Node {
        kind: Kind::Concat(vec![Node::leaf(2), Node::leaf(3)]),
        props: Props(Box::new(Inner { a: 7, b: 7 })),
    };
    match tree.kind {
        Kind::Concat(ref mut x) => {
            let mut ys: Vec<Node> = Vec::new();
            ys.extend(x.drain(..));
            let mut total = 0u64;
            while let Some(y) = ys.pop() {
                total += y.props.0.a;
            }
            println!("total={total}");
        }
        _ => println!("not concat"),
    }
    println!("drain-read-done");
}
"#;

/// The control guest: the same field-nested vector drain
/// over an element type with no `Box` field -- its shape
/// check always matched, so this passed before the fix as
/// well and must keep passing.
const CONTROL_SRC: &str = r#"
enum Kind {
    Empty,
    Concat(Vec<Node>),
    Leaf(u32),
}

struct Node {
    kind: Kind,
    weight: u64,
}

impl Node {
    fn leaf(n: u32) -> Node {
        Node { kind: Kind::Leaf(n), weight: n as u64 }
    }
}

fn main() {
    let mut tree = Node {
        kind: Kind::Concat(vec![Node::leaf(2), Node::leaf(3)]),
        weight: 7,
    };
    match tree.kind {
        Kind::Concat(ref mut x) => {
            let mut ys: Vec<Node> = Vec::new();
            ys.extend(x.drain(..));
            let mut total = 0u64;
            while let Some(y) = ys.pop() {
                total += y.weight;
            }
            println!("total={total}");
        }
        _ => println!("not concat"),
    }
    println!("control-done");
}
"#;

fn run_guest(name: &str, src: &str) -> (String, String, Option<i32>) {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-box-shape-drain-{name}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let main_src = dir.join("main.rs");
    std::fs::write(&main_src, src).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_sparagmos-driver"))
        .arg("run")
        .arg(&main_src)
        .arg("--edition")
        .arg("2021")
        // The defect lives in the default configuration;
        // a MIR sysroot changes the drain's execution
        // route and would mask it.
        .env_remove("SPARAGMOS_MIR_SYSROOT")
        .output()
        .expect("failed to run sparagmos-driver");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code(),
    )
}

#[test]
fn hir_shaped_drop_dance_drains_whole_nodes() {
    let (stdout, stderr, code) = run_guest("dance", DANCE_SRC);
    assert_eq!(
        code,
        Some(0),
        "the Hir-shaped drop dance must execute; stderr={stderr}"
    );
    assert_eq!(stdout, "dance-done\n");
}

#[test]
fn drain_of_variant_field_vec_reads_whole_elements() {
    let (stdout, stderr, code) = run_guest("drainread", DRAIN_READ_SRC);
    assert_eq!(
        code,
        Some(0),
        "drained elements of a variant-field vector must read whole; stderr={stderr}"
    );
    assert_eq!(stdout, "total=5\ndrain-read-done\n");
}

#[test]
fn drain_of_variant_field_vec_without_box_field_still_reads_whole_elements() {
    let (stdout, stderr, code) = run_guest("control", CONTROL_SRC);
    assert_eq!(
        code,
        Some(0),
        "the no-Box control drain must execute; stderr={stderr}"
    );
    assert_eq!(stdout, "total=5\ncontrol-done\n");
}
