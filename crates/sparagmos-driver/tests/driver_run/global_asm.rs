//! Run-mode tests for extern functions defined by `global_asm!`:
//! the declaration names the symbol and the assembly is its body,
//! so conversion fabricates the body from the item's slice of the
//! template (see `convert::Converter::global_asm_body`).

use super::run_ok;

const GLOBAL_ASM_RET_SRC: &str = r##"
core::arch::global_asm!(
    r#"
    .global foo
    .global _foo
foo:
_foo:
    ret
"#
);

extern "C" {
    fn foo();
}

fn main() {
    unsafe {
        foo();
    }
    println!("ok");
}
"##;

#[test]
fn run_mode_global_asm_ret_body() {
    // The shape of tests/ui/asm/simple_global_asm.rs: the call
    // to the extern declaration used to stop with "call to
    // `foo` (no converted body)".
    run_ok("global-asm-ret", GLOBAL_ASM_RET_SRC, "ok\n");
}

const GLOBAL_ASM_TAIL_CALL_SRC: &str = r#"
unsafe extern "C" {
    #[link_name = "exit@GLIBC_2.2.5"]
    safe fn exit(status: i32) -> !;
    safe fn my_exit(status: i32) -> !;
}

core::arch::global_asm!(".global my_exit", "my_exit:", "jmp {}", sym exit);

fn main() {
    my_exit(0);
}
"#;

#[test]
fn run_mode_global_asm_tail_call_body() {
    // The shape of tests/ui/asm/x86_64/global_asm_escape.rs:
    // the defined symbol's whole body is a jump to the `sym`
    // operand, a tail call the register model executes; the
    // guest exits through the modelled `exit` with code 0 and
    // prints nothing.
    run_ok("global-asm-tail-call", GLOBAL_ASM_TAIL_CALL_SRC, "");
}


const CUSTOM_RS_SRC: &str = r####"// Test that `extern "custom"` functions can be called from assembly, and defined using a naked
// function, and `global_asm!` with an `extern "custom"` block.
//

use std::arch::{asm, global_asm, naked_asm};

#[unsafe(naked)]
unsafe extern "custom" fn double() {
    naked_asm!("add rax, rax", "ret");
}

global_asm!(
    // work around macOS prefixing symbols with _
    "    .globl  {0}",
    "{0}:",
    "    add     rax, 1",
    "    ret",
    sym increment,
);

unsafe extern "custom" {
    fn increment();
}

#[repr(transparent)]
struct Thing(u64);

impl Thing {
    #[unsafe(naked)]
    unsafe extern "custom" fn is_even() {
        naked_asm!("test al, 1", "sete al", "ret");
    }
}

trait BitwiseNot {
    #[unsafe(naked)]
    unsafe extern "custom" fn bitwise_not() {
        naked_asm!("not rax", "ret");
    }
}

impl BitwiseNot for Thing {}

#[unsafe(naked)]
unsafe extern "C" fn type_generic<T>() {
    naked_asm!("mov rax, {}", "ret", const size_of::<T>());
}

#[unsafe(naked)]
unsafe extern "C" fn const_generic<const N: u64>() {
    naked_asm!(
        "mov rax, {}",
        "ret",
        const N,
    );
}

pub fn main() {
    let mut x: u64 = 21;
    unsafe { asm!("call {}", sym double, inout("rax") x) };
    assert_eq!(x, 42);

    let mut x: u64 = 41;
    unsafe { asm!("call {}", sym increment, inout("rax") x) };
    assert_eq!(x, 42);

    let mut x: u8;
    unsafe { asm!("call {}", sym Thing::is_even, inout("al") 42u8 => x) };
    assert!(x != 0);

    let mut x: u64 = 42;
    unsafe { asm!("call {}", sym Thing::bitwise_not, inout("rax") x) };
    assert_eq!(x, !42);

    // Create and call in `asm!` an `extern "custom"` function pointer.
    fn caller(f: unsafe extern "custom" fn(), mut x: u64) -> u64 {
        unsafe { asm!("call {}", in(reg) f, inout("rax") x) };
        x
    }

    assert_eq!(caller(double, 2), 4);

    let x: usize;
    unsafe { asm!("call {}", sym type_generic::<u8>, out("rax") x) };
    assert_eq!(x, 1);

    let x: usize;
    unsafe { asm!("call {}", sym type_generic::<u128>, out("rax") x) };
    assert_eq!(x, 16);

    let x: u64;
    unsafe { asm!("call {}", sym const_generic::<42>, out("rax") x) };
    assert_eq!(x, 42);

    let x: u64;
    unsafe { asm!("call {}", sym const_generic::<84>, out("rax") x) };
    assert_eq!(x, 84);
}"####;

#[test]
fn run_mode_custom_rs_verbatim() { run_ok("custom-rs", CUSTOM_RS_SRC, ""); }

const TRAIT_NAKED_SRC: &str = r#"
use std::arch::asm;

#[repr(transparent)]
struct Thing(u64);

trait BitwiseNot {
    #[unsafe(naked)]
    unsafe extern "custom" fn bitwise_not() {
        core::arch::naked_asm!("not rax", "ret");
    }
}

impl BitwiseNot for Thing {}

fn main() {
    let mut x: u64 = 42;
    unsafe { asm!("call {}", sym Thing::bitwise_not, inout("rax") x) };
    assert_eq!(x, !42);
    println!("ok");
}
"#;

#[test]
fn run_mode_trait_naked_sym() {
    run_ok("trait-naked-sym", TRAIT_NAKED_SRC, "ok\n");
}
