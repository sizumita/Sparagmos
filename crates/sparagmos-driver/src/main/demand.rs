//! Demand-driven body acquisition: drop, clone, wake, dyn and iterator-next instances demanded by converted bodies.

use super::*;

/// Convert one local body (an item-loop body, or a constant body
/// obtained from the item itself) and record the outcome; a
/// successfully converted body also becomes a reachability seed.
#[allow(clippy::too_many_arguments)]
pub(crate) fn convert_local_body(
    conv: &mut Converter,
    report: &mut ConversionReport,
    bodies: &mut Vec<(String, Body)>,
    body_def_ids: &mut Vec<sparagmos_mir::DefId>,
    body_def_names: &mut Vec<String>,
    seed_bodies: &mut Vec<rustc_public::mir::Body>,
    name: String,
    def_id: sparagmos_mir::DefId,
    body: rustc_public::mir::Body,
) {
    let blocks = body.blocks.len();
    let locals = body.locals().len();
    let arg_count = body.arg_locals().len();
    match convert_body_isolated(&mut *conv, &body) {
        Ok(converted) => {
            seed_bodies.push(body);
            bodies.push((name.clone(), converted));
            body_def_ids.push(def_id);
            body_def_names.push(name.clone());
            report.functions.push(FnReport {
                name,
                blocks,
                locals,
                arg_count,
                outcome: FnOutcome::Converted,
            });
        }
        Err(errs) => {
            let mut reasons: BTreeMap<String, usize> = BTreeMap::new();
            for e in errs {
                *reasons.entry(e).or_default() += 1;
            }
            report.functions.push(FnReport {
                name,
                blocks,
                locals,
                arg_count,
                outcome: FnOutcome::Skipped { reasons },
            });
        }
    }
}

/// The local crate's `Drop` impl methods, keyed by their full
/// instance-style name (`<crate::Type as std::ops::Drop>::drop`).
/// The trait method declaration itself is not among a crate's
/// function definitions, but every impl method is, and resolving
/// an impl method with the self type's generic arguments yields
/// the monomorphic destructor instance directly.
fn local_drop_impl_methods() -> sparagmos_mir::FastMap<String, rustc_public::ty::FnDef> {
    drop_impl_methods(rustc_public::local_crate().fn_defs())
}

/// The `Drop::drop` methods of one crate's function definitions,
/// keyed by the self type's path without its parameter list
/// (see `local_drop_impl_methods`).
fn drop_impl_methods(
    fn_defs: Vec<rustc_public::ty::FnDef>,
) -> sparagmos_mir::FastMap<String, rustc_public::ty::FnDef> {
    let mut out = sparagmos_mir::FastMap::default();
    for f in fn_defs {
        let name = f.name();
        if !(name.ends_with(" as std::ops::Drop>::drop")
            || name.ends_with(" as core::ops::Drop>::drop")
            || name.ends_with(" as std::ops::Drop>::pin_drop")
            || name.ends_with(" as core::ops::Drop>::pin_drop"))
        {
            continue;
        }
        // `<SELF as ...::Drop>::drop`: the key is the self type's
        // canonical path (see `drop_type_key`). The self type is
        // the part of the leading balanced group before its
        // top-level ` as ` separator -- splitting at the first
        // ` as ` in the raw name is wrong for a type defined
        // inside another impl's method (a cleanup guard inside a
        // `drop` method is the common shape): its name is
        // `<<OUTER<..> as ..>::method::Local<..> as ..>::drop`,
        // whose first ` as ` belongs to the OUTER type's group.
        let Some(inner_end) = balanced_group_end(&name, 0) else {
            continue;
        };
        let inner = &name[1..inner_end];
        let Some(as_pos) = top_level_as_pos(inner) else {
            continue;
        };
        let base = drop_type_key(&inner[..as_pos]);
        out.entry(base).or_insert(f);
    }
    out
}

/// The byte index of the `>` matching the `<` at byte `open`
/// in `s`, or `None` when the group never closes.
fn balanced_group_end(s: &str, open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (i, ch) in s.char_indices() {
        if i < open {
            continue;
        }
        match ch {
            '<' => depth += 1,
            '>' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// The byte position of the last top-level (outside every
/// `<...>` group) ` as ` separator in `s`, or `None` when there
/// is none. A rendered ` as ` separator is the last one at the
/// top level: the trait path after it contains no separator.
fn top_level_as_pos(s: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut found = None;
    let mut offset = 0usize;
    let mut rest = s;
    while !rest.is_empty() {
        if depth == 0 && rest.starts_with(" as ") {
            found = Some(offset);
            offset += 4;
            rest = &rest[4..];
            continue;
        }
        let ch = rest.chars().next().expect("non-empty");
        match ch {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            _ => {}
        }
        offset += ch.len_utf8();
        rest = &rest[ch.len_utf8()..];
    }
    found
}

/// The key under which a type's `Drop` impl is recorded (by
/// `drop_impl_methods`) and looked up (by the demand and
/// certification passes): the type's canonical path, computed
/// identically from the impl method's self-type rendering and
/// from a candidate ADT's rendered name. The canonical path is
/// the rendered path with every `<...>` group removed, except
/// that a `<X as Trait>` group -- the rendering of a type whose
/// path passes through an impl, as for a type defined inside
/// another item's body -- stands for X itself and is replaced
/// by X's canonical path. Both sides render such a nested type
/// through the enclosing impl (the ADT as
/// `<OUTER<..> as ..>::method::Local`, its impl method as
/// `<<OUTER<..> as ..>::method::Local<..> as ..::Drop>::drop`),
/// and only the canonical path makes the two renderings meet,
/// at `OUTER::method::Local`.
fn drop_type_key(rendered: &str) -> String {
    let mut out = String::with_capacity(rendered.len());
    let mut rest = rendered;
    while !rest.is_empty() {
        if rest.starts_with('<') {
            match balanced_group_end(rest, 0) {
                Some(end) => {
                    let inner = &rest[1..end];
                    if let Some(as_pos) = top_level_as_pos(inner) {
                        out.push_str(&drop_type_key(&inner[..as_pos]));
                    }
                    rest = &rest[end + 1..];
                    continue;
                }
                None => {
                    // An unbalanced group: keep the remainder
                    // verbatim rather than invent a key.
                    out.push_str(rest);
                    break;
                }
            }
        }
        let ch = rest.chars().next().expect("non-empty");
        out.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    out
}

/// Cap on drop-impl bodies demanded per program, mirroring the
/// reachability collection's cap.
const MAX_DEMANDED_DTOR_BODIES: usize = 256;

/// The type of the place a `Drop` terminator drops, following the
/// place's projections. `None` when a projection's resulting type
/// cannot be determined locally (the demand pass then simply does
/// not see this drop; conversion reports it as before).
fn drop_place_ty(body: &rustc_public::mir::Body, place: &rustc_public::mir::Place) -> Option<Ty> {
    use rustc_public::mir::ProjectionElem as P;
    let mut ty = body.locals().get(place.local)?.ty;
    for elem in &place.projection {
        // The intermediate types are of unknown provenance (a
        // projection can step onto any field type), so their
        // kinds go through the guarded question; an unaskable
        // intermediate type ends the walk with `None`, the same
        // answer the unrecognized shapes below give.
        ty = match elem {
            P::Field(_, t) => *t,
            P::Deref => match sparagmos_driver::convert::guarded_ty_kind(&ty)? {
                TyKind::RigidTy(RigidTy::Ref(_, inner, _)) => inner,
                TyKind::RigidTy(RigidTy::RawPtr(inner, _)) => inner,
                TyKind::RigidTy(RigidTy::Adt(def, ref args)) => {
                    // `Box<T>` dereferences to `T`.
                    if def.name() != "std::boxed::Box" {
                        return None;
                    }
                    args.0.iter().find_map(|a| match a {
                        GenericArgKind::Type(t) => Some(*t),
                        _ => None,
                    })?
                }
                _ => return None,
            },
            P::Index(_) | P::ConstantIndex { .. } | P::Subslice { .. } => {
                match sparagmos_driver::convert::guarded_ty_kind(&ty)? {
                    TyKind::RigidTy(RigidTy::Array(elem, _)) => elem,
                    TyKind::RigidTy(RigidTy::Slice(elem)) => elem,
                    _ => return None,
                }
            }
            P::Downcast(_) => ty,
            P::OpaqueCast(t) => *t,
        };
    }
    Some(ty)
}

/// Every place in `body` whose projection contains a
/// `Downcast` step (see the certification candidate scan in
/// `certify_drop_trivial` / `certify_drop_no_impl`).
fn downcast_places(body: &rustc_public::mir::Body) -> Vec<rustc_public::mir::Place> {
    use rustc_public::mir::{Operand, ProjectionElem, Rvalue, StatementKind, TerminatorKind};
    fn operand_place<'a>(op: &'a Operand, out: &mut Vec<&'a rustc_public::mir::Place>) {
        if let Operand::Copy(place) | Operand::Move(place) = op {
            out.push(place);
        }
    }
    fn rvalue_places<'a>(rv: &'a Rvalue, out: &mut Vec<&'a rustc_public::mir::Place>) {
        match rv {
            Rvalue::Use(op, _)
            | Rvalue::Repeat(op, _)
            | Rvalue::Cast(_, op, _)
            | Rvalue::UnaryOp(_, op) => operand_place(op, out),
            Rvalue::BinaryOp(_, l, r) | Rvalue::CheckedBinaryOp(_, l, r) => {
                operand_place(l, out);
                operand_place(r, out);
            }
            Rvalue::Aggregate(_, ops) => {
                for op in ops {
                    operand_place(op, out);
                }
            }
            Rvalue::Ref(_, _, place)
            | Rvalue::AddressOf(_, place)
            | Rvalue::Len(place)
            | Rvalue::Discriminant(place) => out.push(place),
            _ => {}
        }
    }
    let mut refs: Vec<&rustc_public::mir::Place> = Vec::new();
    for bb in &body.blocks {
        for stmt in &bb.statements {
            match &stmt.kind {
                StatementKind::Assign(place, rv) => {
                    refs.push(place);
                    rvalue_places(rv, &mut refs);
                }
                StatementKind::SetDiscriminant { place, .. } => refs.push(place),
                StatementKind::Intrinsic(intr) => match intr {
                    rustc_public::mir::NonDivergingIntrinsic::Assume(op) => {
                        operand_place(op, &mut refs)
                    }
                    rustc_public::mir::NonDivergingIntrinsic::CopyNonOverlapping(cno) => {
                        operand_place(&cno.src, &mut refs);
                        operand_place(&cno.dst, &mut refs);
                        operand_place(&cno.count, &mut refs);
                    }
                },
                _ => {}
            }
        }
        match &bb.terminator.kind {
            TerminatorKind::Drop { place, .. } => refs.push(place),
            TerminatorKind::Call {
                func,
                args,
                destination,
                ..
            } => {
                operand_place(func, &mut refs);
                for arg in args {
                    operand_place(arg, &mut refs);
                }
                refs.push(destination);
            }
            TerminatorKind::SwitchInt { discr, .. } => operand_place(discr, &mut refs),
            TerminatorKind::Assert { cond, .. } => operand_place(cond, &mut refs),
            _ => {}
        }
    }
    refs.into_iter()
        .filter(|place| {
            place
                .projection
                .iter()
                .any(|elem| matches!(elem, ProjectionElem::Downcast(_)))
        })
        .cloned()
        .collect()
}

/// Whether the type tree of `ty` contains an alias type (an
/// associated-type projection, an inherent alias or an opaque
/// type) anywhere the substitution in `drop_candidates` would
/// carry it: ADT and closure arguments, tuple elements, array
/// and slice elements, and reference / raw-pointer pointees.
/// Kinds are asked through the guarded question, and a type
/// whose kind cannot be asked for — or a tree deeper than the
/// cap — counts as containing one: the screen exists to keep
/// the compiler's normalization out of shapes it can fail on,
/// so doubt resolves to not substituting.
fn type_tree_has_alias(ty: &Ty, depth: usize) -> bool {
    if depth >= 8 {
        return true;
    }
    let Some(kind) = sparagmos_driver::convert::guarded_ty_kind(ty) else {
        return true;
    };
    match kind {
        TyKind::Alias(..) => true,
        TyKind::RigidTy(RigidTy::Adt(_, args)) | TyKind::RigidTy(RigidTy::Closure(_, args)) => {
            args.0.iter().any(|a| match a {
                GenericArgKind::Type(t) => type_tree_has_alias(t, depth + 1),
                _ => false,
            })
        }
        TyKind::RigidTy(RigidTy::Tuple(ts)) => {
            ts.iter().any(|t| type_tree_has_alias(t, depth + 1))
        }
        TyKind::RigidTy(RigidTy::Array(elem, _) | RigidTy::Slice(elem)) => {
            type_tree_has_alias(&elem, depth + 1)
        }
        TyKind::RigidTy(RigidTy::Ref(_, inner, _) | RigidTy::RawPtr(inner, _)) => {
            type_tree_has_alias(&inner, depth + 1)
        }
        // A function pointer's signature is part of the type
        // tree for this screen's purpose: folding a substituted
        // field type back to Stable MIR normalizes the aliases
        // inside the signature exactly like the ones in an ADT's
        // arguments (a query cache's fingerprint function type,
        // `fn(&mut StableHashState, &QueryCache::Value) ->
        // Fingerprint`, is the shape that reached the fold
        // through a vtable struct's function-pointer field).
        TyKind::RigidTy(RigidTy::FnPtr(..)) => fn_sig_tree_has_alias(ty, depth),
        TyKind::RigidTy(RigidTy::FnDef(_, args)) => {
            args.0.iter().any(|a| match a {
                GenericArgKind::Type(t) => type_tree_has_alias(t, depth + 1),
                _ => false,
            }) || fn_sig_tree_has_alias(ty, depth)
        }
        // A trait object's projection bindings carry types the
        // same fold normalizes; walk the predicates' arguments
        // and type terms.
        TyKind::RigidTy(RigidTy::Dynamic(bounds, _)) => bounds.iter().any(|b| match &b.value {
            rustc_public::ty::ExistentialPredicate::Trait(t) => t
                .generic_args
                .0
                .iter()
                .any(|a| match a {
                    GenericArgKind::Type(t) => type_tree_has_alias(t, depth + 1),
                    _ => false,
                }),
            rustc_public::ty::ExistentialPredicate::Projection(p) => {
                p.generic_args.0.iter().any(|a| match a {
                    GenericArgKind::Type(t) => type_tree_has_alias(t, depth + 1),
                    _ => false,
                }) || matches!(&p.term, rustc_public::ty::TermKind::Type(t)
                        if type_tree_has_alias(t, depth + 1))
            }
            _ => false,
        }),
        _ => false,
    }
}

/// Whether the signature of a function-shaped type (a function
/// pointer or a function definition) mentions an alias in any
/// input or output type, at the next depth of
/// [`type_tree_has_alias`]. An unreadable signature counts as
/// mentioning one: the screen's safe direction is to skip the
/// substitution.
fn fn_sig_tree_has_alias(ty: &Ty, depth: usize) -> bool {
    let Some(kind) = sparagmos_driver::convert::guarded_ty_kind(ty) else {
        return true;
    };
    let Some(sig) = kind.fn_sig() else {
        return true;
    };
    let sig = sig.skip_binder();
    sig.inputs()
        .iter()
        .any(|t| type_tree_has_alias(t, depth + 1))
        || type_tree_has_alias(&sig.output(), depth + 1)
}

/// Collect every ADT instantiation in the type tree of `ty` —
/// the type itself, its generic arguments, its variants' field
/// types (with the arguments substituted), tuple elements, array
/// elements and closure captures — as drop-impl demand candidates.
/// References and raw pointers are not followed (their pointees
/// are not dropped with the value), and aliases are left alone
/// (their expansion is not available locally).
fn drop_candidates(
    ty: &Ty,
    out: &mut Vec<(Ty, rustc_public::ty::AdtDef, GenericArgs)>,
    seen: &mut sparagmos_mir::FastSet<Ty>,
) {
    // The dedup key is the type value itself, never a debug
    // rendering: rendering a `Ty` asks its kind, which panics
    // for the types this walk must tolerate (a coroutine-closure
    // type nested in the arguments). The interned identity is
    // exact for this purpose. Every type is deduped, not just
    // ADTs: the walk's result is a set of ADT instantiations,
    // and re-walking a type this walk has already visited can
    // only re-find candidates already collected, so skipping
    // the re-walk changes nothing it reports. It changes
    // everything about its cost on shared type trees: a closure
    // type spells its captured type twice in its arguments, so
    // a chain of nested closures (each level's type mentioning
    // the previous level's twice) is a DAG with a handful of
    // distinct types whose tree expansion doubles per level -
    // walking it by occurrence is exponential in the nesting
    // depth, walking it by identity is linear.
    if !seen.insert(*ty) {
        return;
    }
    // The walk reaches every type in the dropped places' trees,
    // including types whose kind rustc_public cannot answer for
    // (coroutine-closure types panic inside `Ty::kind`); the
    // guarded question is the driver's standing convention for
    // types of unknown provenance. An unaskable type contributes
    // no candidates, exactly like the shapes the walk does not
    // descend into.
    let Some(kind) = sparagmos_driver::convert::guarded_ty_kind(ty) else {
        return;
    };
    match kind {
        TyKind::RigidTy(RigidTy::Adt(def, args)) => {
            out.push((*ty, def, args.clone()));
            for a in &args.0 {
                if let GenericArgKind::Type(t) = a {
                    drop_candidates(t, out, seen);
                }
            }
            for variant in def.variants() {
                for field in variant.fields() {
                    let declared = field.ty();
                    // Substituting the instance's arguments into
                    // a field type makes the compiler fold the
                    // result back to Stable MIR, which normalizes
                    // every alias the substituted type contains —
                    // and an associated-type projection whose
                    // arguments the erasing-regions folder cannot
                    // normalize fails there. The failure is not
                    // containable after the fact: alongside the
                    // panic, the compiler records a delayed bug,
                    // which the end of the run flushes as an
                    // abort of the whole compilation. So the
                    // substitution is only attempted when neither
                    // the field's declared tree nor the instance's
                    // arguments contain an alias at all (the
                    // substitution cannot create one). With an
                    // alias present, the declared type is walked
                    // instead: its concrete members still yield
                    // their candidates, and the alias itself is
                    // left alone, as aliases are everywhere in
                    // this walk. The containment stays as a
                    // backstop for shapes the screen cannot see.
                    if type_tree_has_alias(&declared, 0)
                        || args.0.iter().any(|a| match a {
                            GenericArgKind::Type(t) => type_tree_has_alias(t, 0),
                            _ => false,
                        })
                    {
                        drop_candidates(&declared, out, seen);
                        continue;
                    }
                    let Ok(field_ty) = std::panic::catch_unwind(
                        std::panic::AssertUnwindSafe(|| field.ty_with_args(&args)),
                    ) else {
                        continue;
                    };
                    drop_candidates(&field_ty, out, seen);
                }
            }
        }
        TyKind::RigidTy(RigidTy::Tuple(ts)) => {
            for t in &ts {
                drop_candidates(t, out, seen);
            }
        }
        TyKind::RigidTy(RigidTy::Array(elem, _) | RigidTy::Slice(elem)) => {
            drop_candidates(&elem, out, seen);
        }
        TyKind::RigidTy(RigidTy::Closure(_, args)) => {
            for a in &args.0 {
                if let GenericArgKind::Type(t) = a {
                    drop_candidates(t, out, seen);
                }
            }
        }
        _ => {}
    }
}

/// Resolve a `Drop` impl method for a concrete self type.
///
/// `self_args` are the self type's generic arguments, in the
/// self type's declaration order. The impl method's own
/// parameter list is the impl's, whose names and declaration
/// order are the impl author's choice: `impl<V, U> Drop for
/// S<U, V>` is legal and assigns the parameters the other way
/// round, so resolving with the self type's arguments
/// positionally monomorphizes the WRONG instance (the
/// destructor of `S<u16, u8>` for a value of `S<u8, u16>`).
/// The impl's arguments are instead recovered by unifying the
/// impl's self-type pattern (from the impl's trait reference,
/// whose arguments are still the impl's parameters) with the
/// concrete self type. When unification does not determine
/// every impl parameter, the positional resolution is used,
/// as before.
fn resolve_drop_instance(
    impl_fn: &rustc_public::ty::FnDef,
    self_ty: &Ty,
    self_args: &GenericArgs,
) -> Option<rustc_public::mir::mono::Instance> {
    let positional = |args: &GenericArgs| {
        sparagmos_driver::convert::resolve_instance_guarded(*impl_fn, args)
            .filter(|inst| inst.has_body())
    };
    let unified = (|| -> Option<GenericArgs> {
        let parent = impl_fn.def_id().parent()?;
        let impl_def = rustc_public::ty::ImplDef(parent);
        let pattern = impl_def.trait_impl().value.self_ty();
        let mut bindings: sparagmos_mir::FastMap<u32, GenericArgKind> =
            sparagmos_mir::FastMap::default();
        unify_self_ty(&pattern, self_ty, &mut bindings)?;
        let generics = impl_def.generics_of();
        let mut impl_args = Vec::with_capacity(generics.params.len());
        for param in &generics.params {
            impl_args.push(bindings.get(&param.index)?.clone());
        }
        Some(GenericArgs(impl_args))
    })();
    match unified {
        Some(impl_args) => sparagmos_driver::convert::resolve_instance_guarded(*impl_fn, &impl_args)
            .filter(|inst| inst.has_body())
            .or_else(|| positional(self_args)),
        None => positional(self_args),
    }
}

/// Unify an impl's self-type pattern with the concrete self
/// type, recording the generic argument each impl parameter
/// (by parameter index) takes. `None` when the two do not
/// have the same shape, or a concrete pattern argument does
/// not match the concrete type's.
fn unify_self_ty(
    pattern: &Ty,
    concrete: &Ty,
    bindings: &mut sparagmos_mir::FastMap<u32, GenericArgKind>,
) -> Option<()> {
    use rustc_public::ty::{RigidTy, TyKind};
    // Either side's arguments can carry a type whose kind
    // rustc_public cannot answer for; such a pair can only be
    // judged by the identity fallback below.
    let kinds = (
        sparagmos_driver::convert::guarded_ty_kind(pattern),
        sparagmos_driver::convert::guarded_ty_kind(concrete),
    );
    match kinds {
        (Some(TyKind::Param(param)), _) => {
            bindings.insert(param.index, GenericArgKind::Type(*concrete));
            Some(())
        }
        (Some(TyKind::RigidTy(RigidTy::Adt(def_p, args_p))), Some(TyKind::RigidTy(RigidTy::Adt(def_c, args_c)))) => {
            if def_p != def_c || args_p.0.len() != args_c.0.len() {
                return None;
            }
            for (pa, ca) in args_p.0.iter().zip(args_c.0.iter()) {
                unify_self_arg(pa, ca, bindings)?;
            }
            Some(())
        }
        (Some(TyKind::RigidTy(RigidTy::Ref(_, inner_p, _))), Some(TyKind::RigidTy(RigidTy::Ref(_, inner_c, _))))
        | (Some(TyKind::RigidTy(RigidTy::RawPtr(inner_p, _))), Some(TyKind::RigidTy(RigidTy::RawPtr(inner_c, _)))) => {
            unify_self_ty(&inner_p, &inner_c, bindings)
        }
        (Some(TyKind::RigidTy(RigidTy::Tuple(ts_p))), Some(TyKind::RigidTy(RigidTy::Tuple(ts_c)))) => {
            if ts_p.len() != ts_c.len() {
                return None;
            }
            for (tp, tc) in ts_p.iter().zip(ts_c.iter()) {
                unify_self_ty(tp, tc, bindings)?;
            }
            Some(())
        }
        (Some(TyKind::RigidTy(RigidTy::Array(elem_p, _))), Some(TyKind::RigidTy(RigidTy::Array(elem_c, _))))
        | (Some(TyKind::RigidTy(RigidTy::Slice(elem_p))), Some(TyKind::RigidTy(RigidTy::Slice(elem_c)))) => {
            unify_self_ty(&elem_p, &elem_c, bindings)
        }
        // Any other pattern shape must be identical to the
        // concrete type (a fully concrete self type, or a
        // shape this unification does not descend into).
        _ => {
            if pattern == concrete {
                Some(())
            } else {
                None
            }
        }
    }
}

/// Unify one generic argument of a self-type pattern with
/// the concrete argument (see `unify_self_ty`).
fn unify_self_arg(
    pattern: &GenericArgKind,
    concrete: &GenericArgKind,
    bindings: &mut sparagmos_mir::FastMap<u32, GenericArgKind>,
) -> Option<()> {
    use rustc_public::ty::TyConstKind;
    match (pattern, concrete) {
        (GenericArgKind::Type(tp), GenericArgKind::Type(tc)) => {
            unify_self_ty(tp, tc, bindings)
        }
        (GenericArgKind::Const(cp), GenericArgKind::Const(_)) => {
            match cp.kind() {
                TyConstKind::Param(param) => {
                    bindings.insert(param.index, concrete.clone());
                    Some(())
                }
                // A concrete pattern constant must match.
                _ => {
                    if pattern == concrete {
                        Some(())
                    } else {
                        None
                    }
                }
            }
        }
        (GenericArgKind::Lifetime(rp), GenericArgKind::Lifetime(_)) => {
            use rustc_public::ty::RegionKind;
            match &rp.kind {
                RegionKind::ReEarlyParam(region) => {
                    bindings.insert(region.index, concrete.clone());
                    Some(())
                }
                // A concrete pattern region must match.
                _ => {
                    if pattern == concrete {
                        Some(())
                    } else {
                        None
                    }
                }
            }
        }
        _ => None,
    }
}

/// The function definitions of one foreign crate, for the
/// merged foreign scans (`demand_drop_instances`,
/// `certify_drop_no_impl`). Enumerating a crate's functions
/// walks the compiler's metadata tables, and not every crate
/// kind has the entries that walk needs: a proc-macro crate's
/// registered macro items live outside the regular item tables,
/// and enumerating such a crate panics inside the compiler.
/// A crate that cannot be enumerated contributes no definitions
/// to the scan — for a proc-macro crate that is also the exact
/// answer, since its items are not linkable into the compiled
/// program and so cannot hold a `Drop` impl for a type the
/// program can hold. The containment is per crate, in the style
/// of the demand passes' guarded compiler queries: one
/// unenumerable crate must not abort the whole scan (or the
/// conversion with it).
fn foreign_fn_defs(krate: &rustc_public::Crate) -> Vec<rustc_public::ty::FnDef> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| krate.fn_defs()))
        .unwrap_or_default()
}

/// The merged `Drop` impl methods of every external crate,
/// built once on first use and cached in `cache` (see
/// `demand_drop_instances` for why the scan covers every
/// external crate rather than the one a type's name names).
fn foreign_drop_impl_methods(
    cache: &mut Option<sparagmos_mir::FastMap<String, rustc_public::ty::FnDef>>,
) -> &sparagmos_mir::FastMap<String, rustc_public::ty::FnDef> {
    cache.get_or_insert_with(|| {
        let mut defs = Vec::new();
        for krate in rustc_public::external_crates() {
            if !krate.is_local {
                defs.extend(foreign_fn_defs(&krate));
            }
        }
        drop_impl_methods(defs)
    })
}

/// Demand a converted body for the `Drop` impl of every local ADT
/// instantiation that the converted bodies drop (see the call site
/// in `collect`). Each demanded body is converted like a local item
/// and added to the seed bodies, so the reachability collection
/// walks its callees too; demanded bodies are scanned for further
/// drops in turn. An ADT whose impl does not resolve, or whose
/// instance has no body, is left as it was: the interpreter keeps
/// refusing its drop with the reason it already reports.
///
/// The returned accounting credits each converted destructor
/// instance to its impl method's definition (instance count and
/// the first instance's shape) and records each failed conversion
/// under the same definition, so the caller can fold both into
/// the demand accounting: a generic `Drop` impl is itself a
/// deferred definition, and without the credit its placeholder
/// entry would stand against the conversion even though the
/// demanded instance was converted here.
/// The iterator type a call to a modelled consumer of an owned
/// iterator consumes, or `None` when the callee is not such a
/// consumer. The type is the callee generic argument the
/// interpreter's dispatch reads as the iterator type: the first
/// for the `Iterator` methods, the third for
/// `FromIterator::from_iter`, the last for the `Vec` from-iter
/// shim. The modelled consumers drop the iterator inside their
/// real bodies, so both the demand pass and the certification
/// pass treat the type as a drop candidate.
fn consumer_iterator_ty(
    def: &rustc_public::ty::FnDef,
    args: &rustc_public::ty::GenericArgs,
) -> Option<Ty> {
    let nth = match def.name().as_str() {
        "std::iter::Iterator::collect"
        | "std::iter::Iterator::count"
        | "std::iter::Iterator::fold"
        | "std::iter::Iterator::for_each" => Some(0),
        "std::iter::FromIterator::from_iter" => Some(2),
        "std::vec::spec_from_iter_nested::SpecFromIterNested::from_iter" => None,
        _ => return None,
    };
    let types: Vec<&Ty> = args
        .0
        .iter()
        .filter_map(|a| match a {
            GenericArgKind::Type(t) => Some(t),
            _ => None,
        })
        .collect();
    match nth {
        Some(i) => types.get(i).map(|t| **t),
        None => types.last().map(|t| **t),
    }
}

/// The callable type a call to a modelled consumer hands over
/// by value, or `None` when the callee is not such a consumer.
/// The consumer drops the callable when it finishes with it,
/// inside the interpreter's modelled machine, where no `Drop`
/// terminator for it exists in any collected body; the
/// interpreter accounts for that glue when it converts the
/// call, which needs the same destructor bodies a terminator
/// would demand. The standing shape is a closure capturing a
/// guard whose `Drop` commits the operation the closure was
/// built for: `Vec::extend`'s trusted path moves a
/// `SetLenOnDrop` guard into the `for_each` closure, and the
/// vector's new length exists only if that guard's destructor
/// runs. The type is the callee generic argument the
/// interpreter's conversion reads as the callable type: the
/// third for `fold` / `try_fold` (after the self type and the
/// accumulator), the second for `for_each`.
fn consumer_callable_ty(
    def: &rustc_public::ty::FnDef,
    args: &rustc_public::ty::GenericArgs,
) -> Option<Ty> {
    let nth = match def.name().as_str() {
        "std::iter::Iterator::fold" | "std::iter::Iterator::try_fold" => 2,
        "std::iter::Iterator::for_each" => 1,
        _ => return None,
    };
    let types: Vec<&Ty> = args
        .0
        .iter()
        .filter_map(|a| match a {
            GenericArgKind::Type(t) => Some(t),
            _ => None,
        })
        .collect();
    types.get(nth).map(|t| **t)
}

/// Whether a `RangeFrom` over a primitive integer or
/// float occurs anywhere in the type's generic arguments
/// (the machine's state form for such a range is the bare
/// start value, which a converted body's nested place
/// steps do not accept). The walk is depth-bounded; type
/// arguments repeat long before the bound matters.
fn ty_contains_primitive_range_from(ty: &Ty, depth: usize) -> bool {
    if depth > 8 {
        return false;
    }
    match sparagmos_driver::convert::guarded_ty_kind(ty) {
        Some(TyKind::RigidTy(RigidTy::Adt(def, args))) => {
            if def.name() == "std::ops::RangeFrom" {
                if let Some(rustc_public::ty::GenericArgKind::Type(inner)) =
                    args.0.iter().next()
                {
                    match sparagmos_driver::convert::guarded_ty_kind(inner) {
                        Some(TyKind::RigidTy(RigidTy::Int(_)))
                        | Some(TyKind::RigidTy(RigidTy::Uint(_)))
                        | Some(TyKind::RigidTy(RigidTy::Float(_))) => return true,
                        _ => {}
                    }
                }
            }
            args.0.iter().any(|arg| match arg {
                rustc_public::ty::GenericArgKind::Type(inner) => {
                    ty_contains_primitive_range_from(inner, depth + 1)
                }
                _ => false,
            })
        }
        Some(TyKind::RigidTy(RigidTy::Ref(_, inner, _))) => {
            ty_contains_primitive_range_from(&inner, depth + 1)
        }
        _ => false,
    }
}

/// The source iterator type a call to a modelled adapter
/// constructor hands to the adapter, or `None` when the
/// callee is not such a constructor. An adapter's step is
/// served by the interpreter's modelled machine, which steps
/// the source through its own tag (see `next_call_self_ty`
/// for the same judgement on a direct `next` call), so the
/// source type is a demand root for the `next` demand
/// exactly as a drained consumer's type is: a composition
/// whose only named call is an adapter constructor -- a
/// guest iterator `.map`ped and handed on to generic code,
/// say -- names its source nowhere else, and without the
/// root the source's `next` body is never demanded. The
/// root's own candidate is narrow: a source type is made
/// a candidate only when it is a `Map` whose stepped
/// chain does not bottom out in a primitive `RangeFrom`
/// (see the candidate push in
/// `demand_iterator_next_instances`); every other source
/// contributes only its guest leaves to the candidate
/// walk. The stepped source of every constructor here is
/// its first type argument.
fn adapter_source_ty(
    def: &rustc_public::ty::FnDef,
    args: &rustc_public::ty::GenericArgs,
) -> Option<Ty> {
    match def.name().as_str() {
        "std::iter::Iterator::map"
        | "core::iter::Iterator::map"
        | "std::iter::Iterator::filter"
        | "core::iter::Iterator::filter"
        | "std::iter::Iterator::filter_map"
        | "core::iter::Iterator::filter_map"
        | "std::iter::Iterator::flat_map"
        | "core::iter::Iterator::flat_map"
        | "std::iter::Iterator::flatten"
        | "core::iter::Iterator::flatten"
        | "std::iter::Iterator::zip"
        | "core::iter::Iterator::zip"
        | "std::iter::Iterator::chain"
        | "core::iter::Iterator::chain"
        | "std::iter::Iterator::take"
        | "core::iter::Iterator::take"
        | "std::iter::Iterator::skip"
        | "core::iter::Iterator::skip"
        | "std::iter::Iterator::step_by"
        | "core::iter::Iterator::step_by"
        | "std::iter::Iterator::enumerate"
        | "core::iter::Iterator::enumerate"
        | "std::iter::Iterator::peekable"
        | "core::iter::Iterator::peekable"
        | "std::iter::Iterator::rev"
        | "core::iter::Iterator::rev"
        | "std::iter::Iterator::fuse"
        | "core::iter::Iterator::fuse"
        | "std::iter::Iterator::inspect"
        | "core::iter::Iterator::inspect"
        | "std::iter::Iterator::copied"
        | "core::iter::Iterator::copied"
        | "std::iter::Iterator::cloned"
        | "core::iter::Iterator::cloned"
        | "std::iter::Iterator::cycle"
        | "core::iter::Iterator::cycle"
        | "std::iter::Iterator::skip_while"
        | "core::iter::Iterator::skip_while"
        | "std::iter::Iterator::take_while"
        | "core::iter::Iterator::take_while"
        | "std::iter::Iterator::scan"
        | "core::iter::Iterator::scan"
        | "std::iter::Iterator::map_while"
        | "core::iter::Iterator::map_while"
        | "std::iter::Iterator::by_ref"
        | "core::iter::Iterator::by_ref"
        | "std::iter::Iterator::nth"
        | "core::iter::Iterator::nth" => args
            .0
            .iter()
            .filter_map(|a| match a {
                GenericArgKind::Type(t) => Some(*t),
                _ => None,
            })
            .next(),
        _ => None,
    }
}

/// The second source iterator type a call to a two-source
/// modelled adapter constructor hands to the adapter, or
/// `None` when the callee is not such a constructor: a
/// `zip` or `chain` machine steps both of its sources
/// through their own tags, so the second source is a demand
/// root for the `next` demand on the same terms as the
/// first (see `adapter_source_ty`).
fn adapter_second_source_ty(
    def: &rustc_public::ty::FnDef,
    args: &rustc_public::ty::GenericArgs,
) -> Option<Ty> {
    match def.name().as_str() {
        "std::iter::Iterator::zip"
        | "core::iter::Iterator::zip"
        | "std::iter::Iterator::chain"
        | "core::iter::Iterator::chain" => args
            .0
            .iter()
            .filter_map(|a| match a {
                GenericArgKind::Type(t) => Some(*t),
                _ => None,
            })
            .nth(1),
        _ => None,
    }
}

/// Collect drop candidates from one body's own drops: the
/// places its `Drop` terminators drop, the pointees of its
/// unsizing casts, its `std::mem::drop` arguments and the
/// iterators its modelled owned-iterator consumers consume.
/// Shared by the seed-body scan in `demand_drop_instances`
/// and the drop-glue expansion there, which scans the
/// compiler's own `drop_in_place` shim bodies with the same
/// extractors.
fn drop_scan_body(
    body: &rustc_public::mir::Body,
    candidates: &mut Vec<(Ty, rustc_public::ty::AdtDef, GenericArgs)>,
    seen: &mut sparagmos_mir::FastSet<Ty>,
) {
    for bb in &body.blocks {
        let rustc_public::mir::TerminatorKind::Drop { place, .. } = &bb.terminator.kind
        else {
            continue;
        };
        if let Some(ty) = drop_place_ty(body, place) {
            drop_candidates(&ty, candidates, seen);
        }
    }
    // An unsizing cast to a trait object makes the
    // source pointee droppable through the object's
    // vtable: the converter builds the pointee's glue
    // into the cast, which needs the same destructor
    // bodies a terminator would demand. The pointee of
    // the cast operand (a reference, raw pointer or box
    // around it, or the value itself) is a candidate.
    for bb in &body.blocks {
        for stmt in &bb.statements {
            let rustc_public::mir::StatementKind::Assign(
                _,
                rustc_public::mir::Rvalue::Cast(
                    rustc_public::mir::CastKind::PointerCoercion(
                        rustc_public::mir::PointerCoercion::Unsize,
                    ),
                    operand,
                    target,
                ),
            ) = &stmt.kind
            else {
                continue;
            };
            let Some(target_kind) =
                sparagmos_driver::convert::guarded_ty_kind(target)
            else {
                continue;
            };
            if !matches!(target_kind, TyKind::RigidTy(RigidTy::Dynamic(..)))
                && !matches!(target_kind, TyKind::RigidTy(RigidTy::Adt(..)))
            {
                continue;
            }
            let (rustc_public::mir::Operand::Copy(place)
            | rustc_public::mir::Operand::Move(place)) = operand
            else {
                continue;
            };
            let Some(src) = drop_place_ty(body, place) else {
                continue;
            };
            let pointee = match sparagmos_driver::convert::guarded_ty_kind(&src) {
                Some(TyKind::RigidTy(RigidTy::Ref(_, inner, _))) => inner,
                Some(TyKind::RigidTy(RigidTy::RawPtr(inner, _))) => inner,
                Some(TyKind::RigidTy(RigidTy::Adt(def, ref args)))
                    if def.name() == "std::boxed::Box" =>
                {
                    match args.0.iter().find_map(|a| match a {
                        GenericArgKind::Type(t) => Some(*t),
                        _ => None,
                    }) {
                        Some(t) => t,
                        None => continue,
                    }
                }
                _ => src,
            };
            drop_candidates(&pointee, candidates, seen);
        }
    }
    // A `std::mem::drop` call runs the dropped type's glue
    // without a `Drop` terminator, and the interpreter
    // accounts for that glue when it converts the call,
    // which needs the same destructor bodies a terminator
    // would demand.
    for (def, args) in sparagmos_driver::reach::call_targets(body) {
        if def.name() != "std::mem::drop" {
            continue;
        }
        if let Some(ty) = args.0.iter().find_map(|a| match a {
            GenericArgKind::Type(t) => Some(*t),
            _ => None,
        }) {
            drop_candidates(&ty, candidates, seen);
        }
    }
    // A call to a modelled consumer of an owned iterator
    // (`collect`, `from_iter`, `fold`, ...) drops the
    // iterator inside the callee's real body, where no
    // `Drop` terminator for it exists in any collected
    // body; the interpreter accounts for that glue when
    // it converts the call, which needs the same
    // destructor bodies a terminator would demand.
    for (def, args) in sparagmos_driver::reach::call_targets(body) {
        if let Some(ty) = consumer_iterator_ty(&def, &args) {
            drop_candidates(&ty, candidates, seen);
        }
    }
    // A call to a modelled consumer of an owned callable
    // (`fold`, `try_fold`, `for_each`) drops the callable
    // inside the interpreter's modelled machine, where no
    // `Drop` terminator for it exists in any collected
    // body either; the interpreter accounts for that glue
    // when it converts the call, which needs the same
    // destructor bodies a terminator would demand.
    for (def, args) in sparagmos_driver::reach::call_targets(body) {
        if let Some(ty) = consumer_callable_ty(&def, &args) {
            drop_candidates(&ty, candidates, seen);
        }
    }
}

/// Fetch the compiler's `drop_in_place` shim body for `ty`
/// purely speculatively: the candidate expansion in
/// `demand_drop_instances` only reads the shim's terminators
/// to harvest further drop candidates; it does not demand
/// the shim body itself. The fetch must therefore be inert.
/// A type whose glue cannot be materialized without
/// diagnostics -- an instantiation whose projections do not
/// normalize in the monomorphized environment is the
/// standing shape: posing the shim's ABI query emits the
/// normalization ICE -- must leave no trace: the panic is
/// contained, any diagnostics the queries emitted are
/// discounted, and nothing is recorded in the
/// materialization registries (fetching through
/// `with_body_materialization` would record the emission
/// under the shim's key, and a later genuine demand of that
/// glue would then fail a compilation rustc accepts, even
/// though the scan itself caused the emission). A candidate
/// the fetch cannot resolve is simply not expanded; a type
/// genuinely dropped by collected code is demanded again
/// through the recording path, where its diagnostics keep
/// their usual effect.
fn speculative_drop_shim_body(ty: Ty) -> Option<rustc_public::mir::Body> {
    let dcx = sparagmos_driver::convert::compiler_tcx().map(|tcx| tcx.dcx());
    let errors_before = dcx.map(|d| d.err_count());
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let inst = Instance::resolve_drop_in_place(ty);
        if inst.is_empty_shim() || !inst.has_body() {
            return None;
        }
        inst.body()
    }));
    if let (Some(dcx), Some(before)) = (dcx, errors_before) {
        if dcx.err_count() > before {
            dcx.reset_err_count();
        }
    }
    result.ok().flatten()
}

#[allow(clippy::too_many_arguments)]
/// Demand the body of std's runtime cleanup under a MIR
/// sysroot (phase 2 of the execution-model migration):
/// `lang_start` runs `std::rt::cleanup` after the entry's
/// Termination report -- it flushes the stdout line writer
/// and disables its buffering -- and the interpreter's
/// exit sequence calls the collected body at that point
/// (see `run_mir_std_cleanup` in the interpreter). No
/// guest body calls it (only `lang_start` and
/// `process::exit` do, and the entry is the guest's
/// `main`, not `lang_start`), so without this demand the
/// body is never collected and the buffered tail of a
/// guest's output would never flush. The default
/// configuration demands nothing: its modelled stdio
/// never buffers guest output.
pub(crate) fn demand_mir_std_cleanup(
    conv: &mut Converter,
    report: &mut ConversionReport,
    bodies: &mut Vec<(String, Body)>,
    body_def_ids: &mut Vec<sparagmos_mir::DefId>,
    body_def_names: &mut Vec<String>,
    seed_bodies: &mut Vec<rustc_public::mir::Body>,
) {
    if !conv.mir_std {
        return;
    }
    let mut cleanup_def = None;
    for krate in rustc_public::external_crates() {
        if krate.is_local {
            continue;
        }
        for def in foreign_fn_defs(&krate) {
            if def.name() == "std::rt::cleanup" {
                cleanup_def = Some(def);
                break;
            }
        }
        if cleanup_def.is_some() {
            break;
        }
    }
    let Some(def) = cleanup_def else {
        return;
    };
    let resolved = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        sparagmos_driver::convert::resolve_instance_guarded(
            def,
            &rustc_public::ty::GenericArgs(vec![]),
        )
        .filter(|inst| inst.has_body())
        .and_then(|inst| {
            sparagmos_driver::convert::with_body_materialization(&inst.name(), || {
                inst.body()
            })
            .map(|body| (inst, body))
        })
    }));
    let Ok(Some((inst, sm_body))) = resolved else {
        return;
    };
    // Identity, not spelling (see `demand_drop_instances`):
    // an already-converted instance is not registered twice.
    let def_id = conv.instance_def_id(inst.def.def_id(), &inst);
    if body_def_ids.contains(&def_id) {
        return;
    }
    let name = inst.name().to_string();
    if bodies.iter().any(|(n, _)| n == &name) {
        return;
    }
    let before = bodies.len();
    convert_item(
        conv,
        report,
        bodies,
        body_def_ids,
        body_def_names,
        name,
        def_id,
        Ok(Some(sm_body.clone())),
    );
    if bodies.len() > before {
        seed_bodies.push(sm_body);
    }
}

pub(crate) fn demand_drop_instances(
    conv: &mut Converter,
    report: &mut ConversionReport,
    bodies: &mut Vec<(String, Body)>,
    body_def_ids: &mut Vec<sparagmos_mir::DefId>,
    body_def_names: &mut Vec<String>,
    seed_bodies: &mut Vec<rustc_public::mir::Body>,
) -> (
    sparagmos_mir::FastMap<rustc_public::DefId, (usize, (usize, usize, usize))>,
    sparagmos_mir::FastMap<rustc_public::DefId, BTreeMap<String, usize>>,
    sparagmos_mir::FastMap<String, String>,
) {
    let local_crate = rustc_public::local_crate();
    let local_crate_name = local_crate.name.as_str();
    let impl_methods = local_drop_impl_methods();
    // Drop impls of foreign crates, built once on first use.
    // An impl lives in its self type's defining crate (the
    // orphan rule leaves no other home for a `Drop` impl), but
    // a type's rendered name need not start with that crate:
    // facade crates re-export other crates' types under their
    // own path (`std::array::Guard`, the cleanup guard inside
    // `core`'s array clone, renders with the `std` facade), and
    // the impl method's key is rendered in the same facade path
    // space. Scanning only the named crate therefore misses
    // exactly the impls of re-exported types, so the scan
    // covers every external crate; the keys are full rendered
    // paths, unique per type, which keeps the merged map exact.
    let mut foreign_impl_methods: Option<
        sparagmos_mir::FastMap<String, rustc_public::ty::FnDef>,
    > = None;
    let mut credited: sparagmos_mir::FastMap<
        rustc_public::DefId,
        (usize, (usize, usize, usize)),
    > = sparagmos_mir::FastMap::default();
    let mut failures: sparagmos_mir::FastMap<
        rustc_public::DefId,
        BTreeMap<String, usize>,
    > = sparagmos_mir::FastMap::default();
    let mut dtor_bodies: sparagmos_mir::FastMap<String, String> =
        sparagmos_mir::FastMap::default();
    if impl_methods.is_empty() && seed_bodies.is_empty() {
        return (credited, failures, dtor_bodies);
    }
    let mut seen_candidates: sparagmos_mir::FastSet<Ty> = Default::default();
    let mut demanded = 0usize;
    let mut scan_from = 0usize;
    while scan_from < seed_bodies.len() {
        let batch: Vec<rustc_public::mir::Body> = seed_bodies[scan_from..].to_vec();
        scan_from = seed_bodies.len();
        let mut candidates = Vec::new();
        let mut seen = Default::default();
        for body in &batch {
            drop_scan_body(body, &mut candidates, &mut seen);
        }
        // Expand the candidates through their own drop glue.
        // The field walk in `drop_candidates` cannot see
        // through an associated-type projection: `Cow`'s
        // `Owned` field is declared as `<B as ToOwned>::Owned`,
        // so the type the glue actually drops (`CString` for
        // `Cow<CStr>`) never becomes a candidate and its
        // destructor body is never demanded, even though the
        // glue builder resolves the field type from body
        // evidence and asks for that body. The compiler's own
        // `drop_in_place` shim body names the types the glue
        // drops with ordinary `Drop` terminators, so for a
        // candidate whose declared field tree mentions an
        // alias, scan its shim body with the same extractors.
        // A shim resolution failure on an odd instantiation
        // must not take the whole conversion down with it:
        // the fetch is speculative (see
        // `speculative_drop_shim_body`), so its panics are
        // contained and its diagnostics discounted, leaving
        // no trace in the materialization registries.
        let mut idx = 0;
        while idx < candidates.len() {
            let (cand_ty, cand_def, cand_args) = candidates[idx].clone();
            idx += 1;
            if args_mention_params(&cand_args) {
                continue;
            }
            let fields_mention_alias =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    cand_def.variants().iter().any(|variant| {
                        variant
                            .fields()
                            .iter()
                            .any(|field| type_tree_has_alias(&field.ty(), 0))
                    })
                }));
            if !matches!(fields_mention_alias, Ok(true)) {
                continue;
            }
            if let Some(shim_body) = speculative_drop_shim_body(cand_ty) {
                drop_scan_body(&shim_body, &mut candidates, &mut seen);
            }
        }
        // Local types first: the shared cap must not let a
        // foreign destructor crowd out the entry crate's own.
        let mut candidates = candidates;
        candidates.sort_by_key(|(_, def, _)| {
            def.name().split("::").next() != Some(local_crate_name)
        });
        let mut added = false;
        for (cand_ty, def, args) in candidates {
            if demanded >= MAX_DEMANDED_DTOR_BODIES {
                break;
            }
            if !seen_candidates.insert(cand_ty) {
                continue;
            }
            if args_mention_params(&args) {
                continue;
            }
            // The destructor body to demand: the entry crate's
            // impls come from the local scan; a foreign type's
            // impl comes from its own crate's scan. Types the
            // interpreter's value model owns (the modelled std
            // containers) are matched by name in the glue builder
            // before it ever consults a collected body, so
            // collecting their destructors is inert for them; for
            // every other type the collected body is the glue the
            // builder runs.
            let def_name = def.name();
            let type_key = drop_type_key(&def_name);
            let type_crate = type_key.split("::").next().unwrap_or("");
            // The scan the name selects is consulted first, but
            // a miss falls through to the other scan: a rendered
            // name's first segment does not always name the
            // crate that defines the type. The case that forces
            // this is an auxiliary crate carrying the entry
            // crate's own name (the test harness's aux-build
            // convention names the auxiliary crate after the
            // test crate): its types render under the local
            // crate's name, so the dispatch above would look
            // for their impls among the local crate's items
            // only and never demand the destructor at all. The
            // keys are full rendered paths, unique per type, so
            // a hit in the other scan names the same impl the
            // selected scan would have named.
            let impl_fn = if type_crate == local_crate_name {
                impl_methods
                    .get(&type_key)
                    .or_else(|| {
                        foreign_drop_impl_methods(&mut foreign_impl_methods).get(&type_key)
                    })
            } else {
                foreign_drop_impl_methods(&mut foreign_impl_methods)
                    .get(&type_key)
                    .or_else(|| impl_methods.get(&type_key))
            };
            let Some(impl_fn) = impl_fn else {
                continue;
            };
            // The impl's generic arguments are recovered from
            // the self type by unification (see
            // `resolve_drop_instance`); a resolution failure
            // simply means the shape differs or this ADT has no
            // applicable impl, and a compiler panic on an odd
            // instantiation must not take the whole conversion
            // down with it.
            let impl_fn = *impl_fn;
            let resolved = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                resolve_drop_instance(&impl_fn, &cand_ty, &args)
                    .filter(|inst| inst.has_body())
                    .and_then(|inst| {
                        sparagmos_driver::convert::with_body_materialization(
                            &inst.name(),
                            || inst.body(),
                        )
                        .map(|body| (inst, body))
                    })
            }));
            let Ok(Some((inst, sm_body))) = resolved else {
                continue;
            };
            // Identity, not spelling: the item loop may already
            // have converted this very instance under a differently
            // spelled name (the item records the declared lifetime
            // parameters, e.g. `<'a>`, where the resolved instance
            // renders erased lifetimes as `'_`). Registering the
            // same destructor twice leaves the interpreter's
            // destructor lookup with two candidates, which it
            // treats as ambiguous and refuses the drop, so an
            // already-converted instance is skipped by its DefId.
            let def_id = conv.instance_def_id(inst.def.def_id(), &inst);
            if body_def_ids.contains(&def_id) {
                continue;
            }
            let name = inst.name().to_string();
            if bodies.iter().any(|(n, _)| n == &name) {
                continue;
            }
            let before = bodies.len();
            let report_before = report.functions.len();
            convert_item(
                conv,
                report,
                bodies,
                body_def_ids,
                body_def_names,
                name,
                def_id,
                Ok(Some(sm_body.clone())),
            );
            if bodies.len() > before {
                seed_bodies.push(sm_body);
                demanded += 1;
                added = true;
                // Record the demanded body under the converted
                // type's key: the interpreter's glue builder
                // cannot reconstruct the compiler's instance
                // name for every generic-argument shape (a
                // closure argument renders differently), so the
                // exact name is handed over directly.
                let key = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    format!("{:?}", conv.ty(&cand_ty))
                }));
                if let Ok(key) = key {
                    dtor_bodies.insert(key, inst.name().to_string());
                }
                if let Some(entry) = report.functions.last() {
                    let counts = (entry.blocks, entry.locals, entry.arg_count);
                    let slot = credited
                        .entry(inst.def.def_id())
                        .or_insert((0, counts));
                    slot.0 += 1;
                }
            } else if report.functions.len() > report_before {
                // The demanded instance could not be converted:
                // the failure stands against the impl definition,
                // exactly as a call-graph demand failure would.
                if let Some(FnOutcome::Skipped { reasons }) =
                    report.functions.last().map(|e| &e.outcome)
                {
                    let slot = failures.entry(inst.def.def_id()).or_default();
                    for (k, v) in reasons {
                        *slot.entry(k.clone()).or_default() += v;
                    }
                }
            }
        }
        if !added {
            break;
        }
    }
    (credited, failures, dtor_bodies)
}

/// Cap on `Iterator::next` bodies demanded per program,
/// mirroring the drop demand's cap.
const MAX_DEMANDED_NEXT_BODIES: usize = 256;

/// The local crate's `Iterator::next` impl methods, keyed by
/// the self type's path without its parameter list (see
/// `next_impl_methods`).
fn local_next_impl_methods() -> sparagmos_mir::FastMap<String, rustc_public::ty::FnDef> {
    next_impl_methods(rustc_public::local_crate().fn_defs())
}

/// The `Iterator::next` methods of one crate's function
/// definitions, keyed by the self type's path without its
/// parameter list (see `drop_type_key`), under either the
/// `std::` or the `core::` spelling of the trait path.
fn next_impl_methods(
    fn_defs: Vec<rustc_public::ty::FnDef>,
) -> sparagmos_mir::FastMap<String, rustc_public::ty::FnDef> {
    let mut out = sparagmos_mir::FastMap::default();
    for f in fn_defs {
        let name = f.name();
        if !(name.ends_with(" as std::iter::Iterator>::next")
            || name.ends_with(" as core::iter::Iterator>::next"))
        {
            continue;
        }
        // `<SELF as ...::Iterator>::next`: the key is the self
        // type's canonical path -- the part of the leading
        // balanced group before its top-level ` as ` separator
        // (see `drop_impl_methods` for why the split is not at
        // the first ` as ` in the raw name).
        let Some(inner_end) = balanced_group_end(&name, 0) else {
            continue;
        };
        let inner = &name[1..inner_end];
        let Some(as_pos) = top_level_as_pos(inner) else {
            continue;
        };
        let base = drop_type_key(&inner[..as_pos]);
        out.entry(base).or_insert(f);
    }
    out
}

/// The `Self` type a call to the `Iterator::next` trait
/// method steps, or `None` when the callee is not that
/// method. A direct `next` call is served by the
/// interpreter's modelled machine, as the consumers in
/// `consumer_iterator_ty` are, so the type it names is a
/// demand root for the same reason: the machine's
/// unclaimed-tag fallback runs the type's own collected
/// `next` body, and a composition's step reaches the guest
/// leaves inside it without any call edge naming them.
fn next_call_self_ty(
    def: &rustc_public::ty::FnDef,
    args: &rustc_public::ty::GenericArgs,
) -> Option<Ty> {
    match def.name().as_str() {
        "std::iter::Iterator::next" | "core::iter::Iterator::next" => args
            .0
            .iter()
            .filter_map(|a| match a {
                GenericArgKind::Type(t) => Some(*t),
                _ => None,
            })
            .next(),
        _ => None,
    }
}

/// Collect the guest iterator types inside a stepped
/// iterator type: the ADT instantiations whose `next` step
/// the modelled machine cannot serve itself. A foreign ADT
/// (its definition is in neither `std` nor `core` nor
/// `alloc`) is such a type; a core adapter is stepped by
/// the machine through its source, so the walk descends
/// into the adapter's arguments instead. References name
/// the blanket impl, whose step is the pointee's, and are
/// peeled first. This mirrors the judgement of
/// `guest_stepped_iterator_ty`: it yields exactly the
/// types that predicate's guest head can hide inside a
/// composition.
fn guest_leaf_candidates(
    ty: &Ty,
    seen: &mut sparagmos_mir::FastSet<Ty>,
    out: &mut Vec<(
        Ty,
        rustc_public::ty::AdtDef,
        rustc_public::ty::GenericArgs,
    )>,
) {
    let mut peeled = *ty;
    while let Some(TyKind::RigidTy(RigidTy::Ref(_, inner, _))) =
        sparagmos_driver::convert::guarded_ty_kind(&peeled)
    {
        peeled = inner;
    }
    let Some(TyKind::RigidTy(RigidTy::Adt(adt_def, adt_args))) =
        sparagmos_driver::convert::guarded_ty_kind(&peeled)
    else {
        return;
    };
    let name = adt_def.name();
    if !name.starts_with("std::") && !name.starts_with("core::") && !name.starts_with("alloc::")
    {
        if seen.insert(peeled) {
            out.push((peeled, adt_def, adt_args));
        }
        return;
    }
    if name.starts_with("std::iter::") || name.starts_with("core::iter::") {
        for arg in &adt_args.0 {
            if let GenericArgKind::Type(inner) = arg {
                guest_leaf_candidates(inner, seen, out);
            }
        }
    }
}

/// Resolve the `Iterator::next` instance of a self type
/// through trait selection on the trait method itself, for
/// the impls whose generic parameters the self type does
/// not determine: an impl can carry a parameter that only
/// a bound pins down (the grouping key of a `group_by`
/// adapter is the output of the closure's `FnMut` bound,
/// say), and unification over the self type has no binding
/// for it, while a call site's resolution -- which is what
/// this repeats -- lets the trait solver recover it from
/// the bound. The instance is kept only when it lands on
/// the very impl method the caller selected, so a solver
/// answer for a different impl is never converted in its
/// place. The trait method definition is looked up once,
/// over every crate as in the foreign impl scans, and
/// cached in `trait_fn`.
fn resolve_next_instance_via_trait(
    impl_fn: &rustc_public::ty::FnDef,
    self_ty: &Ty,
    trait_fn: &mut Option<Option<rustc_public::ty::FnDef>>,
) -> Option<rustc_public::mir::mono::Instance> {
    let trait_fn = trait_fn.get_or_insert_with(|| {
        let mut found = None;
        for krate in rustc_public::external_crates()
            .into_iter()
            .chain([rustc_public::local_crate()])
        {
            for f in foreign_fn_defs(&krate) {
                if f.name() == "std::iter::Iterator::next"
                    || f.name() == "core::iter::Iterator::next"
                {
                    found = Some(f);
                }
            }
        }
        found
    });
    let trait_fn = (*trait_fn)?;
    let args = rustc_public::ty::GenericArgs(vec![GenericArgKind::Type(*self_ty)]);
    sparagmos_driver::convert::resolve_instance_guarded(trait_fn, &args)
        .filter(|inst| inst.has_body() && inst.def.def_id() == impl_fn.def_id())
}

/// Demand a converted body for the `Iterator::next` instance
/// of every guest-stepped iterator type the converted bodies
/// hand to a modelled consumer (see `consumer_iterator_ty`),
/// hand to a modelled adapter constructor (see
/// `adapter_source_ty`), or step through a direct `next` call
/// (see `next_call_self_ty`), and of every body-stepped adapter
/// type handed the same way (see `body_stepped_iterator_ty`
/// in reach): a core adapter the modelled machine cannot
/// step, whose own `next` body is a plain collected body the
/// machine's fallback runs. The consumer entries are
/// interpreter builtins, so the call-graph collection stops
/// at them, and a generic guest impl has no monomorphic
/// instance as an item either: the instance exists nowhere
/// until something demands it, while the builtin's drain
/// steps the source through the modelled `next` machine,
/// whose unclaimed-tag fallback runs exactly this body. A
/// composition's guest leaves are demanded as well as the
/// handed type itself (see `guest_leaf_candidates`): the
/// machine steps an adapter through its source, so the
/// leaf a `zip` or `collect` names only inside its own
/// type is reached the same way. Each demanded body is
/// converted like a local item and added to the seed
/// bodies, so the reachability collection walks its
/// callees too; demanded bodies are scanned for further
/// consumer calls in turn.
///
/// The returned accounting credits each converted instance
/// to its impl method's definition (instance count and the
/// first instance's shape) and records each failed conversion
/// under the same definition, exactly as the drop demand's
/// accounting does, so the caller can fold both into the
/// demand accounting: a generic impl is itself a deferred
/// definition, and without the credit its placeholder entry
/// would stand against the conversion even though the
/// demanded instance was converted here.
#[allow(clippy::too_many_arguments)]
pub(crate) fn demand_iterator_next_instances(
    conv: &mut Converter,
    report: &mut ConversionReport,
    bodies: &mut Vec<(String, Body)>,
    body_def_ids: &mut Vec<sparagmos_mir::DefId>,
    body_def_names: &mut Vec<String>,
    seed_bodies: &mut Vec<rustc_public::mir::Body>,
) -> (
    sparagmos_mir::FastMap<rustc_public::DefId, (usize, (usize, usize, usize))>,
    sparagmos_mir::FastMap<rustc_public::DefId, BTreeMap<String, usize>>,
) {
    let local_crate = rustc_public::local_crate();
    let local_crate_name = local_crate.name.as_str();
    let impl_methods = local_next_impl_methods();
    // `Iterator` impls of foreign crates, built once on first
    // use, over every external crate for the same reason as
    // the drop demand's foreign scan: an impl lives in its
    // self type's defining crate, but facade crates re-export
    // types under their own paths, and the keys are full
    // rendered paths, unique per type.
    let mut foreign_impl_methods: Option<
        sparagmos_mir::FastMap<String, rustc_public::ty::FnDef>,
    > = None;
    // The `Iterator::next` trait method definition, looked
    // up once on first use by the trait-resolution fallback
    // (see `resolve_next_instance_via_trait`).
    let mut trait_next_fn: Option<Option<rustc_public::ty::FnDef>> = None;
    let mut credited: sparagmos_mir::FastMap<
        rustc_public::DefId,
        (usize, (usize, usize, usize)),
    > = sparagmos_mir::FastMap::default();
    let mut failures: sparagmos_mir::FastMap<
        rustc_public::DefId,
        BTreeMap<String, usize>,
    > = sparagmos_mir::FastMap::default();
    if impl_methods.is_empty() && seed_bodies.is_empty() {
        return (credited, failures);
    }
    let mut seen_candidates: sparagmos_mir::FastSet<Ty> = Default::default();
    let mut demanded = 0usize;
    let mut scan_from = 0usize;
    while scan_from < seed_bodies.len() {
        let batch: Vec<rustc_public::mir::Body> = seed_bodies[scan_from..].to_vec();
        scan_from = seed_bodies.len();
        let mut candidates: Vec<(
            Ty,
            rustc_public::ty::AdtDef,
            rustc_public::ty::GenericArgs,
        )> = Vec::new();
        let mut seen: sparagmos_mir::FastSet<Ty> = Default::default();
        for body in &batch {
            for (def, args) in sparagmos_driver::reach::call_targets(body) {
                // A modelled consumer call names the iterator
                // it drains; a direct `Iterator::next` call
                // names the iterator it steps; an adapter
                // constructor names the source (or, for the
                // two-source constructors, both sources) it
                // hands to the adapter. All hand the type to
                // the modelled machine, whose unclaimed-tag
                // fallback runs the guest impl body, so all
                // are demand roots.
                let mut roots: Vec<(Ty, bool, bool)> = Vec::new();
                if let Some(ty) = consumer_iterator_ty(&def, &args) {
                    roots.push((ty, true, false));
                }
                if let Some(ty) = adapter_source_ty(&def, &args) {
                    roots.push((ty, true, true));
                }
                if let Some(ty) = adapter_second_source_ty(&def, &args) {
                    roots.push((ty, true, true));
                }
                if roots.is_empty() {
                    if let Some(ty) = next_call_self_ty(&def, &args) {
                        roots.push((ty, false, false));
                    }
                }
                for (ty, handed, adapter_root) in roots {
                    if !sparagmos_driver::reach::guest_stepped_iterator_ty(&ty)
                        && !sparagmos_driver::reach::body_stepped_iterator_ty(&ty)
                    {
                        continue;
                    }
                    if handed {
                        // A reference names the blanket impl,
                        // whose step is the pointee's: the
                        // candidate is the ADT instantiation
                        // behind the references.
                        let mut peeled = ty;
                        while let Some(TyKind::RigidTy(RigidTy::Ref(_, inner, _))) =
                            sparagmos_driver::convert::guarded_ty_kind(&peeled)
                        {
                            peeled = inner;
                        }
                        if let Some(TyKind::RigidTy(RigidTy::Adt(adt_def, adt_args))) =
                            sparagmos_driver::convert::guarded_ty_kind(&peeled)
                        {
                            // An adapter root makes its source a
                            // candidate only in the cases the
                            // compositions need a converted body
                            // for: a `Map` whose stepped chain
                            // does not bottom out in a
                            // `RangeFrom` over a primitive, and a
                            // body-stepped source (see
                            // `body_stepped_iterator_ty`), whose
                            // step the modelled machine does not
                            // serve at all -- the machine's
                            // unclaimed-tag fallback is the only
                            // execution of its step, through
                            // exactly this body. Any other
                            // adapter source is stepped by the
                            // modelled machine, and a demanded
                            // adapter body would be bound in
                            // place of the machine for the
                            // compositions the machine serves; a
                            // `Map` over a chain that reaches a
                            // primitive `RangeFrom` breaks the
                            // same way, because the body's nested
                            // place steps meet the machine's
                            // bare state form for the range. The
                            // source's guest leaves are
                            // candidates through the walk below,
                            // as for any root.
                            let adapter_push = !adapter_root
                                || (adt_def.name().ends_with("::Map")
                                    && !ty_contains_primitive_range_from(&peeled, 0))
                                || sparagmos_driver::reach::body_stepped_iterator_ty(
                                    &peeled,
                                );
                            if adapter_push && seen.insert(peeled) {
                                candidates.push((peeled, adt_def, adt_args));
                            }
                        }
                    }
                    // The composition's guest leaves, for
                    // any root: an adapter over a guest
                    // iterator is stepped by the modelled
                    // machine through the guest's own body,
                    // which no call edge names -- a `zip`ped
                    // source, say, is stepped by the `Zip`
                    // arm, never called.
                    guest_leaf_candidates(&ty, &mut seen, &mut candidates);
                }
            }
        }
        // Local types first, as in the drop demand: the shared
        // cap must not let a foreign impl crowd out the entry
        // crate's own.
        candidates.sort_by_key(|(_, def, _)| {
            def.name().split("::").next() != Some(local_crate_name)
        });
        let mut added = false;
        for (cand_ty, def, args) in candidates {
            if demanded >= MAX_DEMANDED_NEXT_BODIES {
                break;
            }
            if !seen_candidates.insert(cand_ty) {
                continue;
            }
            if args_mention_params(&args) {
                continue;
            }
            let def_name = def.name();
            let type_key = drop_type_key(&def_name);
            let type_crate = type_key.split("::").next().unwrap_or("");
            let impl_fn = if type_crate == local_crate_name {
                impl_methods.get(&type_key)
            } else {
                let methods = foreign_impl_methods.get_or_insert_with(|| {
                    let mut defs = Vec::new();
                    for krate in rustc_public::external_crates() {
                        if !krate.is_local {
                            defs.extend(foreign_fn_defs(&krate));
                        }
                    }
                    next_impl_methods(defs)
                });
                methods.get(&type_key)
            };
            let Some(impl_fn) = impl_fn else {
                continue;
            };
            // The impl's generic arguments are recovered from
            // the self type by unification (see
            // `resolve_drop_instance`, whose question is the
            // same for any trait method); a resolution failure
            // simply means the shape differs or this ADT has no
            // applicable impl, and a compiler panic on an odd
            // instantiation must not take the whole conversion
            // down with it. When the impl carries a parameter
            // the self type does not determine, unification has
            // no binding for it and the instance is instead
            // resolved through trait selection (see
            // `resolve_next_instance_via_trait`).
            let impl_fn = *impl_fn;
            let materialize = |inst: rustc_public::mir::mono::Instance| {
                sparagmos_driver::convert::with_body_materialization(
                    &inst.name(),
                    || inst.body(),
                )
                .map(|body| (inst, body))
            };
            // Each route runs under its own containment: an
            // impl whose parameters the self type does not
            // determine can panic the unification route's
            // positional fallback, and that panic must not
            // take the trait-selection route down with it.
            let resolved = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                resolve_drop_instance(&impl_fn, &cand_ty, &args)
                    .filter(|inst| inst.has_body())
                    .and_then(materialize)
            }))
            .unwrap_or_default()
            .or_else(|| {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    resolve_next_instance_via_trait(
                        &impl_fn,
                        &cand_ty,
                        &mut trait_next_fn,
                    )
                    .and_then(materialize)
                }))
                .unwrap_or_default()
            });
            let Some((inst, sm_body)) = resolved else {
                continue;
            };
            // Identity, not spelling, as in the drop demand:
            // an already-converted instance is skipped by its
            // DefId, so the interpreter's impl scan never sees
            // two candidates for one instance.
            let def_id = conv.instance_def_id(inst.def.def_id(), &inst);
            if body_def_ids.contains(&def_id) {
                continue;
            }
            let name = inst.name().to_string();
            if bodies.iter().any(|(n, _)| n == &name) {
                continue;
            }
            let before = bodies.len();
            let report_before = report.functions.len();
            convert_item(
                conv,
                report,
                bodies,
                body_def_ids,
                body_def_names,
                name,
                def_id,
                Ok(Some(sm_body.clone())),
            );
            if bodies.len() > before {
                seed_bodies.push(sm_body);
                demanded += 1;
                added = true;
                if let Some(entry) = report.functions.last() {
                    let counts = (entry.blocks, entry.locals, entry.arg_count);
                    let slot = credited
                        .entry(inst.def.def_id())
                        .or_insert((0, counts));
                    slot.0 += 1;
                }
            } else if report.functions.len() > report_before {
                // The demanded instance could not be converted:
                // the failure stands against the impl
                // definition, exactly as a call-graph demand
                // failure would.
                if let Some(FnOutcome::Skipped { reasons }) =
                    report.functions.last().map(|e| &e.outcome)
                {
                    let slot = failures.entry(inst.def.def_id()).or_default();
                    for (k, v) in reasons {
                        *slot.entry(k.clone()).or_default() += v;
                    }
                }
            }
        }
        if !added {
            break;
        }
    }
    (credited, failures)
}

/// Cap on tuple/array `Clone` bodies demanded per program,
/// mirroring the drop demand's cap.
const MAX_DEMANDED_CLONE_BODIES: usize = 256;

/// Demand a converted body for the `Clone` impl of every tuple
/// and array type the converted bodies clone. Those impls are
/// macro-generated inside `core`, so the call-graph collection
/// never reaches them (the trait method's name is served by an
/// interpreter builtin, which ends the demand there), and the
/// builtin's structural clone bypasses the elements' own
/// `Clone` impls — wrong for any element whose impl is manual,
/// and unable to reproduce the cleanup a panicking element
/// clone triggers. With the body collected, the call dispatches
/// to it like any other trait call, element impls and unwind
/// cleanup included. Other `Self` shapes keep the builtin:
/// their impls are local items or modelled types.
pub(crate) fn demand_clone_instances(
    conv: &mut Converter,
    report: &mut ConversionReport,
    bodies: &mut Vec<(String, Body)>,
    body_def_ids: &mut Vec<sparagmos_mir::DefId>,
    body_def_names: &mut Vec<String>,
    seed_bodies: &mut Vec<rustc_public::mir::Body>,
) {
    let mut seen: sparagmos_mir::FastSet<(rustc_public::DefId, GenericArgs)> =
        Default::default();
    let mut demanded = 0usize;
    let mut scan_from = 0usize;
    while scan_from < seed_bodies.len() {
        let batch: Vec<rustc_public::mir::Body> = seed_bodies[scan_from..].to_vec();
        scan_from = seed_bodies.len();
        let mut targets: Vec<(rustc_public::ty::FnDef, GenericArgs)> = Vec::new();
        for body in &batch {
            for (def, args) in sparagmos_driver::reach::call_targets(body) {
                let name = def.name();
                if name != "std::clone::Clone::clone"
                    && name != "core::clone::Clone::clone"
                {
                    continue;
                }
                let Some(self_ty) = args.0.iter().find_map(|a| match a {
                    GenericArgKind::Type(t) => Some(*t),
                    _ => None,
                }) else {
                    continue;
                };
                if !matches!(
                    sparagmos_driver::convert::guarded_ty_kind(&self_ty),
                    Some(
                        TyKind::RigidTy(RigidTy::Tuple(_))
                            | TyKind::RigidTy(RigidTy::Array(..))
                    )
                ) {
                    continue;
                }
                if args_mention_params(&args) {
                    continue;
                }
                // The dedup key is the identity pair itself,
                // never a debug rendering (rendering an argument
                // type asks its kind, which panics for types the
                // demand walks must tolerate).
                if seen.insert((def.def_id(), args.clone())) {
                    targets.push((def, args));
                }
            }
        }
        let mut added = false;
        for (def, args) in targets {
            if demanded >= MAX_DEMANDED_CLONE_BODIES {
                break;
            }
            // A tuple/array `Clone` resolves to a compiler
            // shim instance: `has_body` reports false for
            // shims, but `body()` still hands over the
            // synthesized body, which is all conversion needs.
            let resolved = sparagmos_driver::convert::resolve_instance_guarded(def, &args).and_then(|inst| {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    sparagmos_driver::convert::with_body_materialization(
                        &inst.name(),
                        || inst.body(),
                    )
                    .map(|body| (inst, body))
                }))
                .ok()
                .flatten()
            });
            let Some((inst, sm_body)) = resolved else {
                continue;
            };
            let def_id = conv.instance_def_id(inst.def.def_id(), &inst);
            if body_def_ids.contains(&def_id) {
                continue;
            }
            let name = inst.name().to_string();
            if bodies.iter().any(|(n, _)| n == &name) {
                continue;
            }
            let before = bodies.len();
            convert_item(
                conv,
                report,
                bodies,
                body_def_ids,
                body_def_names,
                name,
                def_id,
                Ok(Some(sm_body.clone())),
            );
            if bodies.len() > before {
                seed_bodies.push(sm_body);
                demanded += 1;
                added = true;
            }
        }
        if !added {
            break;
        }
    }
}

/// Cap on `Wake` / `LocalWake` bodies demanded per program,
/// mirroring the clone demand's cap.
const MAX_DEMANDED_WAKE_BODIES: usize = 256;

/// Demand the `Wake` / `LocalWake` impl method bodies
/// (`wake` and `wake_by_ref`) of every type a converted body
/// builds a `std::task::Waker` / `LocalWaker` from.
///
/// The interpreter models a waker's wake dispatch on the waker
/// value's shape (see `Builtin::WakerWake` in
/// `sparagmos-interp`): for a waker built by the modelled
/// `From<Arc<T: Wake>>` / `From<Rc<T: LocalWake>>` conversion it
/// calls the pointee's impl methods by name. `wake` is usually
/// collected anyway (it is an impl item of the entry crate, or
/// demanded through the vtable of a `dyn Wake`), but
/// `wake_by_ref`'s *default* body - the common case, an impl
/// that defines only `wake` - is an instance of the trait item
/// that no call target names and no collected constant
/// mentions: the only mention would be the `RawWakerVTable`
/// constant the real `From` body builds, and that body is
/// builtin-owned, so it is never collected. This pass is the
/// demand the modelled conversion stands in for: it scans the
/// seed bodies' call targets for the `From` / `Into`
/// conversions whose target is a waker type, takes the
/// pointee type out of the smart-pointer source, and converts
/// the two impl method instances of that type, resolving the
/// trait items directly (which yields the override where one
/// exists and the trait's default body where none does).
pub(crate) fn demand_wake_instances(
    conv: &mut Converter,
    report: &mut ConversionReport,
    bodies: &mut Vec<(String, Body)>,
    body_def_ids: &mut Vec<sparagmos_mir::DefId>,
    body_def_names: &mut Vec<String>,
    seed_bodies: &mut Vec<rustc_public::mir::Body>,
) {
    // The (pointee type, is-local-waker) pairs the seed bodies
    // build wakers from, in first-mention order.
    let mut pointees: Vec<(Ty, bool)> = Vec::new();
    for body in seed_bodies.iter() {
        for (def, args) in sparagmos_driver::reach::call_targets(body) {
            let name = def.name();
            let from = name == "std::convert::From::from"
                || name == "core::convert::From::from";
            let into = name == "std::convert::Into::into"
                || name == "core::convert::Into::into";
            if !from && !into {
                continue;
            }
            if args_mention_params(&args) {
                continue;
            }
            let tys: Vec<Ty> = args
                .0
                .iter()
                .filter_map(|a| match a {
                    GenericArgKind::Type(t) => Some(*t),
                    _ => None,
                })
                .collect();
            if tys.len() < 2 {
                continue;
            }
            // `From::from` renders [target, source]; `Into::into`
            // renders [source, target] (its `Self` is the source).
            let (target, source) = if from {
                (tys[0], tys[1])
            } else {
                (tys[1], tys[0])
            };
            let Some(TyKind::RigidTy(RigidTy::Adt(tdef, _))) =
                sparagmos_driver::convert::guarded_ty_kind(&target)
            else {
                continue;
            };
            let (local, ptr_names): (bool, [&str; 2]) = match tdef.name().as_str() {
                "std::task::Waker" | "core::task::Waker" => {
                    (false, ["std::sync::Arc", "alloc::sync::Arc"])
                }
                "std::task::LocalWaker" | "core::task::LocalWaker" => {
                    (true, ["std::rc::Rc", "alloc::rc::Rc"])
                }
                _ => continue,
            };
            let Some(TyKind::RigidTy(RigidTy::Adt(sdef, sargs))) =
                sparagmos_driver::convert::guarded_ty_kind(&source)
            else {
                continue;
            };
            if !ptr_names.contains(&sdef.name().as_str()) {
                continue;
            }
            let Some(pointee) = sargs.0.iter().find_map(|a| match a {
                GenericArgKind::Type(t) => Some(*t),
                _ => None,
            }) else {
                continue;
            };
            if !pointees.contains(&(pointee, local)) {
                pointees.push((pointee, local));
            }
        }
    }
    if pointees.is_empty() {
        return;
    }
    // The trait items themselves: method declarations are
    // `AssocFn` definitions of the trait's crate, so they are
    // among its `fn_defs` (unlike an impl method, the item is
    // what resolving a default body starts from).
    let mut wake_item: Option<rustc_public::ty::FnDef> = None;
    let mut wake_by_ref_item: Option<rustc_public::ty::FnDef> = None;
    let mut local_wake_item: Option<rustc_public::ty::FnDef> = None;
    let mut local_wake_by_ref_item: Option<rustc_public::ty::FnDef> = None;
    let mut crates = vec![rustc_public::local_crate()];
    crates.extend(rustc_public::external_crates());
    for krate in &crates {
        for f in krate.fn_defs() {
            match f.name().as_str() {
                "std::task::Wake::wake" | "core::task::Wake::wake" => {
                    wake_item.get_or_insert(f);
                }
                "std::task::Wake::wake_by_ref" | "core::task::Wake::wake_by_ref" => {
                    wake_by_ref_item.get_or_insert(f);
                }
                "std::task::LocalWake::wake" | "core::task::LocalWake::wake" => {
                    local_wake_item.get_or_insert(f);
                }
                "std::task::LocalWake::wake_by_ref"
                | "core::task::LocalWake::wake_by_ref" => {
                    local_wake_by_ref_item.get_or_insert(f);
                }
                _ => {}
            }
        }
    }
    let mut seen: sparagmos_mir::FastSet<(rustc_public::DefId, GenericArgs)> =
        Default::default();
    let mut demanded = 0usize;
    for (pointee, local) in &pointees {
        let items = if *local {
            [local_wake_item, local_wake_by_ref_item]
        } else {
            [wake_item, wake_by_ref_item]
        };
        for item in items.into_iter().flatten() {
            if demanded >= MAX_DEMANDED_WAKE_BODIES {
                return;
            }
            let args = GenericArgs(vec![GenericArgKind::Type(*pointee)]);
            if !seen.insert((item.def_id(), args.clone())) {
                continue;
            }
            // Instance resolution goes through the compiler's
            // internals and can panic on exotic targets; isolate
            // it exactly as the clone demand does.
            let resolved = sparagmos_driver::convert::resolve_instance_guarded(item, &args).and_then(|inst| {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    sparagmos_driver::convert::with_body_materialization(
                        &inst.name(),
                        || inst.body(),
                    )
                    .map(|body| (inst, body))
                }))
                .ok()
                .flatten()
            });
            let Some((inst, sm_body)) = resolved else {
                continue;
            };
            let def_id = conv.instance_def_id(inst.def.def_id(), &inst);
            if body_def_ids.contains(&def_id) {
                continue;
            }
            let name = inst.name().to_string();
            if bodies.iter().any(|(n, _)| n == &name) {
                continue;
            }
            let before = bodies.len();
            convert_item(
                conv,
                report,
                bodies,
                body_def_ids,
                body_def_names,
                name,
                def_id,
                Ok(Some(sm_body.clone())),
            );
            if bodies.len() > before {
                seed_bodies.push(sm_body);
                demanded += 1;
            }
        }
    }
}

/// The ADT instantiations among the types the collected bodies
/// drop that have no `Drop` impl at all, keyed like
/// `certify_drop_trivial`'s result. A `Drop` impl for a type can
/// only live in the type's defining crate (the orphan rule: the
/// trait is `core`'s, so no other crate may implement it for the
/// type), so the scan must cover that crate — but a type's
/// rendered name need not start with it: facade crates
/// re-export other crates' types under their own path
/// (`std::array::Guard`, the cleanup guard inside `core`'s
/// array clone, is defined in `core`), and the impl keys are
/// rendered in the same facade path space. The foreign scan
/// therefore covers every external crate, and absence from
/// that merged key set — full rendered paths, unique per
/// type — is absence everywhere. An impl under any generic
/// spelling blocks certification: it keeps the interpreter's
/// refusal for the type.
/// Cap on ZST `Fn`-family bodies demanded per program across
/// all [`demand_zst_fn_instances`] calls, mirroring the dyn
/// demand's cap.
const MAX_DEMANDED_ZST_FN_BODIES: usize = 256;

/// The `Fn` / `FnMut` / `FnOnce` impl methods among `fn_defs`,
/// keyed by the self type's path without its parameter list
/// (see `drop_type_key`), one entry per (trait, method) impl.
/// An impl method's name is
/// `<SELF as std::ops::Fn<Args>>::call` (and its `FnMut` /
/// `FnOnce` counterparts, under either the `std::` or the
/// `core::` spelling of the trait path).
fn fn_impl_methods(
    fn_defs: Vec<rustc_public::ty::FnDef>,
) -> sparagmos_mir::FastMap<String, Vec<rustc_public::ty::FnDef>> {
    let mut out: sparagmos_mir::FastMap<
        String,
        Vec<rustc_public::ty::FnDef>,
    > = sparagmos_mir::FastMap::default();
    for f in fn_defs {
        let name = f.name();
        let Some(inner_end) = balanced_group_end(&name, 0) else {
            continue;
        };
        let method = &name[inner_end + 1..];
        if !matches!(method, "::call" | "::call_mut" | "::call_once") {
            continue;
        }
        let inner = &name[1..inner_end];
        let Some(as_pos) = top_level_as_pos(inner) else {
            continue;
        };
        let trait_part = inner[as_pos + 4..].trim();
        let trait_base = trait_part
            .split('<')
            .next()
            .unwrap_or(trait_part)
            .trim();
        let expected = match method {
            "::call" => ["std::ops::Fn", "core::ops::Fn"],
            "::call_mut" => ["std::ops::FnMut", "core::ops::FnMut"],
            _ => ["std::ops::FnOnce", "core::ops::FnOnce"],
        };
        if !expected.contains(&trait_base) {
            continue;
        }
        let base = drop_type_key(&inner[..as_pos]);
        out.entry(base).or_default().push(f);
    }
    out
}

/// Whether the ADT instantiation `(def, args)` is provably
/// zero-sized from its structure alone: every variant's every
/// field is itself provably zero-sized (an empty ADT, a tuple
/// of such, a unit). The question is deliberately *not* asked
/// through the compiler's layout machinery: a layout query on
/// a type with an unsized field records a delayed compiler
/// bug that fails the whole compilation at the end, even when
/// the query itself is caught - and the types this demand
/// serves (core's `impl_fn_for_zst!` family and its kin) are
/// all fieldless or phantom-only, which the structural
/// question decides exactly.
fn adt_provable_zst(
    def: &rustc_public::ty::AdtDef,
    args: &GenericArgs,
    depth: usize,
) -> bool {
    if depth > 8 {
        return false;
    }
    let variants = def.variants();
    if variants.is_empty() {
        return false;
    }
    variants.iter().all(|variant| {
        variant.fields().iter().all(|field| {
            let declared = field.ty();
            // Substituting the instance's arguments can hit the
            // same normalization failures the drop walk screens
            // for; with an alias anywhere, the declared type is
            // judged instead (its parameters then simply fail
            // the question unless the field is a fieldless ADT).
            let judged = if type_tree_has_alias(&declared, 0)
                || args.0.iter().any(|a| match a {
                    GenericArgKind::Type(t) => type_tree_has_alias(t, 0),
                    _ => false,
                }) {
                declared
            } else {
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    field.ty_with_args(args)
                })) {
                    Ok(t) => t,
                    Err(_) => declared,
                }
            };
            ty_provable_zst(&judged, args, depth + 1)
        })
    })
}

/// The field-type half of [`adt_provable_zst`]: a type is
/// provably zero-sized when it is an ADT instantiation that
/// is, a tuple of such types, or a generic parameter whose
/// argument (in the enclosing ADT's argument list, by
/// parameter index) is. Anything else - a scalar, a reference,
/// an array, a string or slice shape - is not, conservatively:
/// a callable the question misses keeps the interpreter's
/// existing outcome, never a wrong body.
fn ty_provable_zst(ty: &Ty, args: &GenericArgs, depth: usize) -> bool {
    if depth > 8 {
        return false;
    }
    let Some(kind) = sparagmos_driver::convert::guarded_ty_kind(ty) else {
        return false;
    };
    match kind {
        TyKind::RigidTy(RigidTy::Adt(def, inner_args)) => {
            adt_provable_zst(&def, &inner_args, depth)
        }
        TyKind::RigidTy(RigidTy::Tuple(ts)) => {
            ts.iter().all(|t| ty_provable_zst(t, args, depth + 1))
        }
        TyKind::Param(param) => match args.0.get(param.index as usize) {
            Some(GenericArgKind::Type(t)) => {
                ty_provable_zst(t, &GenericArgs(Vec::new()), depth + 1)
            }
            _ => false,
        },
        _ => false,
    }
}

/// Demand a converted body for the `Fn` / `FnMut` / `FnOnce`
/// impl methods of every zero-sized ADT type the scanned bodies
/// mention.
///
/// A zero-sized callable (core's `impl_fn_for_zst!` family -
/// `str::LinesMap` behind `str::lines`, `char::CharEscapeDebug`,
/// `char::IsWhitespace`, and their siblings) is consumed by the
/// interpreter's iterator adapter steppers, which are builtins:
/// no collected body ever calls the callable's `Fn::call` body,
/// so the call-graph collection has no edge to demand it by, and
/// the value itself is an untyped empty ADT the interpreter
/// cannot dispatch from alone. Demanding the impl bodies here -
/// for every zero-sized ADT with an `Fn`-family impl, whatever
/// its name - puts them in the program under their instance
/// names, where the interpreter's type-directed dispatch for
/// empty-ADT callables finds them (see
/// `Interpreter::call_callable_sync_typed`). Converted bodies
/// join `seed_bodies`, so the reachability collection walks
/// their callees too; the caller reruns this pass over the
/// collected foreign bodies, whose own type mentions (a library
/// adapter's state type, above all) are where these callables
/// are usually named.
#[allow(clippy::too_many_arguments)]
pub(crate) fn demand_zst_fn_instances(
    conv: &mut Converter,
    report: &mut ConversionReport,
    bodies: &mut Vec<(String, Body)>,
    body_def_ids: &mut Vec<sparagmos_mir::DefId>,
    body_def_names: &mut Vec<String>,
    seed_bodies: &mut Vec<rustc_public::mir::Body>,
    demanded: &mut usize,
) {
    // Every ADT instantiation the scanned bodies mention, in
    // first-mention order (the same walk the drop demand uses).
    let mut candidates: Vec<(Ty, rustc_public::ty::AdtDef, GenericArgs)> =
        Vec::new();
    let mut seen: sparagmos_mir::FastSet<Ty> = Default::default();
    for body in seed_bodies.iter() {
        for decl in body.locals() {
            drop_candidates(&decl.ty, &mut candidates, &mut seen);
        }
    }
    let zst_candidates: Vec<_> = candidates
        .into_iter()
        .filter(|(_, def, args)| {
            !args_mention_params(args) && adt_provable_zst(def, args, 0)
        })
        .collect();
    if zst_candidates.is_empty() {
        return;
    }
    // The impl scan covers the local crate and every external
    // crate, built once here: an `Fn` impl lives in its self
    // type's defining crate (the orphan rule), but a type's
    // rendered name need not start with that crate (facade
    // re-exports), and the impl keys are rendered in the same
    // facade path space - the same reasoning as the drop
    // demand's foreign scan.
    let mut all_defs: Vec<rustc_public::ty::FnDef> =
        rustc_public::local_crate().fn_defs();
    for krate in rustc_public::external_crates() {
        if !krate.is_local {
            all_defs.extend(foreign_fn_defs(&krate));
        }
    }
    let impl_methods = fn_impl_methods(all_defs);
    if impl_methods.is_empty() {
        return;
    }
    let mut seen_instances: sparagmos_mir::FastSet<String> =
        Default::default();
    for (cand_ty, def, args) in &zst_candidates {
        if *demanded >= MAX_DEMANDED_ZST_FN_BODIES {
            return;
        }
        let type_key = drop_type_key(&def.name());
        let Some(impl_fns) = impl_methods.get(&type_key) else {
            continue;
        };
        for impl_fn in impl_fns {
            if *demanded >= MAX_DEMANDED_ZST_FN_BODIES {
                return;
            }
            let impl_fn = *impl_fn;
            // The impl's generic arguments are recovered from
            // the self type by unification, exactly as for a
            // `Drop` impl (see `resolve_drop_instance`); a
            // resolution failure or a compiler panic on an odd
            // instantiation simply leaves this candidate
            // undemanded.
            let resolved = std::panic::catch_unwind(
                std::panic::AssertUnwindSafe(|| {
                    resolve_drop_instance(&impl_fn, cand_ty, args)
                        .filter(|inst| inst.has_body())
                        .and_then(|inst| {
                            sparagmos_driver::convert::with_body_materialization(
                                &inst.name(),
                                || inst.body(),
                            )
                            .map(|body| (inst, body))
                        })
                }),
            );
            let Ok(Some((inst, sm_body))) = resolved else {
                continue;
            };
            if !seen_instances.insert(inst.name().to_string()) {
                continue;
            }
            let def_id = conv.instance_def_id(inst.def.def_id(), &inst);
            if body_def_ids.contains(&def_id) {
                continue;
            }
            let name = inst.name().to_string();
            if bodies.iter().any(|(n, _)| n == &name) {
                continue;
            }
            let before = bodies.len();
            convert_item(
                conv,
                report,
                bodies,
                body_def_ids,
                body_def_names,
                name,
                def_id,
                Ok(Some(sm_body.clone())),
            );
            if bodies.len() > before {
                seed_bodies.push(sm_body);
                *demanded += 1;
            }
        }
    }
}

/// Certify the types with no `Drop` impl at all, in two key
/// forms. The first set keys the certified instantiations the
/// collected bodies drop, by the `Debug` rendering of the
/// converted type (the key the interpreter's glue builder
/// consults). The second keys every ADT the collection
/// converted a shape for by its canonical type path
/// ([`drop_type_key`]): the candidate walk cannot reach every
/// instantiation the glue builder plans -- a field spelled
/// through an associated-type projection over the container's
/// parameters is walked in its declared (generic) spelling, and
/// an instantiation visible only in a converted shape's field
/// tree never becomes a candidate -- but the certification's
/// evidence, absence from the merged impl-name set, is a
/// property of the type, not of the instantiation: a `Drop`
/// impl under any generic spelling puts the type's canonical
/// path in the set and blocks every instantiation alike. The
/// path set lets the glue builder apply the same verdict to an
/// instantiation the walk never produced.
pub(crate) fn certify_drop_no_impl(
    conv: &mut Converter,
    bodies: &[rustc_public::mir::Body],
) -> (
    sparagmos_mir::FastSet<String>,
    sparagmos_mir::FastSet<String>,
) {
    let mut candidates = Vec::new();
    let mut seen = Default::default();
    for body in bodies {
        for bb in &body.blocks {
            let rustc_public::mir::TerminatorKind::Drop { place, .. } = &bb.terminator.kind
            else {
                continue;
            };
            if let Some(ty) = drop_place_ty(body, place) {
                drop_candidates(&ty, &mut candidates, &mut seen);
            }
        }
        for (def, args) in sparagmos_driver::reach::call_targets(body) {
            if def.name() != "std::mem::drop" {
                continue;
            }
            if let Some(ty) = args.0.iter().find_map(|a| match a {
                GenericArgKind::Type(t) => Some(*t),
                _ => None,
            }) {
                drop_candidates(&ty, &mut candidates, &mut seen);
            }
        }
        // The types of places projected through a `Downcast`
        // step: a coroutine's state fields are projected that
        // way (a `Downcast` + `Field` pair from the state
        // object), and they are the one class of field type the
        // candidate walk cannot reach from a dropped type — a
        // coroutine definition declares no variant fields the
        // walk could substitute into. The interpreter's glue
        // builder plans a dropped coroutine state by state from
        // exactly these projected field types, so a state field
        // type no scan certifies (a foreign marker type like
        // `std::future::ResumeTy`, saved in every suspended
        // state) would refuse the whole drop.
        for place in downcast_places(body) {
            if let Some(ty) = drop_place_ty(body, &place) {
                drop_candidates(&ty, &mut candidates, &mut seen);
            }
        }
        // The modelled owned-iterator consumers, with the same
        // candidate source as the demand pass: the consumed
        // iterator's glue is built at conversion, and its field
        // tree is certified (or not) exactly as a dropped
        // place's would be.
        for (def, args) in sparagmos_driver::reach::call_targets(body) {
            if let Some(ty) = consumer_iterator_ty(&def, &args) {
                drop_candidates(&ty, &mut candidates, &mut seen);
            }
        }
        // The modelled owned-callable consumers, with the same
        // candidate source as the demand pass: the consumed
        // callable's glue is built at conversion, and its
        // capture tree is certified (or not) exactly as a
        // dropped place's would be.
        for (def, args) in sparagmos_driver::reach::call_targets(body) {
            if let Some(ty) = consumer_callable_ty(&def, &args) {
                drop_candidates(&ty, &mut candidates, &mut seen);
            }
        }
    }
    // The impl-name set the certification consults (see the
    // candidate loop): the union of the local scan and the
    // merged foreign scan, built on first use.
    let mut impl_names: Option<sparagmos_mir::FastSet<String>> = None;
    let mut out = sparagmos_mir::FastSet::default();
    let mut queried = 0usize;
    for (ty, def, args) in candidates {
        if queried >= MAX_DROP_NO_IMPL_CERTIFICATIONS {
            break;
        }
        if args_mention_params(&args) {
            continue;
        }
        queried += 1;
        let def_name = def.name();
        let type_key = drop_type_key(&def_name);
        // The certification asks whether ANY crate defines a
        // `Drop` impl for this key, so the scan is the union of
        // the local and merged foreign key sets: selecting one
        // scan by the rendered name's first segment would
        // certify a type whose impl lives in a same-named
        // auxiliary crate (the aux-build convention) as having
        // no impl at all, and the glue builder would then skip
        // a destructor that really runs. The keys are full
        // rendered paths, unique per type, so the union names
        // no impl the separate scans would not.
        let impl_names = impl_names.get_or_insert_with(|| {
            let mut names: sparagmos_mir::FastSet<String> =
                local_drop_impl_methods().into_keys().collect();
            let mut foreign_cache = None;
            names.extend(
                foreign_drop_impl_methods(&mut foreign_cache)
                    .keys()
                    .cloned(),
            );
            names
        });
        if impl_names.contains(&type_key) {
            continue;
        }
        let key = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            format!("{:?}", conv.ty(&ty))
        }));
        if let Ok(key) = key {
            out.insert(key);
        }
    }
    // The path-level companion set (see the function's doc):
    // the canonical path of every ADT with a converted shape,
    // certified by the same merged impl-name set the candidate
    // loop consulted. Building the set here reuses that scan;
    // a program whose candidate loop never ran it (no dropped
    // ADT at all) still pays it once, as the shapes exist
    // independently of the drops.
    let impl_names = impl_names.get_or_insert_with(|| {
        let mut names: sparagmos_mir::FastSet<String> =
            local_drop_impl_methods().into_keys().collect();
        let mut foreign_cache = None;
        names.extend(
            foreign_drop_impl_methods(&mut foreign_cache)
                .keys()
                .cloned(),
        );
        names
    });
    let mut type_keys = sparagmos_mir::FastSet::default();
    for id in conv.adt_shapes.keys() {
        let Some(name) = conv.def_names.get(id.index as usize) else {
            continue;
        };
        let key = drop_type_key(name);
        if !impl_names.contains(&key) {
            type_keys.insert(key);
        }
    }
    (out, type_keys)
}

/// Cap on drop-glue certifications per program: certification
/// is one compiler query per distinct instantiation, and a
/// program dropping more distinct types than this keeps the
/// uncertified (refused) treatment for the tail.
const MAX_DROP_CERTIFICATIONS: usize = 1024;

/// Cap on `certify_drop_no_impl`'s candidates per program,
/// far above [`MAX_DROP_CERTIFICATIONS`]: that certification
/// runs no compiler query -- a candidate is one lookup in the
/// collected impl-name table plus, for the types it certifies,
/// one type conversion -- so its cost grows with the
/// candidate list the body scan already paid to build. The
/// shared cap left the tail of a large program's list
/// uncertified (a run-make recipe binary drops some 1,900
/// distinct ADT instantiations through its dependency tree),
/// and every uncertified no-impl type's drop glue is refused,
/// which stops the program on an unsupported `Drop`
/// terminator. The cap remains as a sanity bound only.
const MAX_DROP_NO_IMPL_CERTIFICATIONS: usize = 65_536;

/// The ADT instantiations among the types the collected bodies
/// drop whose drop glue the compiler certifies empty, keyed by
/// the `Debug` rendering of the converted type (the key the
/// interpreter's glue builder consults). A foreign type's
/// destructor cannot be ruled out from the name table — an impl
/// the collection never demanded leaves no trace there — but
/// the compiler's own drop-in-place resolution is complete: an
/// empty shim means no destructor and no field glue anywhere in
/// the type's tree. A query that panics (an unaskable type, an
/// odd instantiation) certifies nothing.
pub(crate) fn certify_drop_trivial(
    conv: &mut Converter,
    bodies: &[rustc_public::mir::Body],
) -> sparagmos_mir::FastSet<String> {
    // Resolving `drop_in_place` requires the `drop_glue` lang
    // item; a crate graph without one (a minicore) makes the
    // query emit a fatal diagnostic instead of panicking, which
    // the `catch_unwind` below cannot contain. Certify nothing
    // there: no type is proven trivial, and conversion of the
    // crate itself is unaffected.
    if !sparagmos_driver::convert::drop_glue_lang_item_defined() {
        return sparagmos_mir::FastSet::default();
    }
    let mut candidates = Vec::new();
    let mut seen = Default::default();
    for body in bodies {
        for bb in &body.blocks {
            let rustc_public::mir::TerminatorKind::Drop { place, .. } = &bb.terminator.kind
            else {
                continue;
            };
            if let Some(ty) = drop_place_ty(body, place) {
                drop_candidates(&ty, &mut candidates, &mut seen);
            }
        }
        // A `std::mem::drop` call runs the dropped type's glue
        // without a `Drop` terminator; its argument type is a
        // certification candidate for the same reason.
        for (def, args) in sparagmos_driver::reach::call_targets(body) {
            if def.name() != "std::mem::drop" {
                continue;
            }
            if let Some(ty) = args.0.iter().find_map(|a| match a {
                GenericArgKind::Type(t) => Some(*t),
                _ => None,
            }) {
                drop_candidates(&ty, &mut candidates, &mut seen);
            }
        }
        // The types of places projected through a `Downcast`
        // step: a coroutine's state fields are projected that
        // way (a `Downcast` + `Field` pair from the state
        // object), and they are the one class of field type the
        // candidate walk cannot reach from a dropped type — a
        // coroutine definition declares no variant fields the
        // walk could substitute into. The interpreter's glue
        // builder plans a dropped coroutine state by state from
        // exactly these projected field types, so a state field
        // type no scan certifies (a foreign marker type like
        // `std::future::ResumeTy`, saved in every suspended
        // state) would refuse the whole drop.
        for place in downcast_places(body) {
            if let Some(ty) = drop_place_ty(body, &place) {
                drop_candidates(&ty, &mut candidates, &mut seen);
            }
        }
    }
    let mut out = sparagmos_mir::FastSet::default();
    let mut queried = 0usize;
    for (ty, _def, args) in candidates {
        if queried >= MAX_DROP_CERTIFICATIONS {
            break;
        }
        if args_mention_params(&args) {
            continue;
        }
        queried += 1;
        let certified = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let inst = Instance::resolve_drop_in_place(ty);
            if !inst.is_empty_shim() {
                return None;
            }
            Some(format!("{:?}", conv.ty(&ty)))
        }));
        if let Ok(Some(key)) = certified {
            out.insert(key);
        }
    }
    out
}

/// The compiler's verdict for every type a collected body's
/// `core::mem::needs_drop` call asks about, keyed by the asked
/// type's rendered tag (the key the interpreter's
/// `MemNeedsDrop` builtin receives). The verdict is the
/// emptiness of the type's drop-in-place shim — the same
/// resolution `certify_drop_trivial` trusts — so the answer
/// agrees with the drop glue the program runs by
/// construction: a union is answered by its own destructor
/// alone (its fields never carry glue), a struct or enum by
/// its destructor and its fields together. A query that
/// panics (an unaskable type, an odd instantiation) records
/// no verdict, and the builtin keeps its unsupported answer
/// for that type.
pub(crate) fn certify_needs_drop(
    conv: &mut Converter,
    bodies: &[rustc_public::mir::Body],
) -> sparagmos_mir::FastMap<String, bool> {
    // Resolving `drop_in_place` requires the `drop_glue` lang
    // item; a crate graph without one (a minicore) makes the
    // query emit a fatal diagnostic instead of panicking,
    // which the `catch_unwind` below cannot contain. Certify
    // nothing there, as in `certify_drop_trivial`.
    if !sparagmos_driver::convert::drop_glue_lang_item_defined() {
        return sparagmos_mir::FastMap::default();
    }
    let mut candidates: Vec<rustc_public::ty::Ty> = Vec::new();
    let mut seen: sparagmos_mir::FastSet<String> = Default::default();
    for body in bodies {
        for (def, args) in sparagmos_driver::reach::call_targets(body) {
            let name = def.name();
            if name != "std::mem::needs_drop" && name != "core::mem::needs_drop" {
                continue;
            }
            if args_mention_params(&args) {
                continue;
            }
            let Some(ty) = args.0.iter().find_map(|a| match a {
                GenericArgKind::Type(t) => Some(*t),
                _ => None,
            }) else {
                continue;
            };
            if seen.insert(format!("{ty:?}")) {
                candidates.push(ty);
            }
        }
    }
    let mut out = sparagmos_mir::FastMap::default();
    let mut queried = 0usize;
    for ty in candidates {
        if queried >= MAX_DROP_CERTIFICATIONS {
            break;
        }
        queried += 1;
        let certified = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let inst = Instance::resolve_drop_in_place(ty);
            let needs = !inst.is_empty_shim();
            let converted = conv.ty(&ty);
            let key = conv.layout_key(&converted);
            (key, needs)
        }));
        if let Ok((key, needs)) = certified {
            out.insert(key, needs);
        }
    }
    out
}

/// The `dyn` trait references one Stable MIR body forms: every
/// unsizing cast whose target mentions a `dyn` type and whose
/// source pointee is a concrete sized type, as a `TraitRef` with
/// that type as `Self` — the vtable the cast materializes, in
/// Stable MIR terms. Casts from another `dyn` type (a supertrait
/// upcast) name no concrete type and are skipped: the sized
/// formation of the same value elsewhere in the program demands
/// the full vtable, supertraits included. Casts whose pointee
/// still mentions a type parameter are skipped the same way: a
/// monomorphic instance body carries the concrete cast.
fn dyn_trait_refs(body: &rustc_public::mir::Body) -> Vec<rustc_public::ty::TraitRef> {
    /// One wrapper layer on the way from a cast's target type to
    /// the `dyn` type inside it: a reference layer, a raw-pointer
    /// layer, or the generic-argument index of an ADT layer.
    #[derive(Clone, Copy)]
    enum DynStep {
        Ref,
        RawPtr,
        Arg(usize),
    }
    /// The bounds of the `dyn` type inside `ty`, together with
    /// the wrapper path to it:
    /// the vtable a cast materializes belongs to the source type
    /// the same path names — the layers above the `dyn` are the
    /// pointer the value travels through, and everything at the
    /// path's end is the trait's `Self`, wrapper layers included:
    /// `Box<Box<T>>` cast to `Box<dyn Trait>` forms the vtable of
    /// `Box<T>` (the trait is implemented for `Box<T>`), not of
    /// `T`. Stripping every pointer wrapper instead (the fallback
    /// in `pointee`) names a `Self` no impl answers for.
    fn find_dyn_path(
        ty: &Ty,
    ) -> Option<(
        Vec<rustc_public::ty::Binder<rustc_public::ty::ExistentialPredicate>>,
        Vec<DynStep>,
    )> {
        match ty.kind() {
            TyKind::RigidTy(RigidTy::Dynamic(bounds, _)) => Some((bounds, Vec::new())),
            TyKind::RigidTy(RigidTy::Ref(_, inner, _)) => {
                let (bounds, mut path) = find_dyn_path(&inner)?;
                path.insert(0, DynStep::Ref);
                Some((bounds, path))
            }
            TyKind::RigidTy(RigidTy::RawPtr(inner, _)) => {
                let (bounds, mut path) = find_dyn_path(&inner)?;
                path.insert(0, DynStep::RawPtr);
                Some((bounds, path))
            }
            TyKind::RigidTy(RigidTy::Adt(_, args)) => {
                for (i, arg) in args.0.iter().enumerate() {
                    if let GenericArgKind::Type(t) = arg {
                        if let Some((bounds, mut path)) = find_dyn_path(t) {
                            path.insert(0, DynStep::Arg(i));
                            return Some((bounds, path));
                        }
                    }
                }
                None
            }
            _ => None,
        }
    }
    /// The source type a `dyn` path names (see `find_dyn_path`):
    /// apply each wrapper step of the target to the source.
    /// `None` when the shapes diverge (the caller falls back to
    /// the heuristic walk in `pointee`).
    fn pointee_at(ty: &Ty, path: &[DynStep]) -> Option<Ty> {
        let mut ty = *ty;
        for step in path {
            ty = match (step, ty.kind()) {
                (DynStep::Ref, TyKind::RigidTy(RigidTy::Ref(_, inner, _))) => inner,
                (DynStep::RawPtr, TyKind::RigidTy(RigidTy::RawPtr(inner, _))) => inner,
                (DynStep::Arg(i), TyKind::RigidTy(RigidTy::Adt(_, args))) => {
                    match args.0.get(*i) {
                        Some(GenericArgKind::Type(t)) => *t,
                        _ => return None,
                    }
                }
                _ => return None,
            };
        }
        Some(ty)
    }
    fn pointee(ty: &Ty) -> Ty {
        fn first_type_arg(args: &rustc_public::ty::GenericArgs) -> Option<Ty> {
            args.0.iter().find_map(|a| match a {
                GenericArgKind::Type(t) => Some(*t),
                _ => None,
            })
        }
        // The heuristic walk, kept as the fallback for shapes
        // the target-driven path (`find_dyn_path` / `pointee_at`)
        // cannot follow: the first step is the plain pointee step
        // (any ADT gives up its first type argument) and the walk
        // continues through the standard pointer wrappers (`Pin`,
        // `Box`, `Rc`, `Arc`, the `Weak`s) and references until
        // the sized type itself. Any other ADT stops the walk, as
        // its first argument is not a pointee.
        let mut ty = match ty.kind() {
            TyKind::RigidTy(RigidTy::Ref(_, inner, _)) => inner,
            TyKind::RigidTy(RigidTy::RawPtr(inner, _)) => inner,
            TyKind::RigidTy(RigidTy::Adt(_, args)) => {
                first_type_arg(&args).unwrap_or(*ty)
            }
            _ => *ty,
        };
        loop {
            match ty.kind() {
                TyKind::RigidTy(RigidTy::Ref(_, inner, _)) => ty = inner,
                TyKind::RigidTy(RigidTy::RawPtr(inner, _)) => ty = inner,
                TyKind::RigidTy(RigidTy::Adt(def, args)) => {
                    match def.name().as_str() {
                        "std::pin::Pin"
                        | "core::pin::Pin"
                        | "std::boxed::Box"
                        | "alloc::boxed::Box"
                        | "std::rc::Rc"
                        | "alloc::rc::Rc"
                        | "std::sync::Arc"
                        | "alloc::sync::Arc"
                        | "std::rc::Weak"
                        | "alloc::rc::Weak"
                        | "std::sync::Weak"
                        | "alloc::sync::Weak" => match first_type_arg(&args) {
                            Some(inner) => ty = inner,
                            None => return ty,
                        },
                        _ => return ty,
                    }
                }
                _ => return ty,
            }
        }
    }
    let locals = body.locals();
    let mut out = Vec::new();
    for bb in &body.blocks {
        for stmt in &bb.statements {
            let rustc_public::mir::StatementKind::Assign(_, rv) = &stmt.kind else {
                continue;
            };
            let rustc_public::mir::Rvalue::Cast(kind, op, target) = rv else {
                continue;
            };
            if !matches!(
                kind,
                rustc_public::mir::CastKind::PointerCoercion(
                    rustc_public::mir::PointerCoercion::Unsize
                )
            ) {
                continue;
            }
            let Some((bounds, dyn_path)) = find_dyn_path(target) else {
                continue;
            };
            let Ok(src) = op.ty(&locals) else {
                continue;
            };
            let concrete = pointee_at(&src, &dyn_path).unwrap_or_else(|| pointee(&src));
            if matches!(concrete.kind(), TyKind::RigidTy(RigidTy::Dynamic(..))) {
                continue;
            }
            if args_mention_params(&GenericArgs(vec![GenericArgKind::Type(concrete)])) {
                continue;
            }
            for bound in &bounds {
                if let rustc_public::ty::ExistentialPredicate::Trait(et) = &bound.value {
                    // A higher-ranked object's existential
                    // arguments carry the `dyn` binder's own
                    // regions; erase them so the reference can
                    // be asked for its vtable (see
                    // `erase_bound_regions_args`).
                    let erased = rustc_public::ty::ExistentialTraitRef {
                        def_id: et.def_id,
                        generic_args: sparagmos_driver::convert::erase_bound_regions_args(
                            &et.generic_args,
                        ),
                    };
                    out.push(erased.with_self_ty(concrete));
                }
            }
        }
    }
    out
}

/// Cap on vtable method bodies demanded per program across all
/// [`demand_dyn_instances`] calls, mirroring the drop demand's cap.
const MAX_DEMANDED_DYN_BODIES: usize = 256;

/// Demand a converted body for every method of every vtable the
/// scanned bodies form (see [`dyn_trait_refs`]).
///
/// A method called through a `dyn` receiver has no demand edge the
/// other passes can follow: resolving the trait method with the
/// `dyn` type itself yields a virtual instance, which has no body,
/// so a trait *default* method — whose only body is the trait's
/// own, instantiated with the concrete `Self` — is never demanded
/// at all, and the interpreter's vtable lookup finds neither an
/// impl body nor a default body at the call. The body a vtable
/// dispatch actually reaches is the instance the compiler puts in
/// the concrete type's vtable: an impl method when the impl
/// provides one, the trait's default body instantiated with the
/// concrete `Self` when it does not. Demanding exactly those
/// instances (the compiler's own vtable entries, supertrait
/// vtables included through their `TraitVPtr` entries) puts the
/// dispatch target in the program under the instance name the
/// interpreter's lookup constructs
/// (`<{concrete} as {trait}>::{method}`). An instance an earlier
/// pass already converted is skipped by identity and by name, so
/// a collected impl body is never shadowed by the default body —
/// the vtable itself already encodes that priority.
///
/// Instances with no MIR body available (a non-generic,
/// non-inline library method is the common case) are left alone:
/// the dispatch stays the interpreter's explicit unsupported
/// error, as before. `Fn`-family traits are skipped: their vtable
/// entries are call shims, and `dyn Fn` calls are executed through
/// the callable value, never through this lookup. Every converted
/// instance whose definition is a deferred definition is recorded
/// in `credited` (instance count and first instance's shape); the
/// caller credits it in the demand accounting once the demand
/// passes have run (see the call sites in `collect`).
#[allow(clippy::too_many_arguments)]
/// Record the location stamp of the `Fn`-family vtable shim
/// for the trait reference `tr` (whose `Self` is a concrete
/// callable type), if this trait is one of the `Fn` traits and
/// its shim location is not recorded yet. The vtable's method
/// entry for the trait's own call method is the shim instance;
/// its body is the generated shim, and the stamp of the shim's
/// call into the callable body is the trait method's definition
/// location in core.
fn note_fn_shim(
    conv: &mut Converter,
    tr: &rustc_public::ty::TraitRef,
) {
    let (kind, method) = match tr.def_id.name().as_str() {
        "std::ops::Fn" | "core::ops::Fn" => (0, "call"),
        "std::ops::FnMut" | "core::ops::FnMut" => (1, "call_mut"),
        "std::ops::FnOnce" | "core::ops::FnOnce" => (2, "call_once"),
        _ => return,
    };
    if conv.fn_shim_locations[kind].is_some() {
        return;
    }
    let Ok(entries) = std::panic::catch_unwind(
        std::panic::AssertUnwindSafe(|| tr.vtable_entries()),
    ) else {
        return;
    };
    for entry in entries {
        let rustc_public::ty::VtblEntry::Method(inst) = entry else {
            continue;
        };
        if !inst.name().ends_with(method) {
            continue;
        }
        let Ok(Some(shim_body)) = std::panic::catch_unwind(
            std::panic::AssertUnwindSafe(|| {
                sparagmos_driver::convert::with_body_materialization(
                    &inst.name(),
                    || inst.body(),
                )
            }),
        ) else {
            continue;
        };
        conv.note_fn_shim_location(kind, &shim_body);
        return;
    }
}

/// Record what a `Coroutine` trait reference's vtable
/// carries for the interpreter's track-caller handling: the
/// `resume` shim's location stamp, and — when the vtable's
/// method entry is the compiler's resume shim, which it
/// generates only for a `#[track_caller]` coroutine — the
/// coroutine's plain definition path. A coroutine that is
/// not `#[track_caller]` has its own resume instance as the
/// entry instead, and there is nothing to record for it.
fn note_coroutine_shim(
    conv: &mut Converter,
    tr: &rustc_public::ty::TraitRef,
) {
    if !matches!(
        tr.def_id.name().as_str(),
        "std::ops::Coroutine" | "core::ops::Coroutine"
    ) {
        return;
    }
    let Ok(entries) = std::panic::catch_unwind(
        std::panic::AssertUnwindSafe(|| tr.vtable_entries()),
    ) else {
        return;
    };
    for entry in entries {
        let rustc_public::ty::VtblEntry::Method(inst) = entry else {
            continue;
        };
        let Ok(Some(host)) = std::panic::catch_unwind(
            std::panic::AssertUnwindSafe(|| {
                sparagmos_driver::convert::with_body_materialization(
                    &inst.name(),
                    || inst.body(),
                )
            }),
        ) else {
            continue;
        };
        if matches!(inst.kind, rustc_public::mir::mono::InstanceKind::Shim) {
            if let Some(path) = shim_coroutine_path(&host) {
                conv.note_track_caller_coroutine(path);
            }
        }
        conv.note_coroutine_shim_location(&host, &tr.def_id);
        return;
    }
}

/// The plain definition path of the coroutine a
/// `Coroutine::resume` shim body forwards to: the shim's
/// call names the resume method with the coroutine type as
/// its `Self` argument, and the coroutine definition's name
/// is the path the interpreter registers the coroutine body
/// under, without instance arguments.
fn shim_coroutine_path(shim: &rustc_public::mir::Body) -> Option<String> {
    for block in &shim.blocks {
        let rustc_public::mir::TerminatorKind::Call { func, .. } =
            &block.terminator.kind
        else {
            continue;
        };
        let rustc_public::mir::Operand::Constant(c) = func else {
            continue;
        };
        let rustc_public::ty::TyKind::RigidTy(rustc_public::ty::RigidTy::FnDef(
            _,
            args,
        )) = c.const_.ty().kind()
        else {
            continue;
        };
        let Some(rustc_public::ty::GenericArgKind::Type(self_ty)) =
            args.0.first()
        else {
            continue;
        };
        if let rustc_public::ty::TyKind::RigidTy(
            rustc_public::ty::RigidTy::Coroutine(def, _),
        ) = self_ty.kind()
        {
            return Some(def.name());
        }
    }
    None
}

/// Whether `registered` is an impl-instance key
/// (`<Self as Trait>::method`) for the same method the
/// instance name `instance` ends in. A registration of that
/// shape is one the interpreter's virtual-call resolution
/// can already reach — by its exact candidate when the
/// spelling matches, and otherwise by its unique-impl scan —
/// so the instance needs no second registration under
/// another spelling of the same key.
fn impl_instance_key_for(registered: &str, instance: &str) -> bool {
    if !registered.starts_with('<') {
        return false;
    }
    let method_of = |n: &str| {
        n.rsplit_once("::")
            .map(|(_, m)| m.split("::<").next().unwrap_or(m).to_string())
    };
    match (method_of(registered), method_of(instance)) {
        (Some(a), Some(b)) => !a.is_empty() && a == b,
        _ => false,
    }
}

/// The `Any` trait references of the payload vtables the
/// modelled panic path forms at runtime, named by one
/// scanned body (see [`demand_dyn_instances`]): the
/// interpreter is the panic runtime, so a caught payload's
/// `Box<dyn Any + Send>` is fabricated by the modelled
/// panic path (`PanicCleanup` in the interpreter) rather
/// than formed by an unsizing cast in any body -- no cast
/// names its vtable, and the vtable's method bodies (the
/// concrete type's `type_id` above all) enter the program
/// only when demanded here. Without the demand, a caught
/// payload's `is` / `downcast_ref` / `downcast` under the
/// collected std bodies stops at the virtual `type_id`
/// call, whose concrete body is not in the program.
///
/// The payload types a body can raise are the ones the
/// modelled path fabricates:
///
/// - the argument type of a `panic_any` / `begin_panic`
///   call in the body: that call raises its argument as
///   the payload, boxed as that very type.
/// - `&str` and `String`, for the message panics: the
///   modelled panic entries (the `core::panicking`
///   entries, `assert_failed`, the borrow leaf) raise a
///   literal message as a `&str` payload and a formatted
///   message as a `String` payload. A body calling
///   `catch_unwind` names the same pair on its own: the
///   raise it catches can hide inside a modelled
///   operation no scanned body spells out, and the pair
///   is the whole set of message payloads such a raise
///   can carry.
///
/// A payload type still mentioning a generic parameter
/// names no concrete vtable and is skipped, exactly as
/// in [`dyn_trait_refs`]. The `Any` reference and the
/// `String` type are resolved once per program on the
/// converter (see `Converter::any_trait_ref` /
/// `Converter::string_ty`): no scanned body need mention
/// either for a payload of that type to be raised.
///
/// The demand runs only in the MIR-std configuration
/// (`conv.mir_std`), the one configuration whose claims
/// retire: in every other configuration the models serve
/// the payload downcasts, the demanded bodies would
/// never be called, and a body the JIT cannot compile
/// (a `type_id` body returns its `TypeId` as an ADT
/// constant) would poison a JIT run whose program
/// merely mentions a panic.
fn payload_trait_refs(
    conv: &mut Converter,
    body: &rustc_public::mir::Body,
) -> Vec<rustc_public::ty::TraitRef> {
    if !conv.mir_std {
        return Vec::new();
    }
    let mut payload_tys: Vec<Ty> = Vec::new();
    let mut message_payload = false;
    for bb in &body.blocks {
        let rustc_public::mir::TerminatorKind::Call { func, .. } = &bb.terminator.kind
        else {
            continue;
        };
        let rustc_public::mir::Operand::Constant(c) = func else {
            continue;
        };
        let TyKind::RigidTy(RigidTy::FnDef(def, args)) = c.const_.ty().kind() else {
            continue;
        };
        match def.name().as_str() {
            // `panic_any` raises its argument as the
            // payload; `begin_panic` is the entry it (and
            // the `panic_any` lang machinery) lowers to,
            // with the payload type as its first argument
            // in both spellings.
            "std::panic::panic_any" | "std::panicking::begin_panic" | "std::rt::begin_panic" => {
                if let Some(GenericArgKind::Type(t)) = args.0.first() {
                    if !args_mention_params(&GenericArgs(vec![GenericArgKind::Type(*t)])) {
                        payload_tys.push(*t);
                    }
                }
            }
            // The modelled message-panic entries and the
            // catching entry itself: their payloads are
            // the `&str` / `String` pair (see the doc
            // above).
            "core::panicking::panic"
            | "core::panicking::panic_fmt"
            | "std::rt::panic_fmt"
            | "core::panicking::panic_bounds_check"
            | "core::panicking::panic_misaligned_pointer_dereference"
            | "core::panicking::panic_invalid_enum_construction"
            | "core::panicking::panic_null_pointer_dereference"
            | "core::panicking::assert_failed"
            | "core::panicking::assert_failed_inner"
            | "core::cell::panic_already_borrowed"
            | "std::cell::panic_already_borrowed"
            | "std::panicking::catch_unwind"
            | "core::intrinsics::catch_unwind"
            | "std::intrinsics::catch_unwind" => {
                message_payload = true;
            }
            _ => {}
        }
    }
    if payload_tys.is_empty() && !message_payload {
        return Vec::new();
    }
    let Some(any_ref) = conv.any_trait_ref() else {
        return Vec::new();
    };
    let mut out: Vec<rustc_public::ty::TraitRef> = Vec::new();
    if message_payload {
        // The `&str` payload type: a shared reference to
        // the string type, regions erased exactly as the
        // vtable queries elsewhere erase them.
        let str_ref = Ty::from_rigid_kind(RigidTy::Ref(
            rustc_public::ty::Region {
                kind: rustc_public::ty::RegionKind::ReErased,
            },
            Ty::from_rigid_kind(RigidTy::Str),
            rustc_public::mir::Mutability::Not,
        ));
        out.push(any_ref.with_self_ty(str_ref));
        if let Some(string_ty) = conv.string_ty() {
            out.push(any_ref.with_self_ty(string_ty));
        }
    }
    for t in payload_tys {
        out.push(any_ref.with_self_ty(t));
    }
    out
}

pub(crate) fn demand_dyn_instances(
    conv: &mut Converter,
    report: &mut ConversionReport,
    bodies: &mut Vec<(String, Body)>,
    body_def_ids: &mut Vec<sparagmos_mir::DefId>,
    body_def_names: &mut Vec<String>,
    sources: &[rustc_public::mir::Body],
    deferred_defs: &sparagmos_mir::FastSet<rustc_public::DefId>,
    credited: &mut sparagmos_mir::FastMap<rustc_public::DefId, (usize, (usize, usize, usize))>,
    demanded: &mut usize,
) -> Vec<rustc_public::mir::Body> {
    use std::collections::VecDeque;
    let mut queue: VecDeque<rustc_public::mir::Body> = sources.iter().cloned().collect();
    let mut seen_refs: sparagmos_mir::FastSet<String> = sparagmos_mir::FastSet::default();
    let mut new_bodies: Vec<rustc_public::mir::Body> = Vec::new();
    // The trait references of the vtables the constants
    // decoded so far form (see `Converter::vtable_demand`):
    // no scanned body's cast names them, so they ride the
    // first scanned body's iteration.
    let mut extra_refs: Vec<rustc_public::ty::TraitRef> = if queue.is_empty() {
        // No scanned body to ride: leave the recorded refs for
        // a later call of this pass.
        Vec::new()
    } else {
        std::mem::take(&mut conv.vtable_demand)
    };
    while let Some(body) = queue.pop_front() {
        // Vtable queries go through the compiler's internals and
        // can panic on exotic traits; isolate each scanned body
        // exactly as the other demand passes do, so this pass can
        // never make a crate convert worse.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut converted_now: Vec<rustc_public::mir::Body> = Vec::new();
            for tref in dyn_trait_refs(&body)
                .into_iter()
                .chain(extra_refs.drain(..))
                .chain(payload_trait_refs(conv, &body))
            {
                if !seen_refs.insert(format!("{tref:?}")) {
                    continue;
                }
                let mut vtables: VecDeque<rustc_public::ty::TraitRef> =
                    VecDeque::from([tref]);
                while let Some(tr) = vtables.pop_front() {
                    if matches!(
                        tr.def_id.name().as_str(),
                        "std::ops::Fn"
                            | "core::ops::Fn"
                            | "std::ops::FnMut"
                            | "core::ops::FnMut"
                            | "std::ops::FnOnce"
                            | "core::ops::FnOnce"
                    ) {
                        // `Fn`-trait dispatch is the interpreter's
                        // own `CallTrait` machinery, so no vtable
                        // bodies are demanded — but the vtable's
                        // method entry is the compiler-generated
                        // shim whose location a track-caller
                        // closure entered through this `dyn`
                        // receiver observes, so record it before
                        // skipping (see
                        // `Converter::note_fn_shim_location`).
                        note_fn_shim(conv, &tr);
                        continue;
                    }
                    note_coroutine_shim(conv, &tr);
                    let Ok(entries) = std::panic::catch_unwind(
                        std::panic::AssertUnwindSafe(|| tr.vtable_entries()),
                    ) else {
                        continue;
                    };
                    for entry in entries {
                        match entry {
                            rustc_public::ty::VtblEntry::TraitVPtr(super_ref) => {
                                if seen_refs.insert(format!("{super_ref:?}")) {
                                    vtables.push_back(super_ref);
                                }
                            }
                            rustc_public::ty::VtblEntry::Method(inst) => {
                                if *demanded >= MAX_DEMANDED_DYN_BODIES {
                                    continue;
                                }
                                if !matches!(
                                    inst.kind,
                                    rustc_public::mir::mono::InstanceKind::Item
                                ) {
                                    continue;
                                }
                                let Ok(true) = std::panic::catch_unwind(
                                    std::panic::AssertUnwindSafe(|| inst.has_body()),
                                ) else {
                                    continue;
                                };
                                let Ok(Some(sbody)) = std::panic::catch_unwind(
                                    std::panic::AssertUnwindSafe(|| {
                                        sparagmos_driver::convert::with_body_materialization(
                                            &inst.name(),
                                            || inst.body(),
                                        )
                                    }),
                                ) else {
                                    continue;
                                };
                                // The dedup that matters here is the
                                // instance *name*: the interpreter's
                                // virtual-call resolution looks the
                                // callee up by its full instance name
                                // (`<Concrete as Trait>::method`), but
                                // the instance-demand pass registers
                                // the first converted instance of a
                                // definition under the definition's
                                // plain name, so an instance that was
                                // already converted for a static or
                                // generic call is present in the
                                // program under a spelling dispatch
                                // never constructs. A `DefId` match
                                // alone must therefore not skip this
                                // registration: the same instance body
                                // is registered once more under its
                                // own name (direct calls resolve
                                // through the `DefId` table to the
                                // same body under either spelling,
                                // and program keys are name-based).
                                //
                                // Two qualifications. The second
                                // registration clones the body the
                                // first conversion produced instead
                                // of converting the instance again:
                                // the body is the same, and a second
                                // conversion only redoes the work.
                                // And it happens only when the
                                // registration the instance already
                                // has is not itself an impl-instance
                                // key for this method: a second
                                // impl-key spelling of one instance
                                // (the collection's named-region
                                // spelling next to this pass's
                                // erased one, say) leaves the
                                // interpreter's impl scan with two
                                // candidate keys for a single impl,
                                // and the scan, which must not guess
                                // between genuinely different impls
                                // of one trait, declines both — the
                                // dispatch then fails although the
                                // body is in the program.
                                let name = inst.name().to_string();
                                if bodies.iter().any(|(n, _)| n == &name) {
                                    continue;
                                }
                                let def_id =
                                    conv.instance_def_id(inst.def.def_id(), &inst);
                                let before = bodies.len();
                                match body_def_ids
                                    .iter()
                                    .position(|id| *id == def_id)
                                {
                                    Some(existing)
                                        if impl_instance_key_for(
                                            &body_def_names[existing],
                                            &name,
                                        ) =>
                                    {
                                        // Already registered under a
                                        // key dispatch can reach.
                                    }
                                    Some(existing) => {
                                        bodies.push((
                                            name.clone(),
                                            bodies[existing].1.clone(),
                                        ));
                                        body_def_ids.push(def_id);
                                        body_def_names.push(name.clone());
                                        report.functions.push(FnReport {
                                            name: name.clone(),
                                            blocks: sbody.blocks.len(),
                                            locals: sbody.locals().len(),
                                            arg_count: sbody.arg_locals().len(),
                                            outcome: FnOutcome::Converted,
                                        });
                                    }
                                    None => {
                                        convert_item(
                                            conv,
                                            report,
                                            bodies,
                                            body_def_ids,
                                            body_def_names,
                                            name,
                                            def_id,
                                            Ok(Some(sbody.clone())),
                                        );
                                    }
                                }
                                if bodies.len() > before {
                                    *demanded += 1;
                                    converted_now.push(sbody.clone());
                                    if deferred_defs.contains(&inst.def.def_id()) {
                                        let entry = credited
                                            .entry(inst.def.def_id())
                                            .or_insert_with(|| {
                                                (
                                                    0,
                                                    (
                                                        sbody.blocks.len(),
                                                        sbody.locals().len(),
                                                        sbody.arg_locals().len(),
                                                    ),
                                                )
                                            });
                                        entry.0 += 1;
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            converted_now
        }));
        match outcome {
            Ok(converted_now) => {
                for sbody in converted_now {
                    queue.push_back(sbody.clone());
                    new_bodies.push(sbody);
                }
            }
            Err(_) => {
                let _ = take_captured_panic();
            }
        }
    }
    new_bodies
}

/// Account for a constant that has no MIR body anywhere: a
/// *trivial* constant (a literal, a path to another constant, a
/// const parameter). rustc represents such constants without a
/// body by design — its `is_trivial_const` check is what makes
/// body retrieval return `None` for an otherwise available local
/// constant — because the value is folded into every use site:
/// the bodies that use the constant carry the evaluated value,
/// so nothing is missing from the program and there is no body
/// to convert. The constant is therefore accounted as converted,
/// with no body, instead of being reported as a missing body.
pub(crate) fn account_trivial_const(report: &mut ConversionReport, name: String) {
    report.bodyless_converted += 1;
    report.functions.push(FnReport {
        name,
        blocks: 0,
        locals: 0,
        arg_count: 0,
        outcome: FnOutcome::Converted,
    });
}
