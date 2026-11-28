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
