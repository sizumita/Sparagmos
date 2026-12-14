use super::{fixture, run_driver, temp_dir};

// The declaration inventory (phase 3, issue #1164 §3.1)
// records every body-less foreign declaration the conversion
// resolves — symbol, the library its extern block's
// `#[link(name)]` names, and the converted signature — into
// a new program table nothing consumes yet. Recording must
// not change any run: these fixtures drive one declaration
// of each inventoried shape through the driver end to end
// and pin the run's exact output, the same output the
// declarations produced before the inventory existed. The
// declarations below are served by the interpreter's
// foreign-helper models (`rust_test_helpers`, as in
// `ffi.rs`); the table's own contents are pinned by the
// interpreter's conversion tests (`foreign_decl_tests`).

const NAMED_LIBRARY_SRC: &str = r#"
#[link(name = "rust_test_helpers", kind = "static")]
extern "C" {
    fn rust_dbg_extern_identity_u32(x: u32) -> u32;
    fn rust_get_test_int() -> isize;
}

fn main() {
    unsafe {
        println!("id={}", rust_dbg_extern_identity_u32(0xDEADBEEF));
        println!("n={}", rust_get_test_int());
    }
}
"#;

#[test]
fn run_mode_named_library_declarations_run_unchanged() {
    // Declarations whose extern block names a library with
    // `#[link(name)]`: inventoried with the library, and the
    // calls execute exactly as before.
    let dir = temp_dir("foreign-decls-named-library");
    let src = fixture(&dir, "named_library.rs", NAMED_LIBRARY_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "named-library declarations must run; stderr={stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "id=3735928559\nn=1\n"
    );
}

const NO_LIBRARY_SRC: &str = r#"
extern "C" {
    fn rust_int8_to_int32(x: i8) -> i32;
}

fn main() {
    unsafe {
        println!("v={}", rust_int8_to_int32(-1));
    }
}
"#;

#[test]
fn run_mode_unnamed_library_declarations_run_unchanged() {
    // A declaration in a plain extern block, naming no
    // library: inventoried with no library, and the call
    // executes exactly as before.
    let dir = temp_dir("foreign-decls-no-library");
    let src = fixture(&dir, "no_library.rs", NO_LIBRARY_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "plain declarations must run; stderr={stderr}"
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "v=-1\n");
}

const VARIADIC_SRC: &str = r#"
extern "C" {
    fn rust_interesting_average(n: u64, ...) -> f64;
}

fn main() {
    unsafe {
        println!(
            "avg={}",
            rust_interesting_average(2, 10i64, 10.0f64, 20i64, 20.0f64) as i64
        );
    }
}
"#;

#[test]
fn run_mode_variadic_declaration_runs_unchanged() {
    // A variadic declaration: inventoried with its variadic
    // flag, and the call executes exactly as before.
    let dir = temp_dir("foreign-decls-variadic");
    let src = fixture(&dir, "variadic.rs", VARIADIC_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "variadic declarations must run; stderr={stderr}"
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "avg=30\n");
}

const AGGREGATE_SRC: &str = r#"
extern "C" {
    fn rust_dbg_extern_return_TwoU16s() -> TwoU16s;
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct TwoU16s {
    one: u16,
    two: u16,
}

fn main() {
    unsafe {
        let t = rust_dbg_extern_return_TwoU16s();
        println!("pair={} {}", t.one, t.two);
    }
}
"#;

#[test]
fn run_mode_aggregate_signature_declaration_runs_unchanged() {
    // A declaration whose signature carries an aggregate:
    // inventoried with the aggregate recorded faithfully,
    // and the call executes exactly as before.
    let dir = temp_dir("foreign-decls-aggregate");
    let src = fixture(&dir, "aggregate.rs", AGGREGATE_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "aggregate-signature declarations must run; stderr={stderr}"
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "pair=10 20\n");
}
