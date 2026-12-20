
//! Drop glue and panic-aware call tails for the MIR front end.
//!
//! Two halves of one mechanism — running destructors, on the
//! normal path and on the panic path:
//!
//! * A MIR `Drop` terminator *runs* the dropped value's glue
//!   ([`FnLower::emit_drop_glue`]): the type's own `Drop::drop`
//!   method, when the program holds a body for it, called with
//!   `&mut place`, then the glue of the parts (a single-variant
//!   ADT's fields, a tuple's elements, an array's elements),
//!   recursively. This mirrors the interpreter's drop glue in
//!   scope: shapes the glue cannot account for (a multi-variant
//!   ADT's fields — the active variant is not read back — a
//!   `Box`'s pointee, library types whose destructors the builtin
//!   layer owns) keep the historical no-op behaviour for that part
//!   instead of failing the function.
//! * A call (guest or builtin) whose MIR terminator carries an
//!   unwind cleanup block seals with the backend's `BranchPanic`
//!   terminator ([`FnLower::begin_panic_aware_tail`]): a callee's
//!   panic enters the caller's cleanup block — with the panic flag
//!   cleared, so the cleanup's own calls run — instead of returning
//!   straight past it. The cleanup's closing `Resume` raises the
//!   flag again (see the `Resume` arm of `lower_terminator`), so
//!   the panic continues into the next caller's cleanup, frame by
//!   frame, exactly the interpreter's unwinding model. A panic
//!   raised *inside* a cleanup (a panicking destructor) returns
//!   through the plain `CheckPanic` path and abandons the rest of
//!   that cleanup — where a native double panic would abort, this
//!   model propagates the new panic; no test in the target family
//!   distinguishes the two.

use sparagmos_mir as mir;

use crate::ir::{Instr, Operand as IrOperand, Terminator as IrTerminator};

use super::*;

/// The byte index of the `>` matching the `<` at byte `open`
/// in `s`, or `None` when the group never closes. (The driver's
/// demand pass computes the same key with the same helpers.)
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
/// `<...>` group) ` as ` separator in `s`, or `None`.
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

/// The canonical key of a rendered type path: every `<...>`
/// group removed, except that a `<X as Trait>` group stands for
/// `X` itself (the rendering of a type whose path passes through
/// an impl). Computed identically from an ADT's rendered name
/// and from a `Drop` impl method's self-type rendering, so the
/// two meet at the bare path — the driver's `drop_type_key`.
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

impl<'a> FnLower<'a> {
    /// Seal the current segment as the panic-aware tail of a call
    /// (or of a drop): when the current call terminator carries an
    /// unwind cleanup block, seal with `BranchPanic` into it and
    /// continue filling the fresh normal continuation block (the
    /// caller then emits any post-call work — a memory
    /// destination's store-through — and seals the final jump).
    /// Without a cleanup block this is the historical tail: a
    /// plain `CheckPanic` in the current segment.
    pub(super) fn begin_panic_aware_tail(&mut self, cleanup: Option<u32>) {
        match cleanup {
            Some(cleanup) => {
                let ok = self.new_block();
                self.seal_and_continue(
                    IrTerminator::BranchPanic {
                        panic_blk: cleanup,
                        ok_blk: ok,
                    },
                    ok,
                );
            }
            None => self.emit(Instr::CheckPanic),
        }
    }

    /// The program index of the `Drop::drop` method for the ADT
    /// `def`, when the program holds a body for it. Only guest
    /// (non-library) types are considered: library destructors
    /// (`String`, `Vec`, …) belong to the builtin layer, which
    /// owns the allocations behind them, so their glue stays the
    /// historical no-op here. The impl is found by name — the
    /// driver's definition table renders it
    /// `<path as core::ops::Drop>::drop` — with the self type and
    /// the ADT name reduced to the same canonical key
    /// ([`drop_type_key`]); generic arguments are stripped by the
    /// key, so two instantiations of one generic type share the
    /// first matching body, the demand pass's own caveat.
    fn drop_dtor(&self, def: mir::DefId) -> Option<u32> {
        let adt_name = self.def_names.get(&def)?;
        let key = drop_type_key(adt_name);
        if key.starts_with("std::") || key.starts_with("core::") || key.starts_with("alloc::") {
            return None;
        }
        for (did, name) in self.def_names.iter() {
            if !(name.ends_with(" as core::ops::Drop>::drop")
                || name.ends_with(" as std::ops::Drop>::drop"))
            {
                continue;
            }
            let Some(inner_end) = balanced_group_end(name, 0) else {
                continue;
            };
            let inner = &name[1..inner_end];
            let Some(as_pos) = top_level_as_pos(inner) else {
                continue;
            };
            if drop_type_key(&inner[..as_pos]) != key {
                continue;
            }
            let idx = self.def_index.get(did).copied()?;
            // A destructor takes exactly one argument (`&mut self`).
            if self.param_tys.get(idx).map(|tys| tys.len()) != Some(1) {
                return None;
            }
            return Some(idx as u32);
        }
        None
    }

    /// Whether `def` is `Box`: its pointee's glue is not run (the
    /// allocation behind a `Box` is the allocator's business, and
    /// the historical model leaks it), so a `Box` place drops
    /// nothing here.
    fn is_box_def(&self, def: mir::DefId) -> bool {
        matches!(
            self.def_names.get(&def).map(|n| n.as_str()),
            Some("std::boxed::Box") | Some("alloc::boxed::Box")
        )
    }

    /// The runtime address of `place`, emitting the place's
    /// checks first for a memory place. `None` when the place
    /// does not resolve (the glue for it is skipped, never an
    /// error: the `Drop` terminator's own resolution check has
    /// already run by the time glue is emitted).
    fn place_address(&mut self, place: &mir::Place) -> Option<u32> {
        match self.classify_place(place).ok()? {
            PlaceLoc::Slots { first, .. } => {
                let addr = self.fresh();
                self.emit(Instr::SlotAddr { dst: addr, slot: first });
                Some(addr)
            }
            PlaceLoc::Mem { addr, checks, .. } => {
                self.emit_checks(&checks);
                Some(self.materialize_addr(&addr))
            }
        }
    }

    /// Emit the drop glue of `place` (of type `ty`): the type's
    /// own destructor call, then the parts' glue, recursively.
    /// Anything the glue cannot account for is skipped silently —
    /// a part left undropped leaks, as every drop did before this
    /// glue existed; it never fails the function.
    pub(super) fn emit_drop_glue(&mut self, place: &mir::Place, ty: &mir::Ty, depth: usize) {
        if depth > 16 {
            return;
        }
        let ty = peel_binder(ty);
        match ty {
            mir::Ty::Adt(def, _) => {
                let def = *def;
                if self.is_box_def(def) {
                    return;
                }
                if let Some(dtor) = self.drop_dtor(def) {
                    if let Some(addr) = self.place_address(place) {
                        let dst = self.fresh();
                        self.emit(Instr::Call {
                            dst,
                            dst2: None,
                            func: dtor,
                            args: vec![IrOperand::Value(addr)],
                        });
                    }
                }
                // The fields of a single-variant ADT (a struct, a
                // single-variant enum). A multi-variant ADT's
                // fields are not dropped: which variant is active
                // is not read back here.
                if let Ok(layout) = self.adt_layout(ty) {
                    if layout.variants.len() == 1 {
                        let fields = layout.variants[0].clone();
                        for (idx, field) in fields.iter().enumerate() {
                            let sub = place.clone().field(idx as u32, field.ty.clone());
                            self.emit_drop_glue(&sub, &field.ty, depth + 1);
                        }
                    }
                }
            }
            mir::Ty::Tuple(fields) => {
                let fields = fields.clone();
                for (idx, field_ty) in fields.iter().enumerate() {
                    let sub = place.clone().field(idx as u32, field_ty.clone());
                    self.emit_drop_glue(&sub, field_ty, depth + 1);
                }
            }
            mir::Ty::Array(elem, mir::ArrayLen::Known(n)) => {
                let n = *n;
                if n <= 1024 {
                    let elem = (**elem).clone();
                    for i in 0..n {
                        let mut sub = place.clone();
                        sub.projection.push(mir::PlaceElem::ConstantIndex {
                            offset: i as u64,
                            min_length: n as u64,
                            from_end: false,
                        });
                        self.emit_drop_glue(&sub, &elem, depth + 1);
                    }
                }
            }
            _ => {}
        }
    }

    /// Lower a MIR `Drop` terminator: run the dropped value's
    /// glue (see [`Self::emit_drop_glue`]), then take the
    /// panic-aware tail — a destructor that panicked enters the
    /// terminator's own unwind cleanup when it has one — and jump
    /// to the normal target.
    pub(super) fn lower_drop(
        &mut self,
        place: &mir::Place,
        target: mir::BasicBlock,
        cleanup: Option<mir::BasicBlock>,
    ) -> Result<(), JitError> {
        // The place must still resolve, in frame or in memory —
        // the check the no-op lowering always performed.
        self.classify_place(place)?;
        if let Ok(ty) = self.place_ty(place) {
            self.emit_drop_glue(place, &ty, 0);
        }
        self.begin_panic_aware_tail(cleanup.map(|b| b.index() as u32));
        let id = self.cur_id;
        self.seal_and_continue(IrTerminator::Jump(target.index() as u32), id);
        Ok(())
    }
}
