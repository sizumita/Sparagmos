//! Monomorphic instances named by inline-asm `sym` operands.
//!
//! Stable MIR's `InlineAsmOperand` carries no value for a
//! `SymFn` operand (the stable conversion in rustc_public drops
//! it; only the raw debug representation survives, which names
//! the item but not its generic arguments). The operand-level
//! demand scan (`reach::fndef_constants`) therefore never sees
//! the mention: a function referenced *only* as an asm `sym`
//! operand — a generic function instantiated at the operand, or
//! a trait default method whose instance the operand's
//! `<Type as Trait>::method` reference denotes — is never
//! demanded, never converted, and an asm `call` to it ends at
//! "unknown function" even though the compiler monomorphized
//! exactly that instance for the mentioning body.
//!
//! The mention itself is fully present in the compiler's
//! internal MIR, which this crate already reads through the
//! installed compiler context for the questions Stable MIR
//! cannot answer (see `tail_call` and `global_asm`). The
//! operand is paired with its internal counterpart by
//! position: the mentioning body's definition is the local
//! function definition whose definition span starts where
//! the Stable MIR body's span starts (the body span covers
//! the whole item, the definition span its signature), and
//! inside that definition's internal body
//! the operand at the same block and operand index is the same
//! operand (both bodies are the compiler's optimized MIR of
//! the same definition, in the same order). The internal
//! operand's constant has the `FnDef` type the stable form
//! dropped, so the instance resolves through the ordinary
//! guarded resolution and is recorded as a constant function
//! mention (`Converter::note_const_fn`), which the instance
//! collection converts like any other constant-named function.
//!
//! The pairing is best-effort by construction: a body with no
//! matching local definition (a closure body, an instantiated
//! body whose optimized form diverged), an operand that is not
//! a `SymFn` at the paired position, or an instance that does
//! not resolve (a still-parametric mention in a generic
//! definition's own body) all yield `None`, and the operand
//! keeps exactly the treatment it has today.

use super::*;

/// The monomorphic instance an inline-asm `SymFn` operand
/// denotes, resolved through the compiler's internal MIR (see
/// the module docs), or `None` when the operand cannot be
/// paired or the mention does not resolve.
pub(crate) fn asm_sym_fn_instance(
    body: &mir::Body,
    bb_index: usize,
    op_index: usize,
) -> Option<Instance> {
    screen_question(|| {
        let tcx = compiler_tcx()?;
        let internal_span = rustc_public::rustc_internal::internal(tcx, body.span);
        // The mentioning body's definition: the local function
        // definition whose definition span starts where the
        // body's span starts.
        // (An instantiated body shares its definition's span;
        // its internal counterpart is the definition's own
        // body, whose mentions of the definition's parameters
        // do not resolve below — the concrete re-mention in a
        // monomorphic body is the case this serves.)
        let mut mentioning = None;
        for def in rustc_public::local_crate().fn_defs() {
            let internal_id = rustc_public::rustc_internal::internal(tcx, def.def_id());
            if tcx.def_span(internal_id).lo() == internal_span.lo() {
                mentioning = Some(internal_id);
                break;
            }
        }
        let mentioning = mentioning?;
        let internal_body = tcx.optimized_mir(mentioning);
        let block = internal_body.basic_blocks.iter().nth(bb_index)?;
        let rustc_middle::mir::TerminatorKind::InlineAsm { operands, .. } =
            &block.terminator().kind
        else {
            return None;
        };
        let op = operands.get(op_index)?;
        let rustc_middle::mir::InlineAsmOperand::SymFn { value } = op else {
            return None;
        };
        let internal_ty = value.const_.ty();
        // Only a local-crate target is credited: the asm call
        // model resolves call targets among the local crate's
        // definitions (see `asm_call_sig`), and a `sym` operand
        // naming another crate's function stays outside the
        // evaluable class exactly as before.
        if let rustc_middle::ty::TyKind::FnDef(def_id, _) = internal_ty.kind() {
            if def_id.krate != rustc_span::def_id::LOCAL_CRATE {
                return None;
            }
        }
        let public_ty: Ty = rustc_public::rustc_internal::stable(internal_ty);
        let TyKind::RigidTy(RigidTy::FnDef(def, args)) = guarded_ty_kind(&public_ty)? else {
            return None;
        };
        resolve_instance_guarded(def, &args)
    })
}

/// Whether the function an asm `sym` operand references by
/// `referenced` (the raw form's spelling, generic arguments
/// included) is the definition named `def_name`: the plain
/// match of [`asm_ref_matches_def`], or the same match with
/// the reference's trailing generic-argument list removed
/// (`test::type_generic::<u8>` names the definition
/// `test::type_generic`).
pub(crate) fn asm_sym_ref_matches_def(def_name: &str, referenced: &str) -> bool {
    if asm_ref_matches_def(def_name, referenced) {
        return true;
    }
    let Some(stripped) = strip_trailing_generic_args(referenced) else {
        return false;
    };
    asm_ref_matches_def(def_name, &stripped)
}

/// A reference with its trailing balanced generic-argument
/// list removed (`foo::<u8, 42>` -> `foo`), or `None` when the
/// reference does not end in such a list.
fn strip_trailing_generic_args(referenced: &str) -> Option<String> {
    let bytes = referenced.as_bytes();
    if bytes.last() != Some(&b'>') {
        return None;
    }
    let mut depth = 0usize;
    let mut i = bytes.len();
    while i > 0 {
        i -= 1;
        match bytes[i] {
            b'>' => depth += 1,
            b'<' => {
                depth -= 1;
                if depth == 0 {
                    // The list must be spelled `::<...>`.
                    if i >= 2 && &referenced[i - 2..i] == "::" {
                        return Some(referenced[..i - 2].to_string());
                    }
                    return None;
                }
            }
            _ => {}
        }
    }
    None
}
