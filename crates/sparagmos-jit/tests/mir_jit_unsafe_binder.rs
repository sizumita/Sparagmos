//! Dual-engine tests for `unsafe` binder types in the JIT: the
//! binder is a higher-ranked wrapper transparent at the value
//! level (same layout and representation as the wrapped type), so
//! the JIT peels it at every type-consumption site — leaf counts,
//! place resolution, projections, casts — the rule the
//! interpreter's conversion follows. Before the peel, any function
//! touching a binder-typed local failed JIT compilation with
//! `type UnsafeBinder` (the metric-4 regression of the
//! unsafe-binder debug lane: gvn_on_unsafe_binder and the
//! ui/unsafe-binders records). Every test runs the same
//! hand-written MIR body through the JIT and the interpreter and
//! requires both to produce the hand-computed answer; the fat
//! shapes, awkward to call through the word-based API, are
//! compile-only checks (compilation is what the metric judges).

use std::collections::HashMap;

use sparagmos_interp::{InterpError, MirRunError, Value};
use sparagmos_jit::{JitCallError, JitError, JitProgram, MirFunctionInput, MirProgramInput};
use sparagmos_mir as mir;

mod common;

// ----- small builders (same conventions as mir_jit.rs) ---------------------

fn def(index: u32) -> mir::DefId {
    mir::DefId { krate: 0, index }
}

fn bb(stmts: Vec<mir::StatementKind>, term: mir::TerminatorKind) -> mir::BasicBlockData {
    mir::BasicBlockData {
        statements: stmts.into_iter().map(mir::Statement::new).collect(),
        terminator: Some(mir::Terminator::new(term)),
        is_cleanup: false,
    }
}

fn assign(place: mir::Place, rv: mir::Rvalue) -> mir::StatementKind {
    mir::StatementKind::Assign(Box::new((place, rv)))
}

fn pl(n: u32) -> mir::Place {
    mir::Place::from_local(mir::Local(n))
}

fn cp(n: u32) -> mir::Operand {
    mir::Operand::Copy(pl(n))
}

fn cpf(n: u32, field: u32, ty: mir::Ty) -> mir::Operand {
    mir::Operand::Copy(pl(n).field(field, ty))
}

fn iconst(data: u128, size: u8) -> mir::Operand {
    mir::Operand::constant(mir::Constant::from_value(mir::ConstValue::Scalar(
        mir::Scalar::Int { data, size },
    )))
}

fn i32c(v: i32) -> mir::Operand {
    iconst(v as u32 as u128, 4)
}

fn i64c(v: i64) -> mir::Operand {
    iconst(v as u64 as u128, 8)
}

fn ret() -> mir::TerminatorKind {
    mir::TerminatorKind::Return
}

fn locals(tys: &[mir::Ty]) -> Vec<mir::LocalDecl> {
    tys.iter().cloned().map(mir::LocalDecl::new).collect()
}

fn i32t() -> mir::Ty {
    mir::Ty::Int(mir::IntTy::I32)
}

fn binder(inner: mir::Ty) -> mir::Ty {
    mir::Ty::UnsafeBinder(Box::new(inner))
}

fn reft(pointee: mir::Ty) -> mir::Ty {
    mir::Ty::Ref(mir::Region::Erased, Box::new(pointee), mir::Mutability::Not)
}

// ----- dual-engine harness (same shape as mir_jit_payload_adt.rs) ----------

struct FnSpec {
    name: &'static str,
    def: u32,
    body: mir::Body,
}

fn spec(
    name: &'static str,
    def: u32,
    arg_count: usize,
    tys: &[mir::Ty],
    blocks: Vec<mir::BasicBlockData>,
) -> FnSpec {
    FnSpec {
        name,
        def,
        body: mir::Body::new(locals(tys), arg_count, blocks),
    }
}

fn build(specs: &[FnSpec]) -> (JitProgram, sparagmos_interp::MirProgram) {
    let names: HashMap<mir::DefId, String> = specs
        .iter()
        .map(|s| (def(s.def), s.name.to_string()))
        .collect();
    let jit_in = MirProgramInput {
        functions: specs
            .iter()
            .map(|s| MirFunctionInput {
                name: s.name.to_string(),
                def_id: Some(def(s.def)),
                body: s.body.clone(),
            })
            .collect(),
        names: names.clone(),
        adt_discriminants: mir::AdtDiscriminants::default(),
        source_files: Vec::new(),
    };
    let interp_in = common::interp_program(
        specs
            .iter()
            .map(|s| sparagmos_interp::MirFunction {
                name: s.name.to_string(),
                def_id: Some(def(s.def)),
                body: s.body.clone(),
            })
            .collect(),
        names,
        mir::AdtDiscriminants::default(),
    );
    let jit = JitProgram::compile(&jit_in).expect("JIT compile failed");
    (jit, interp_in)
}

fn jit_call(jit: &JitProgram, name: &str, args: &[i64]) -> Result<i64, String> {
    jit.call(name, args).map_err(|e| match e {
        JitCallError::Panic(rec) => rec.message,
        other => other.to_string(),
    })
}

fn interp_call(
    prog: &sparagmos_interp::MirProgram,
    name: &str,
    args: Vec<Value>,
) -> Result<i64, String> {
    match sparagmos_interp::interpret_mir(prog, name, args) {
        Ok(v) => Ok(match v {
            Value::Int(x) => x as i64,
            Value::Uint(x) => x as i64,
            Value::Bool(b) => b as i64,
            Value::Unit => 0,
            other => panic!("unexpected interp result {other:?}"),
        }),
        Err(MirRunError::Interp(InterpError::Panic { message, .. })) => Err(message),
        Err(other) => panic!("unexpected interp error: {other}"),
    }
}

// ----- the tests -------------------------------------------------------------

#[test]
fn binder_scalar_by_value() {
    // fn f(_1: unsafe<'a> i32) -> i32 { _2 = _1; _0 = _2 + 1; return }
    // The shape of ui/unsafe-binders' by-value uses: the driver
    // lowers WrapUnsafeBinder to a plain Use into / out of the
    // binder-typed local.
    let f = spec(
        "f",
        0,
        1,
        &[i32t(), binder(i32t()), i32t()],
        vec![bb(
            vec![
                assign(pl(2), mir::Rvalue::Use(cp(1))),
                assign(
                    pl(0),
                    mir::Rvalue::BinaryOp(
                        mir::BinOp::Add,
                        Box::new((cp(2), i32c(1))),
                    ),
                ),
            ],
            ret(),
        )],
    );
    let (jit, prog) = build(&[f]);
    assert_eq!(jit_call(&jit, "f", &[41]), Ok(42), "JIT result for f");
    assert_eq!(
        interp_call(&prog, "f", vec![Value::Int(41)]),
        Ok(42),
        "interp result for f"
    );
}

#[test]
fn binder_reference_deref() {
    // fn f() -> u32 { _1 = 41u32; _2 = &_1; _3: unsafe<'a> &'a u32 = _2;
    //                 _0 = *_3; return }
    // The deref walks through the binder-typed place.
    let u32t = mir::Ty::Uint(mir::UintTy::U32);
    let f = spec(
        "f",
        0,
        0,
        &[u32t.clone(), u32t.clone(), reft(u32t.clone()), binder(reft(u32t.clone()))],
        vec![bb(
            vec![
                assign(pl(1), mir::Rvalue::Use(iconst(41, 4))),
                assign(
                    pl(2),
                    mir::Rvalue::Ref(mir::Region::Erased, mir::BorrowKind::Shared, pl(1)),
                ),
                assign(pl(3), mir::Rvalue::Use(cp(2))),
                assign(pl(0), mir::Rvalue::Use(mir::Operand::Copy(pl(3).deref()))),
            ],
            ret(),
        )],
    );
    let (jit, prog) = build(&[f]);
    assert_eq!(jit_call(&jit, "f", &[]), Ok(41), "JIT result for f");
    assert_eq!(interp_call(&prog, "f", vec![]), Ok(41), "interp result for f");
}

#[test]
fn binder_tuple_field() {
    // fn f() -> i32 { _1 = (unsafe<'a> i64, i32) (40, 2); _2 = _1.0;
    //                 _3 = _1.1; _0 = _2 as i32 + _3; return }
    // The field projection's leaf walk flattens the binder element,
    // and the projected place's type is the binder itself.
    let i64t = mir::Ty::Int(mir::IntTy::I64);
    let tuple_ty = mir::Ty::Tuple(vec![binder(i64t.clone()), i32t()]);
    let f = spec(
        "f",
        0,
        0,
        &[i32t(), tuple_ty, i64t, i32t()],
        vec![bb(
            vec![
                assign(
                    pl(1),
                    mir::Rvalue::Aggregate(
                        Box::new(mir::AggregateKind::Tuple),
                        vec![i64c(40), i32c(2)],
                    ),
                ),
                assign(pl(2), mir::Rvalue::Use(cpf(1, 0, binder(mir::Ty::Int(mir::IntTy::I64))))),
                assign(pl(3), mir::Rvalue::Use(cpf(1, 1, i32t()))),
                assign(
                    pl(0),
                    mir::Rvalue::Cast(mir::CastKind::IntToInt, cp(2), i32t()),
                ),
                assign(
                    pl(0),
                    mir::Rvalue::BinaryOp(
                        mir::BinOp::Add,
                        Box::new((cp(0), cp(3))),
                    ),
                ),
            ],
            ret(),
        )],
    );
    let (jit, prog) = build(&[f]);
    assert_eq!(jit_call(&jit, "f", &[]), Ok(42), "JIT result for f");
    assert_eq!(interp_call(&prog, "f", vec![]), Ok(42), "interp result for f");
}

#[test]
fn binder_cast_operand() {
    // fn f(_1: unsafe<'a> i32) -> i64 { _0 = _1 as i64; return }
    // The cast reads the binder-typed place directly.
    let i64t = mir::Ty::Int(mir::IntTy::I64);
    let f = spec(
        "f",
        0,
        1,
        &[i64t.clone(), binder(i32t())],
        vec![bb(
            vec![assign(
                pl(0),
                mir::Rvalue::Cast(mir::CastKind::IntToInt, cp(1), i64t),
            )],
            ret(),
        )],
    );
    let (jit, prog) = build(&[f]);
    assert_eq!(jit_call(&jit, "f", &[-7]), Ok(-7), "JIT result for f");
    assert_eq!(
        interp_call(&prog, "f", vec![Value::Int(-7)]),
        Ok(-7),
        "interp result for f"
    );
}

#[test]
fn binder_i128_passthrough() {
    // fn f(_1: unsafe<'a> i128) -> i128 { _0 = _1; return }
    // A binder over a two-leaf scalar keeps both leaves.
    let i128t = mir::Ty::Int(mir::IntTy::I128);
    let f = spec(
        "f",
        0,
        1,
        &[i128t.clone(), binder(i128t)],
        vec![bb(vec![assign(pl(0), mir::Rvalue::Use(cp(1)))], ret())],
    );
    let (jit, prog) = build(&[f]);
    assert_eq!(jit_call(&jit, "f", &[7, 0]), Ok(7), "JIT result for f");
    assert_eq!(
        interp_call(&prog, "f", vec![Value::Int(7)]),
        Ok(7),
        "interp result for f"
    );
}

#[test]
fn binder_adt_field() {
    // struct Pair { a: i32, b: i32 } (DefId 50)
    // fn f() -> i32 { _1 = Pair { 3, 4 }; _2: unsafe<'a> Pair = _1;
    //                 _0 = _2.0 + _2.1; return }
    // The field projections walk through the binder-typed place;
    // the layout scan must see the ADT under the binder.
    let pair_ty = mir::Ty::Adt(def(50), vec![]);
    let f = spec(
        "f",
        0,
        0,
        &[i32t(), pair_ty.clone(), binder(pair_ty)],
        vec![bb(
            vec![
                assign(
                    pl(1),
                    mir::Rvalue::Aggregate(
                        Box::new(mir::AggregateKind::Adt {
                            def: def(50),
                            variant_index: 0,
                            generic_args: vec![],
                            user_ty: None,
                            field_index: None,
                        }),
                        vec![i32c(3), i32c(4)],
                    ),
                ),
                assign(pl(2), mir::Rvalue::Use(cp(1))),
                assign(
                    pl(0),
                    mir::Rvalue::BinaryOp(
                        mir::BinOp::Add,
                        Box::new((cpf(2, 0, i32t()), cpf(2, 1, i32t()))),
                    ),
                ),
            ],
            ret(),
        )],
    );
    let (jit, prog) = build(&[f]);
    assert_eq!(jit_call(&jit, "f", &[]), Ok(7), "JIT result for f");
    assert_eq!(interp_call(&prog, "f", vec![]), Ok(7), "interp result for f");
}

#[test]
fn binder_fat_reference_compiles() {
    // fn a(_1: unsafe<'a> &'a [u8]) -> usize { _0 = Len(*_1); return }
    // fn b(_1: &'a unsafe<'a> [u8]) -> usize { _0 = Len(*_1); return }
    // Both wrappings of a fat reference are two words; the Len
    // reads the length word. Compile-only: the metric-4 failure
    // was a compilation failure.
    let slice_ty = mir::Ty::Slice(Box::new(mir::Ty::Uint(mir::UintTy::U8)));
    let usizet = mir::Ty::Uint(mir::UintTy::Usize);
    let len_body = || {
        vec![bb(
            vec![assign(pl(0), mir::Rvalue::Len(pl(1).deref()))],
            ret(),
        )]
    };
    let specs = [
        spec("a", 0, 1, &[usizet.clone(), binder(reft(slice_ty.clone()))], len_body()),
        spec("b", 1, 1, &[usizet, reft(binder(slice_ty))], len_body()),
    ];
    let names: HashMap<mir::DefId, String> = specs
        .iter()
        .map(|s| (def(s.def), s.name.to_string()))
        .collect();
    let jit_in = MirProgramInput {
        functions: specs
            .iter()
            .map(|s| MirFunctionInput {
                name: s.name.to_string(),
                def_id: Some(def(s.def)),
                body: s.body.clone(),
            })
            .collect(),
        names,
        adt_discriminants: mir::AdtDiscriminants::default(),
        source_files: Vec::new(),
    };
    let compiled = JitProgram::compile(&jit_in);
    assert!(
        compiled.is_ok(),
        "JIT compile of fat binder shapes failed: {:?}",
        compiled.err().map(|e: JitError| e.to_string())
    );
}
