use super::run_ok;

// ----- huge stack arrays (`Rvalue::Repeat` past the materialisation
// bound) -----
//
// `tests/ui/codegen/huge-stacks.rs`: a `[u8; u32::MAX]` array built
// by a repeat rvalue, one slot written, that slot read back. The
// repeat count is past the interpreter's materialisation bound, so
// the array is held as a sparse repeated value (one element plus a
// length and the written slots) instead of an element per slot —
// the run must neither allocate gigabytes nor fail with
// `unsupported rvalue: Repeat of 4294967295 elements`.

const HUGE_STACKS_SRC: &str = r#"
fn func() {
    const CAP: usize = u32::MAX as usize;
    let mut x: [u8; CAP] = [0; CAP];
    x[2] = 123;
    assert_eq!(x[2], 123);
    assert_eq!(x[0], 0);
    assert_eq!(x[CAP - 1], 0);
    assert_eq!(x.len(), CAP);
    println!("huge stacks ok {}", x[2]);
}

fn main() {
    std::thread::Builder::new()
        .stack_size(5 * 1024 * 1024 * 1024)
        .spawn(func)
        .expect("huge-stacks.rs requires 5GB RAM to run")
        .join()
        .unwrap();
}
"#;

#[test]
fn run_mode_huge_stacks_repeat_runs_sparsely() {
    run_ok("huge-stacks-repeat", HUGE_STACKS_SRC, "huge stacks ok 123\n");
}
