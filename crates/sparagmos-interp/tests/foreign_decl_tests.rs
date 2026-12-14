//! The declaration inventory (phase 3, issue #1164 §3.1):
//! the driver records every body-less foreign declaration as
//! (symbol, named link library, converted signature), and
//! conversion carries the records into `ir::Program` keyed by
//! the name a call names the declaration under. Nothing
//! consumes the table yet; these tests pin what conversion
//! puts in it — a declaration with a named library, one
//! without, a variadic declaration, an aggregate-signature
//! declaration, duplicate declarations of one name, and a
//! declaration that has a body after all.

use sparagmos_interp::ir;
use sparagmos_interp::mir_convert::{convert_program, MirProgram};
use sparagmos_mir as mir;

// ----- small builders over sparagmos_mir (mirroring anon_const_tests) -------

fn unit_ty() -> mir::Ty {
    mir::Ty::Tuple(Vec::new())
}

fn decls(tys: &[mir::Ty]) -> Vec<mir::LocalDecl> {
    tys.iter().cloned().map(mir::LocalDecl::new).collect()
}

fn block(kind: mir::TerminatorKind) -> mir::BasicBlockData {
    mir::BasicBlockData::new(mir::Terminator::new(kind))
}

/// `fn main() { return }` — the one converted body of the
/// fixture program; the declarations under test stay
/// body-less, as foreign declarations are.
fn main_body() -> mir::Body {
    mir::Body::new(
        decls(&[unit_ty()]),
        0,
        vec![block(mir::TerminatorKind::Return)],
    )
}

fn sig(inputs: Vec<mir::Ty>, output: mir::Ty) -> mir::FnSig {
    let mut sig = mir::FnSig::new(inputs, output);
    sig.abi = mir::Abi::C;
    sig
}

const COS_DEF: mir::DefId = mir::DefId::new(0, 20);
const PLAIN_DEF: mir::DefId = mir::DefId::new(0, 21);
const VARIADIC_DEF: mir::DefId = mir::DefId::new(0, 22);
const AGGREGATE_DEF: mir::DefId = mir::DefId::new(0, 23);
const COS_DUP_DEF: mir::DefId = mir::DefId::new(0, 24);
const BODIED_DEF: mir::DefId = mir::DefId::new(0, 25);

const COS_NAME: &str = "ffi_probe::cos_like";
const PLAIN_NAME: &str = "ffi_probe::plain";
const VARIADIC_NAME: &str = "ffi_probe::variadic";
const AGGREGATE_NAME: &str = "ffi_probe::aggregate";
const BODIED_NAME: &str = "ffi_probe::bodied";

/// The `cos` record: a libc-style declaration whose extern
/// block names its library.
fn cos_decl() -> mir::ForeignDecl {
    mir::ForeignDecl {
        symbol: "cos".to_string(),
        link_library: Some("m".to_string()),
        sig: sig(
            vec![mir::Ty::Float(mir::FloatTy::F64)],
            mir::Ty::Float(mir::FloatTy::F64),
        ),
    }
}

fn fixture_program() -> MirProgram {
    let mut prog = MirProgram::new();
    prog.add("main", main_body());
    // A declaration that also carries a converted body under
    // its own name: not body-less, so not inventoried.
    prog.add_with_def_id(BODIED_NAME, BODIED_DEF, main_body());

    prog.fn_names.insert(COS_DEF, COS_NAME.to_string());
    prog.fn_names.insert(PLAIN_DEF, PLAIN_NAME.to_string());
    prog.fn_names
        .insert(VARIADIC_DEF, VARIADIC_NAME.to_string());
    prog.fn_names
        .insert(AGGREGATE_DEF, AGGREGATE_NAME.to_string());
    // A second DefId the driver recorded under the same
    // declaration name, with the same record: the duplicate
    // declaration of `cos_like`.
    prog.fn_names.insert(COS_DUP_DEF, COS_NAME.to_string());
    prog.fn_names.insert(BODIED_DEF, BODIED_NAME.to_string());

    for def in [COS_DEF, PLAIN_DEF, VARIADIC_DEF, AGGREGATE_DEF, COS_DUP_DEF, BODIED_DEF] {
        let name = prog.fn_names.get(&def).unwrap().clone();
        prog.link_symbols.insert(def, name);
    }

    prog.foreign_decls.insert(COS_DEF, cos_decl());
    prog.foreign_decls.insert(COS_DUP_DEF, cos_decl());
    prog.foreign_decls.insert(
        PLAIN_DEF,
        mir::ForeignDecl {
            symbol: "plain_sym".to_string(),
            link_library: None,
            sig: sig(
                vec![mir::Ty::Int(mir::IntTy::I32)],
                mir::Ty::Int(mir::IntTy::I32),
            ),
        },
    );
    let mut variadic = sig(
        vec![mir::Ty::RawPtr(
            Box::new(mir::Ty::Uint(mir::UintTy::U8)),
            mir::Mutability::Not,
        )],
        mir::Ty::Int(mir::IntTy::I32),
    );
    variadic.c_variadic = true;
    prog.foreign_decls.insert(
        VARIADIC_DEF,
        mir::ForeignDecl {
            symbol: "var_fn".to_string(),
            link_library: None,
            sig: variadic,
        },
    );
    prog.foreign_decls.insert(
        AGGREGATE_DEF,
        mir::ForeignDecl {
            symbol: "agg_fn".to_string(),
            link_library: None,
            sig: sig(
                vec![mir::Ty::Tuple(vec![
                    mir::Ty::Int(mir::IntTy::I32),
                    mir::Ty::Int(mir::IntTy::I32),
                ])],
                mir::Ty::Tuple(vec![mir::Ty::Int(mir::IntTy::I64)]),
            ),
        },
    );
    prog.foreign_decls.insert(BODIED_DEF, cos_decl());
    prog
}

// ----- the inventory ---------------------------------------------------------

#[test]
fn inventory_records_symbol_library_and_signature() {
    let prog = convert_program(&fixture_program()).expect("conversion");
    let decl = prog
        .foreign_decls
        .get(COS_NAME)
        .expect("the cos_like declaration is inventoried");
    assert_eq!(decl.symbol, "cos");
    assert_eq!(decl.link_library.as_deref(), Some("m"));
    assert_eq!(decl.sig.abi, "C");
    assert!(!decl.sig.c_variadic);
    assert_eq!(
        decl.sig.inputs,
        vec![ir::Ty::Float(ir::FloatTy::F64)]
    );
    assert_eq!(
        *decl.sig.output,
        ir::Ty::Float(ir::FloatTy::F64)
    );
}

#[test]
fn inventory_records_a_declaration_without_a_named_library() {
    let prog = convert_program(&fixture_program()).expect("conversion");
    let decl = prog
        .foreign_decls
        .get(PLAIN_NAME)
        .expect("the plain declaration is inventoried");
    assert_eq!(decl.symbol, "plain_sym");
    assert_eq!(decl.link_library, None);
    assert_eq!(decl.sig.inputs, vec![ir::Ty::Int(ir::IntTy::I32)]);
    assert_eq!(*decl.sig.output, ir::Ty::Int(ir::IntTy::I32));
}

#[test]
fn inventory_records_the_variadic_flag() {
    let prog = convert_program(&fixture_program()).expect("conversion");
    let decl = prog
        .foreign_decls
        .get(VARIADIC_NAME)
        .expect("the variadic declaration is inventoried");
    assert_eq!(decl.symbol, "var_fn");
    assert!(decl.sig.c_variadic);
    assert_eq!(decl.sig.inputs.len(), 1);
    assert_eq!(*decl.sig.output, ir::Ty::Int(ir::IntTy::I32));
}

#[test]
fn inventory_records_an_aggregate_signature_faithfully() {
    let prog = convert_program(&fixture_program()).expect("conversion");
    let decl = prog
        .foreign_decls
        .get(AGGREGATE_NAME)
        .expect("the aggregate declaration is inventoried");
    assert_eq!(decl.symbol, "agg_fn");
    assert_eq!(
        decl.sig.inputs,
        vec![ir::Ty::Tuple(vec![
            ir::Ty::Int(ir::IntTy::I32),
            ir::Ty::Int(ir::IntTy::I32),
        ])]
    );
    assert_eq!(
        *decl.sig.output,
        ir::Ty::Tuple(vec![ir::Ty::Int(ir::IntTy::I64)])
    );
}

#[test]
fn duplicate_declarations_dedupe_to_one_record() {
    let prog = convert_program(&fixture_program()).expect("conversion");
    // Two DefIds recorded the cos_like declaration under one
    // name with identical records: the table holds the one
    // record, not two and not a blend.
    assert_eq!(prog.foreign_decls.len(), 4);
    let decl = prog.foreign_decls.get(COS_NAME).unwrap();
    assert_eq!(decl.symbol, "cos");
    assert_eq!(decl.link_library.as_deref(), Some("m"));
}

#[test]
fn a_declaration_with_a_body_is_not_inventoried() {
    let prog = convert_program(&fixture_program()).expect("conversion");
    assert!(prog.functions.contains_key(BODIED_NAME));
    assert!(!prog.foreign_decls.contains_key(BODIED_NAME));
}
