//! Clone shim bodies, materialized through the compiler's
//! internal MIR.
//!
//! The `Clone` impls of the tuple types are compiler
//! generated: they have no item definition of their own, and
//! rustc_public reports an instance of one as
//! `InstanceKind::Shim` with no Stable MIR body
//! (`Instance::has_body()` is false and `Instance::body()`
//! returns `None`). Every demand for such an instance — a
//! direct call in an instantiated body, or the fn-item
//! constant a generic adapter materializes (an iterator's
//! `cloned` stores `<T as Clone>::clone` as a function
//! pointer) — therefore records "no MIR body available", and
//! a call through the value resolves by the bare trait name
//! instead: the first converted instance of the trait
//! method, whatever its `Self` type happens to be, runs with
//! the tuple as its receiver and reads the first field
//! through the wrong type's shape.
//!
//! The body is, however, fully present in the compiler's
//! internal MIR — the shim the code generator materializes
//! (`tcx.instance_mir` on the shim instance) — so the fetch
//! mirrors rustc_public_bridge's own body builder step for
//! step, as the tail-call and unsafe-binder fetches in this
//! module do: clone the instance's MIR, instantiate it into
//! the fully-monomorphized environment, evaluate every
//! constant operand, and convert the result through the
//! bridge's internal-to-stable conversion. This is a Stable
//! MIR gap filled at the driver/conversion boundary, where
//! this crate already reads the internal view for the
//! questions Stable MIR cannot answer; no other input path
//! is created. Only the clone shim is materialized here:
//! the remaining shim kinds are served by their own routes
//! (drop glue by the drop demand, fn-pointer shims by the
//! constant passes that follow them to the closure they
//! forward to).

use super::*;

/// Whether `inst` is a compiler-generated `Clone` shim
/// instance (see the module docs): the Stable MIR kind is
/// `Shim`, and the internal kind is the clone shim. Cheap
/// enough to ask on a demand path that only needs to know
/// whether the instance's body materializes at all.
pub fn is_clone_shim_instance(inst: &Instance) -> bool {
    if !matches!(inst.kind, rustc_public::mir::mono::InstanceKind::Shim) {
        return false;
    }
    screen_question(|| {
        let tcx = compiler_tcx()?;
        let internal = rustc_public::rustc_internal::internal(tcx, inst.clone());
        Some(matches!(
            internal.def,
            rustc_middle::ty::InstanceKind::Shim(
                rustc_middle::ty::ShimKind::Clone(..)
            )
        ))
    })
    .unwrap_or(false)
}

/// The monomorphized Stable MIR body of a `Clone` shim
/// instance (see the module docs), or `None` when the
/// instance is not a clone shim, when no compiler context
/// is installed, or when the internal materialization
/// cannot be carried out (a constant whose evaluation
/// stays too generic is the known case: the ordinary
/// fetch's classification of that failure must not be
/// papered over, so this path simply declines).
pub fn clone_shim_body(inst: &Instance) -> Option<mir::Body> {
    if !matches!(inst.kind, rustc_public::mir::mono::InstanceKind::Shim) {
        return None;
    }
    screen_question(|| {
        let tcx = compiler_tcx()?;
        let internal = rustc_public::rustc_internal::internal(tcx, inst.clone());
        if !matches!(
            internal.def,
            rustc_middle::ty::InstanceKind::Shim(
                rustc_middle::ty::ShimKind::Clone(..)
            )
        ) {
            return None;
        }
        let body = tcx.instance_mir(internal.def);
        // A shim body is a function body, never an anonymous
        // constant, so the bridge's body builder always takes
        // its instantiation branch for it.
        let mut mono = internal.instantiate_mir_and_normalize_erasing_regions(
            tcx,
            rustc_middle::ty::TypingEnv::fully_monomorphized(),
            rustc_middle::ty::EarlyBinder::bind(tcx, body.clone()),
        );
        let mut eval = ShimConstOperandEval { tcx, too_generic: false };
        rustc_middle::mir::visit::MutVisitor::visit_body(&mut eval, &mut mono);
        if eval.too_generic {
            return None;
        }
        Some(rustc_public::rustc_internal::stable(mono))
    })
}

/// The constant-operand evaluation rustc_public_bridge's
/// body builder applies to a monomorphized body (see
/// `tail_call_erased_body`'s copy): every constant operand
/// is replaced by its evaluated value; a too-generic
/// evaluation only marks the visitor, and the caller
/// abandons this path.
struct ShimConstOperandEval<'tcx> {
    tcx: rustc_middle::ty::TyCtxt<'tcx>,
    too_generic: bool,
}

impl<'tcx> rustc_middle::mir::visit::MutVisitor<'tcx> for ShimConstOperandEval<'tcx> {
    fn tcx(&self) -> rustc_middle::ty::TyCtxt<'tcx> {
        self.tcx
    }

    fn visit_const_operand(
        &mut self,
        constant: &mut rustc_middle::mir::ConstOperand<'tcx>,
        location: rustc_middle::mir::Location,
    ) {
        let const_ = constant.const_;
        let val = match const_.eval(
            self.tcx,
            rustc_middle::ty::TypingEnv::fully_monomorphized(),
            constant.span,
        ) {
            Ok(v) => v,
            Err(rustc_middle::mir::interpret::ErrorHandled::Reported(..)) => return,
            Err(rustc_middle::mir::interpret::ErrorHandled::TooGeneric(..)) => {
                self.too_generic = true;
                return;
            }
        };
        let ty = constant.ty();
        constant.const_ = rustc_middle::mir::Const::Val(val, ty);
        self.super_const_operand(constant, location);
    }
}
