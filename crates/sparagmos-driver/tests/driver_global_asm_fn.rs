//! Bodies synthesized for functions defined by `global_asm!`
//! (Refs #513): build small fixture programs in a temp dir,
//! execute them with `sparagmos-driver run`, and check the
//! exit-code contract (0 = normal termination, 101 = guest
//! panic, 2 = could not convert/execute, with the reason on
//! stderr).
//!
//! A function defined by a `global_asm!` block has no MIR body:
//! before the fix, an asm `call` to it stopped with
//! "unknown function" and a direct call with "Call to .. (no
//! converted body)". The converter now synthesizes a
//! naked-shaped body from the segment of the item's template
//! under the label naming the function — the segment after a
//! `sym` operand's placeholder label, or after the literal
//! label an extern declaration's link symbol names.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Fixture directories this test process created under the
/// system temp directory, removed when the process exits.
static SCRATCH_DIRS: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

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
        .output()
        .expect("failed to run sparagmos-driver")
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sparagmos-driver-global-asm-fn-{}-{tag}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    register_scratch_dir(&dir);
    dir
}

fn run_ok(tag: &str, name: &str, src: &str) -> String {
    let dir = temp_dir(tag);
    let path = fixture(&dir, name, src);
    let out = run_driver(&path);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "fixture must run to completion; stderr={stderr}"
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// The `tests/ui/abi/custom.rs` shape in miniature: an extern
/// "custom" function defined by a `global_asm!` block under
/// its `sym` operand's label, called from an asm block.
#[test]
fn global_asm_sym_fn_called_from_asm() {
    let stdout = run_ok(
        "sym-fn",
        "sym_fn.rs",
        r#"use std::arch::{asm, global_asm};

global_asm!(
    "    .globl  {0}",
    "{0}:",
    "    add     rax, 1",
    "    ret",
    sym increment,
);

unsafe extern "custom" {
    fn increment();
}

fn main() {
    let mut x: u64 = 41;
    unsafe { asm!("call {}", sym increment, inout("rax") x) };
    println!("{x}");
}
"#,
    );
    assert_eq!(stdout, "42\n");
}

/// The `tests/ui/asm/simple_global_asm.rs` shape in
/// miniature: a `global_asm!` block with no operands defines
/// the extern function by literal label alone (two stacked
/// labels), and Rust code calls it directly.
#[test]
fn global_asm_label_fn_called_directly() {
    let stdout = run_ok(
        "label-fn",
        "label_fn.rs",
        r#"core::arch::global_asm!(
    "
    .global foo
    .global _foo
foo:
_foo:
    ret
"
);

extern "C" {
    fn foo();
}

fn main() {
    unsafe { foo() };
    println!("done");
}
"#,
    );
    assert_eq!(stdout, "done\n");
}

/// A segment that names another symbol (a jump through a
/// `sym` operand) is outside the collection-side class: its
/// segments carry no operands to bind. The per-declaration
/// synthesis (`Converter::global_asm_body`) does serve the
/// shape — it keeps the item's `sym` operands — so the call
/// tail-calls `exit` and the run ends with its status.
#[test]
fn global_asm_segment_with_sym_operand_tail_calls() {
    let dir = temp_dir("sym-segment");
    let path = fixture(
        &dir,
        "sym_segment.rs",
        r#"unsafe extern "C" {
    fn exit(status: i32) -> !;
    safe fn my_exit(status: i32) -> !;
}

core::arch::global_asm!(".global my_exit", "my_exit:", "jmp {}", sym exit);

fn main() {
    my_exit(0);
}
"#,
    );
    let out = run_driver(&path);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr={stderr}");
}

/// The `tests/ui/asm/global-asm-with-lifetimes.rs` shape: a
/// `sym` operand naming one instantiation of a generic
/// function. The collection pass used to ask `Instance::mono`
/// for the target's symbol and the compiler ICE'd ("has type
/// parameters"), crashing the whole conversion. A generic
/// target is outside the plain class — it has no single mono
/// symbol and no plain-name body — so the pass now skips it
/// and the crate converts as it did before the pass existed.
#[test]
fn global_asm_sym_generic_fn_target_keeps_no_body() {
    let stdout = run_ok(
        "generic-sym",
        "generic_sym.rs",
        r#"fn foo<T>() {}

core::arch::global_asm!("/* {} */", sym foo::<&'static ()>);

fn main() {
    println!("done");
}
"#,
    );
    assert_eq!(stdout, "done\n");
}

/// The `tests/ui/asm/asm-with-nested-closure.rs` shape: the
/// `sym` operand names a const-generic function (its argument
/// is a const block holding a closure). Same ICE as the
/// type-parameter case ("has const parameters") before the
/// guard; the target is skipped now.
#[test]
fn global_asm_sym_const_generic_fn_target_keeps_no_body() {
    let stdout = run_ok(
        "const-generic-sym",
        "const_generic_sym.rs",
        r#"fn foo<const N: usize>() {}

core::arch::global_asm!("/* {} */", sym foo::<{
    || {};
    0
}>);

fn main() {
    println!("done");
}
"#,
    );
    assert_eq!(stdout, "done\n");
}

/// The `tests/ui/asm/global-asm-mono-sym-fn.rs` shape: the
/// `sym` operand names a trait method, whose declaration
/// carries the trait's parameters, so `Instance::mono` on it
/// ICE'd the same way. The operand is skipped now; the item
/// defines nothing the pass can serve.
#[test]
fn global_asm_sym_trait_method_target_keeps_no_body() {
    let stdout = run_ok(
        "trait-method-sym",
        "trait_method_sym.rs",
        r#"trait Foo {
    fn bar();
}

impl Foo for i32 {
    fn bar() {}
}

core::arch::global_asm!("/* {} */", sym <i32 as Foo>::bar);

fn main() {
    println!("done");
}
"#,
    );
    assert_eq!(stdout, "done\n");
}
