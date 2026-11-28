//! Inline-asm argument seed planning.


use sparagmos_mir as mir;

use super::adt_fields::subst_ty;
use crate::ir;



/// The register-passing ABI family of a naked function's
/// declared ABI: the families the interpreter's register file
/// models. The `C` and `System` ABIs are SysV64-shaped on this
/// target; the `sysv64` / `win64` spellings arrive as
/// [`mir::Abi::Other`]. Anything else (the Rust ABI included —
/// its register assignment is the compiler's own and is not
/// modelled) returns `None`.
fn naked_asm_abi_family(abi: &mir::Abi) -> Option<mir::AsmAbi> {
    match abi {
        mir::Abi::C | mir::Abi::System => Some(mir::AsmAbi::SysV64),
        mir::Abi::Other(name) if name.starts_with("SysV64") => Some(mir::AsmAbi::SysV64),
        mir::Abi::Other(name) if name.starts_with("Win64") => Some(mir::AsmAbi::Win64),
        _ => None,
    }
}

/// The register scalar of one naked-function parameter type:
/// the same classification the driver applies to an asm call
/// signature's parameters. Anything else (aggregates, pointers,
/// 128-bit integers, 16/128-bit floats) is not register-passed
/// in this model and returns `None`.
fn asm_arg_scalar(ty: &mir::Ty) -> Option<mir::AsmScalar> {
    Some(match ty {
        mir::Ty::Int(it) => mir::AsmScalar::Int {
            width: match it {
                mir::IntTy::I8 => 8,
                mir::IntTy::I16 => 16,
                mir::IntTy::I32 => 32,
                mir::IntTy::I64 | mir::IntTy::Isize => 64,
                mir::IntTy::I128 => return None,
            },
            signed: true,
        },
        mir::Ty::Uint(it) => mir::AsmScalar::Int {
            width: match it {
                mir::UintTy::U8 => 8,
                mir::UintTy::U16 => 16,
                mir::UintTy::U32 => 32,
                mir::UintTy::U64 | mir::UintTy::Usize => 64,
                mir::UintTy::U128 => return None,
            },
            signed: false,
        },
        mir::Ty::Bool => mir::AsmScalar::Bool,
        mir::Ty::Char => mir::AsmScalar::Int {
            width: 32,
            signed: false,
        },
        mir::Ty::Float(ft) => mir::AsmScalar::Float {
            width: match ft {
                mir::FloatTy::F32 => 32,
                mir::FloatTy::F64 => 64,
                _ => return None,
            },
        },
        _ => return None,
    })
}

/// The incoming-argument seedings of a naked-function body:
/// one entry per parameter, assigning the architectural
/// register the function's ABI passes it in. Returns `None`
/// when any parameter cannot be seeded — an unmodelled ABI
/// family, an argument shape outside the register scalars, or
/// more arguments than the ABI passes in registers (the rest
/// would arrive on the stack, which the register file does
/// not model).
pub(super) fn asm_arg_seed_plan(body: &mir::Body, abi: Option<&mir::Abi>, va_tail: bool) -> Option<Vec<ir::AsmArgSeed>> {
    // Register-file indices in argument order (see
    // `exec_asm_call`'s tables): SysV64 integer arguments in
    // rdi, rsi, rdx, rcx, r8, r9 and floats in xmm0..; Win64
    // arguments by position in rcx, rdx, r8, r9 / xmm0...
    const SYSV_INT: [u8; 6] = [7, 6, 2, 1, 8, 9];
    const WIN_INT: [u8; 4] = [1, 2, 8, 9];
    let family = naked_asm_abi_family(abi?)?;
    let mut seeds = Vec::with_capacity(body.arg_count);
    let (mut next_int, mut next_float) = (0usize, 0usize);
    for (pos, decl) in body
        .local_decls
        .iter()
        .skip(1)
        .take(body.arg_count)
        .enumerate()
    {
        // A trailing parameter the register scalars cannot
        // classify may be the C-variadic tail: the call boundary
        // packs it into a va-list value in this local, and the
        // executor expands that list into the ABI registers and
        // stack slots the naked body reads (the seed's `arch`
        // is the expansion marker `u8::MAX`). A non-list value
        // in the local makes the expansion a no-op, so a plain
        // aggregate parameter is not silently mis-seeded: the
        // body reads registers nobody established, as before.
        if va_tail && pos + 1 == body.arg_count && asm_arg_scalar(&decl.ty).is_none() {
            seeds.push(ir::AsmArgSeed {
                local: (pos + 1) as u32,
                arch: u8::MAX,
                scalar: mir::AsmScalar::Int { width: 64, signed: false },
                va_family: Some(family),
            });
            continue;
        }
        let scalar = asm_arg_scalar(&decl.ty)?;
        let arch = match (family, scalar) {
            (mir::AsmAbi::SysV64, mir::AsmScalar::Float { .. }) => {
                if next_float >= 8 {
                    return None;
                }
                let a = 16 + next_float as u8;
                next_float += 1;
                a
            }
            (mir::AsmAbi::SysV64, _) => {
                if next_int >= SYSV_INT.len() {
                    return None;
                }
                let a = SYSV_INT[next_int];
                next_int += 1;
                a
            }
            (mir::AsmAbi::Win64, mir::AsmScalar::Float { .. }) => {
                if pos >= WIN_INT.len() {
                    return None;
                }
                16 + pos as u8
            }
            (mir::AsmAbi::Win64, _) => {
                if pos >= WIN_INT.len() {
                    return None;
                }
                WIN_INT[pos]
            }
            // A naked function's recorded ABI is the guest
            // target's own (never AAPCS64, which only an AArch64
            // asm block's `bl` step carries): no seeding plan.
            (mir::AsmAbi::Aapcs64, _) => return None,
        };
        seeds.push(ir::AsmArgSeed {
            local: (pos + 1) as u32,
            arch,
            scalar,
            va_family: None,
        });
    }
    Some(seeds)
}

/// The scalar shape one naked-return part is read at: its
/// width and value kind. `None` for a type with no register
/// scalar shape (aggregates, pointers, 128-bit integers,
/// 16/128-bit floats).
fn asm_ret_scalar(ty: &mir::Ty) -> Option<(u32, ir::AsmRegKind)> {
    Some(match ty {
        mir::Ty::Int(it) => (
            match it {
                mir::IntTy::I8 => 8,
                mir::IntTy::I16 => 16,
                mir::IntTy::I32 => 32,
                mir::IntTy::I64 | mir::IntTy::Isize => 64,
                mir::IntTy::I128 => return None,
            },
            ir::AsmRegKind::Signed,
        ),
        mir::Ty::Uint(it) => (
            match it {
                mir::UintTy::U8 => 8,
                mir::UintTy::U16 => 16,
                mir::UintTy::U32 => 32,
                mir::UintTy::U64 | mir::UintTy::Usize => 64,
                mir::UintTy::U128 => return None,
            },
            ir::AsmRegKind::Unsigned,
        ),
        mir::Ty::Bool => (8, ir::AsmRegKind::Bool),
        mir::Ty::Char => (32, ir::AsmRegKind::Unsigned),
        mir::Ty::Float(ft) => (
            match ft {
                mir::FloatTy::F32 => 32,
                mir::FloatTy::F64 => 64,
                _ => return None,
            },
            ir::AsmRegKind::Float,
        ),
        _ => return None,
    })
}

/// The return shape of a body whose terminator is a naked asm
/// block: the interpreter reads the return value out of the
/// register file. A plain integer, bool, char or float return
/// is a single part read out of the register its class assigns
/// (`rax`, or `xmm0` for a float). An aggregate return — a
/// struct or tuple the SysV64 ABI passes back in registers —
/// is one part per field, under the ABI's eightbyte
/// classification: each field must occupy its own eightbyte
/// (its recorded offset is a multiple of 8 and its size fits
/// the eightbyte), integer-class eightbytes are read out of
/// `rax` / `rdx` in offset order and SSE-class eightbytes out
/// of `xmm0` / `xmm1`, and at most two eightbytes of each class
/// fit the register return at all. Anything else — a field
/// with no register scalar shape, two fields sharing an
/// eightbyte, an aggregate returned in memory, a return type
/// whose field layout is not recorded — returns `None`.
pub(super) fn asm_return_shape(
    body: &mir::Body,
    adt_shapes: &mir::AdtShapes,
    adt_field_layouts: &mir::AdtFieldLayouts,
    names: &mir::FastMap<mir::DefId, String>,
) -> Option<ir::AsmRet> {
    let ty = &body.local_decls.first()?.ty;
    if let Some((width, kind)) = asm_ret_scalar(ty) {
        // A float scalar returns in `xmm0`; every other scalar
        // in `rax`.
        let arch = if kind == ir::AsmRegKind::Float { 16 } else { 0 };
        return Some(ir::AsmRet {
            parts: vec![ir::AsmRetPart {
                arch,
                width,
                kind,
                field: None,
            }],
            tuple: false,
        });
    }
    // Aggregate returns: the field types (instantiated) and
    // their recorded offsets.
    let (field_tys, offsets, tuple) = match ty {
        mir::Ty::Tuple(ts) => {
            // A tuple's fields are laid out in declaration
            // order at their natural alignments; only the
            // shape where every field fills its own eightbyte
            // is admitted, so the offsets are exact.
            let mut offsets = Vec::with_capacity(ts.len());
            let mut off = 0u64;
            for t in ts {
                let (w, _) = asm_ret_scalar(t)?;
                if w != 64 {
                    return None;
                }
                offsets.push(off);
                off += 8;
            }
            (ts.clone(), offsets, true)
        }
        mir::Ty::Adt(def, args) => {
            let shape = adt_shapes.get(def)?;
            if shape.kind != mir::AdtShapeKind::Struct {
                return None;
            }
            let declared = shape.variants.first()?;
            let field_tys: Vec<mir::Ty> =
                declared.iter().map(|t| subst_ty(t, args)).collect();
            let name = names.get(def)?;
            let layouts = adt_field_layouts.get(name)?;
            let variant_layout = layouts.first()?;
            if variant_layout.len() != field_tys.len() {
                return None;
            }
            let offsets: Vec<u64> =
                variant_layout.iter().map(|(off, _)| *off).collect();
            (field_tys, offsets, false)
        }
        _ => return None,
    };
    if field_tys.is_empty() || field_tys.len() > 4 {
        return None;
    }
    // Eightbyte classification: one field per eightbyte, the
    // field starting at the eightbyte's first byte.
    let mut eightbytes: Vec<Option<usize>> = vec![None; 2];
    for (i, off) in offsets.iter().enumerate() {
        if off % 8 != 0 {
            return None;
        }
        let eb = (*off / 8) as usize;
        if eb >= 2 || eightbytes[eb].is_some() {
            return None;
        }
        eightbytes[eb] = Some(i);
    }
    let (mut next_int, mut next_sse) = (0usize, 0usize);
    let mut parts: Vec<Option<ir::AsmRetPart>> = vec![None; field_tys.len()];
    for eb in 0..2 {
        let Some(i) = eightbytes[eb] else { continue };
        let (width, kind) = asm_ret_scalar(&field_tys[i])?;
        let arch = if kind == ir::AsmRegKind::Float {
            let a = 16 + next_sse as u8;
            next_sse += 1;
            a
        } else {
            // Integer-class registers in order: rax, rdx.
            let a = [0u8, 2][next_int];
            next_int += 1;
            a
        };
        parts[i] = Some(ir::AsmRetPart {
            arch,
            width,
            kind,
            field: Some(i),
        });
    }
    let parts: Vec<ir::AsmRetPart> = parts.into_iter().collect::<Option<Vec<_>>>()?;
    Some(ir::AsmRet { parts, tuple })
}
