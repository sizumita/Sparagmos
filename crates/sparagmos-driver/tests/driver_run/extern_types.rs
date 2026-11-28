use super::{fixture, run_driver, temp_dir};

// ----- extern type field offset (tests/ui/extern/extern-types-field-offset.rs)

const EXTERN_FIELD_OFFSET_SRC: &str = r#"
#![feature(extern_types)]

extern "C" {
    type Opaque;
}

struct Newtype(Opaque);

struct S {
    i: i32,
    j: i32,
    a: Newtype,
}

fn main() {
    let buf = [0i32; 4];

    let x: &Newtype = unsafe { &*(&buf as *const _ as *const Newtype) };
    // Projecting to the newtype works, because it is always at offset 0.
    let field = &x.0;
    std::hint::black_box(field);

    let x: &S = unsafe { &*(&buf as *const _ as *const S) };
    // Accessing sized fields is perfectly fine, even at non-zero offsets.
    let field = &x.i;
    std::hint::black_box(field);
    let field = &x.j;
    std::hint::black_box(field);
    // This needs to compute the field offset, but the alignment
    // of the extern type is unknown, so it panics.
    let field = &x.a;
    std::hint::black_box(field);
    println!("unreachable");
}
"#;

#[test]
fn run_mode_extern_type_field_offset_aborts() {
    // The offset of `S::a` is `align_up(end of i and j, align
    // of Newtype)`, and the alignment of a type built on an
    // extern type is not computable: code generation answers
    // the computation with `panic_nounwind` ("attempted to
    // compute the size or alignment of extern type `Opaque`"),
    // so the run aborts (134) with that report and never
    // reaches the end of main.
    let dir = temp_dir("extern-field-offset");
    let src = fixture(&dir, "case.rs", EXTERN_FIELD_OFFSET_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(134),
        "extern-type field offset must abort the run; stderr={stderr}"
    );
    assert!(
        stderr.contains(
            "attempted to compute the size or alignment of extern type `Opaque`"
        ),
        "the nounwind panic names the extern type: {stderr}"
    );
    assert!(
        stderr.contains("thread caused non-unwinding panic. aborting."),
        "the panic is non-unwinding: {stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "",
        "main never completes"
    );
}

const EXTERN_FIELD_ZERO_SRC: &str = r#"
#![feature(extern_types)]

extern "C" {
    type Opaque;
}

struct Newtype(Opaque);

struct S {
    i: i32,
    j: i32,
    a: Newtype,
}

fn main() {
    let buf = [7i32; 4];
    let x: &Newtype = unsafe { &*(&buf as *const _ as *const Newtype) };
    // Field 0 of the newtype sits at offset 0 whatever the
    // extern type's alignment, so no size or alignment of the
    // extern type is ever computed here.
    let field = &x.0;
    std::hint::black_box(field);
    let x: &S = unsafe { &*(&buf as *const _ as *const S) };
    println!("{} {}", x.i, x.j);
}
"#;

#[test]
fn run_mode_extern_type_offset_zero_and_sized_fields_run() {
    // The control case: projections that need no extern
    // size or alignment (the newtype's own field 0, and the
    // sized fields ahead of the extern-dependent field) run
    // to completion exactly as natively.
    let dir = temp_dir("extern-field-zero");
    let src = fixture(&dir, "case.rs", EXTERN_FIELD_ZERO_SRC);
    let out = run_driver(&src);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "offset-0 and sized projections must run; stderr={stderr}"
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "7 7\n");
}
