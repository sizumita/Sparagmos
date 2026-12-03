//! Frame locals in the guest stack region (migration M1-3,
//! issue #1162): a frame's locals live in the stack bytes at
//! `Frame::stack_base`, laid out by the body's slot layout,
//! and every local read or write goes through the codec over
//! those addresses. This module is that boundary.
//!
//! - A local whose (type, value) pair has a byte image is
//!   stored by the codec at its slot address and read back
//!   by a lenient codec load: an uninitialised leaf decodes
//!   as `Value::Uninit`, the per-field uninit semantics the
//!   legacy local store had.
//! - A local with no byte image — the model forms the
//!   builtin boundary serves (a `Vec`'s element form, sparse
//!   and repeated forms, closures, coroutines, dyn
//!   references) and the host handles (format arguments and
//!   counts, formatters, builders, va lists, panic
//!   payloads) — lives in the interpreter's handle table
//!   (`Interpreter::local_handles`) keyed by (frame, local);
//!   its slot span is marked initialised and its bytes are
//!   never decoded.
//! - A local in a body with no slot layout, a `Vec` local
//!   (which deliberately has no slot: its positions are
//!   denominated in the buffer domain, see
//!   `vec_buffer_address`), and a zero-sized local always
//!   take the handle table.
//!
//! Pointer values are denominated to their real addresses
//! before the codec sees them, so a local read back from
//! the stack holds the canonical address form M1-2
//! established. A popped frame's bytes stay in the region
//! until a later frame's extent overwrites them: reads
//! through a dead frame's pointers observe them, as they
//! would natively.

use super::codec::Codec;
use super::guestmem::InitSpan;
use super::*;
use crate::error::{InterpError, InterpResult};
use crate::ir::Ty;
use crate::value::{RefTarget, Value};

/// Whether a type is a sequence's own type: an array, a
/// slice, a string slice, or the modelled `Vec` / `String`
/// aggregates. Stored references into sequence storage are
/// extended with sub-slice steps by the slice machinery, so
/// they keep their spelled form (see `denominate_value`).
fn sequence_root_ty(ty: &Ty) -> bool {
    match ty {
        Ty::Array(..) | Ty::Slice(_) | Ty::Str => true,
        Ty::Adt(name) => {
            let base = name.split('<').next().unwrap_or(name.as_str());
            matches!(
                base,
                "std::vec::Vec"
                    | "alloc::vec::Vec"
                    | "std::string::String"
                    | "alloc::string::String"
            )
        }
        _ => false,
    }
}

/// Whether any address word of `value` — a pointer's
/// target address, or an integer holding such an address —
/// names a byte of `[lo, hi)`. Aggregates are scanned two
/// levels down, which covers the shapes the conversion
/// materialises (a bare pointer, a fat pointer, a tuple or
/// enum carrying one).
/// Whether any address word of `value` names a byte of a
/// live frame's slot area: the value then carries a stack
/// address (a pointer, or an integer a pointer was
/// materialised as), and its byte image in a stack slot
/// would put the address's own bytes where stack-address
/// resolution and past-end traffic read through addresses.
fn value_words_in_frames(
    value: &Value,
    interp: &Interpreter,
    depth: u32,
) -> bool {
    match value {
        Value::Ref(RefTarget::Address(addr)) => {
            interp.frame_id_at_address(*addr).is_some()
        }
        Value::FatRef { base, .. } => {
            value_words_in_frames(base, interp, depth + 1)
        }
        Value::Uint(v) => interp.frame_id_at_address(*v as u64).is_some(),
        Value::Int(v) => interp.frame_id_at_address(*v as u64).is_some(),
        Value::Tuple(items) if depth < 2 => items
            .iter()
            .any(|item| value_words_in_frames(item, interp, depth + 1)),
        Value::Enum { fields, .. } if depth < 2 => fields
            .iter()
            .any(|field| value_words_in_frames(field, interp, depth + 1)),
        _ => false,
    }
}

fn value_words_hit(value: &Value, lo: u64, hi: u64, depth: u32) -> bool {
    let word_hit = |w: u64| w >= lo && w < hi;
    match value {
        Value::Ref(RefTarget::Address(addr)) => word_hit(*addr),
        Value::FatRef { base, .. } => value_words_hit(base, lo, hi, depth + 1),
        Value::Uint(v) => word_hit(*v as u64),
        Value::Int(v) => word_hit(*v as u64),
        Value::Tuple(items) if depth < 2 => items
            .iter()
            .any(|item| value_words_hit(item, lo, hi, depth + 1)),
        Value::Enum { fields, .. } if depth < 2 => fields
            .iter()
            .any(|field| value_words_hit(field, lo, hi, depth + 1)),
        _ => false,
    }
}


impl<'a> Interpreter<'a> {
    /// The frame's stack base: the push-time cached base,
    /// else the frame-base registry's, registering the frame
    /// on demand (a frame no push registered — the
    /// test-constructed shape). `None` only when no region
    /// can be carved, which the substrate's reservation
    /// failure would already have reported.
    pub(crate) fn frame_stack_base(&self, frame: &Frame) -> Option<u64> {
        if frame.stack_base != 0 {
            return Some(frame.stack_base);
        }
        if let Some((_, base)) = self.frame_info.borrow().get(&frame.id) {
            return Some(*base);
        }
        Some(self.register_frame_base(&[], frame.id, &frame.func))
    }

    /// The frame's slot layout: the push-time cache, else
    /// the per-body cache.
    fn frame_layout(&self, frame: &Frame) -> Option<std::rc::Rc<SlotLayout>> {
        match &frame.layout_cache {
            Some(layout) => Some(layout.clone()),
            None => self.slot_layout(&frame.func),
        }
    }

    /// The stack address of `local`'s slot in `frame`, when
    /// the body has a slot layout and the local has a slot
    /// in it.
    pub(crate) fn local_slot_addr(&self, frame: &Frame, local: usize) -> Option<u64> {
        let layout = self.frame_layout(frame)?;
        let slot = layout.slots.get(local).copied().flatten()?;
        self.frame_stack_base(frame)?.checked_add(slot)
    }

    /// The (base, extent) of the frame's whole slot area:
    /// the span one past the frame's last slot byte is where
    /// the native return address would sit.
    pub(crate) fn frame_slot_area(&self, frame: &Frame) -> Option<(u64, u64)> {
        let layout = self.frame_layout(frame)?;
        Some((self.frame_stack_base(frame)?, layout.extent))
    }

    /// The declared type and byte size of `local` in
    /// `frame`, read from the body's slot layout, which
    /// derives it once alongside the slots (by the same
    /// fallback chain: the type walk's size, then a recorded
    /// element size for arrays, then the conversion-recorded
    /// sizes — skipped for `Vec` locals, whose recorded
    /// sizes denominate their buffer). Every caller pairs
    /// the declaration with the local's slot address, which
    /// exists only under the same layout, so a body with no
    /// layout answers `None` here exactly where those
    /// callers already take their no-slot path; a local the
    /// layout prices always carries its declaration, since
    /// an underivable size is what keeps a local slotless.
    fn local_decl(&self, frame: &Frame, local: usize) -> Option<(Ty, u64)> {
        self.frame_layout(frame)?
            .decls
            .get(local)
            .and_then(|d| d.as_ref())
            .map(|d| (d.ty.clone(), d.size))
    }

    /// The frame's layout resolved once for an access: the
    /// local's (slot address, declared type, declared size,
    /// slot-shared flag), borrowed from the layout. `None`
    /// when the local has no slot or its declaration is
    /// underivable (the two coincide: an underivable size is
    /// what keeps a local slotless).
    fn local_slot_decl<'l>(
        &self,
        layout: &'l SlotLayout,
        frame: &Frame,
        local: usize,
    ) -> Option<(u64, &'l LocalDecl, bool)> {
        let off = layout.slots.get(local).copied().flatten()?;
        let decl = layout.decls.get(local).and_then(|d| d.as_ref())?;
        let addr = self.frame_stack_base(frame)?.checked_add(off)?;
        let shared = layout.shared.get(local).copied().unwrap_or(true);
        Some((addr, decl, shared))
    }

    /// Read local `local` of `frame`: from the handle table
    /// when the local lives there, else decoded from its
    /// stack slot by the lenient codec. A local never
    /// written reads as `Value::Uninit`; a local index the
    /// body does not declare is the unknown-local error the
    /// legacy store raised.
    pub(crate) fn load_local(&self, frame: &Frame, local: usize) -> InterpResult<Value> {
        if let Some(value) = self.local_handles.borrow().get(&(frame.id, local)) {
            return Ok(value.clone());
        }
        let Some(layout) = self.frame_layout(frame) else {
            // A body with no slot layout: no local has a
            // slot, so a declared local was only ever written
            // to the handle table (consulted above) and an
            // undeclared one is the unknown-local error.
            let count = self
                .program()
                .get(&frame.func)
                .map(|body| body.local_tys.len())
                .unwrap_or(0);
            if local >= count {
                return Err(InterpError::UnknownLocal {
                    func: frame.func.clone(),
                    local,
                });
            }
            return Ok(Value::Uninit);
        };
        if local >= layout.decls.len() {
            return Err(InterpError::UnknownLocal {
                func: frame.func.clone(),
                local,
            });
        }
        let Some((addr, decl, _)) = self.local_slot_decl(&layout, frame, local) else {
            return Ok(Value::Uninit);
        };
        let (ty, size) = (&decl.ty, decl.size);
        if size == 0 {
            return Ok(Value::Uninit);
        }
        let mem = self.memory.borrow();
        match ty {
            // A plain scalar's span state and bytes come
            // from one memory lookup (`read_span`): a fully
            // initialised scalar's image is its word, which
            // the codec's scalar arm decodes the same way
            // (an unsigned word, a sign-extended signed
            // word, a nonzero byte for a boolean).
            Ty::Uint(_) | Ty::Int(_) | Ty::Bool if size <= 16 => {
                let mut buf = [0u8; 16];
                match mem.read_span(addr, &mut buf[..size as usize])? {
                    Some(InitSpan::AllUninit) | None => Ok(Value::Uninit),
                    Some(InitSpan::AllInit) => Ok(match ty {
                        Ty::Uint(_) => Value::Uint(u128::from_le_bytes(buf)),
                        Ty::Int(_) => {
                            let raw = u128::from_le_bytes(buf);
                            let shift = 128 - size * 8;
                            Value::Int(((raw << shift) as i128) >> shift)
                        }
                        _ => Value::Bool(buf[0] != 0),
                    }),
                    Some(InitSpan::Mixed) => {
                        Codec::lenient(self.program()).load(&mem, addr, ty)
                    }
                }
            }
            // A tuple of plain scalars (the checked-
            // arithmetic temporary shape) whose span is
            // fully initialised decodes elementwise from
            // one span read, at the element offsets the
            // layout derived once — the codec's tuple arm
            // decodes the same elements from the same
            // offsets. Any other span state takes the
            // general path below, exactly as before.
            Ty::Tuple(ts)
                if size <= 128
                    && decl.tuple_elems.is_some()
                    && ts
                        .iter()
                        .all(|t| matches!(t, Ty::Uint(_) | Ty::Int(_) | Ty::Bool)) =>
            {
                let elems = &**decl.tuple_elems.as_ref().expect("tuple decl");
                let mut buf = [0u8; 128];
                match mem.read_span(addr, &mut buf[..size as usize])? {
                    Some(InitSpan::AllUninit) | None => Ok(Value::Uninit),
                    Some(InitSpan::AllInit) => Ok(Value::Tuple(
                        ts.iter()
                            .zip(elems.iter())
                            .map(|(t, &(off, esz))| {
                                let b = &buf[off as usize..(off + esz) as usize];
                                let mut word = [0u8; 16];
                                word[..b.len()].copy_from_slice(b);
                                match t {
                                    Ty::Uint(_) => {
                                        Value::Uint(u128::from_le_bytes(word))
                                    }
                                    Ty::Int(_) => {
                                        let raw = u128::from_le_bytes(word);
                                        let shift = 128 - esz * 8;
                                        Value::Int(((raw << shift) as i128) >> shift)
                                    }
                                    _ => Value::Bool(b[0] != 0),
                                }
                            })
                            .collect(),
                    )),
                    Some(InitSpan::Mixed) => {
                        Codec::lenient(self.program()).load(&mem, addr, ty)
                    }
                }
            }
            _ => match mem.init_span(addr, size) {
                Some(InitSpan::AllUninit) | None => Ok(Value::Uninit),
                Some(_) => Codec::lenient(self.program()).load(&mem, addr, ty),
            },
        }
    }

    /// Promote a handle-held local into its stack slot:
    /// its address is being denominated as a pointer, and
    /// reads through that pointer read the slot's bytes, so
    /// a value that lives only in the handle table must
    /// take up residence in the slot first. The store goes
    /// through the ordinary path: a value that still cannot
    /// be byte-stored (a model form, or a slot a live sharer
    /// owns) simply stays in the table, and the address
    /// keeps naming the token word the table's mark left.
    pub(crate) fn promote_local_to_slot(
        &self,
        frames: &[Frame],
        frame_id: u64,
        local: usize,
    ) {
        let key = (frame_id, local);
        let taken = self.local_handles.borrow_mut().remove(&key);
        let Some(value) = taken else {
            return;
        };
        match frames.iter().find(|f| f.id == frame_id) {
            Some(frame) => {
                let _ = self.store_local(frames, frame, local, value);
            }
            None => {
                self.local_handles.borrow_mut().insert(key, value);
            }
        }
    }

    /// `load_local` for the address model's Option-shaped
    /// questions: any failure (an undeclared local, a decode
    /// the byte image cannot answer) reads as no value,
    /// where the legacy store answered from its tree.
    pub(crate) fn local_value_opt(&self, frame: &Frame, local: usize) -> Option<Value> {
        self.load_local(frame, local).ok()
    }

    /// The (slot address, declared size) of `local` in
    /// `frame`, read from the layout's declaration without
    /// cloning the declared type: the span the slot-sharing
    /// questions below ask about. `None` exactly where the
    /// slot address or the declaration is missing — the two
    /// coincide (see `local_decl`).
    fn local_slot_span(&self, frame: &Frame, local: usize) -> Option<(u64, u64)> {
        let layout = self.frame_layout(frame)?;
        let (addr, decl, _) = self.local_slot_decl(&layout, frame, local)?;
        Some((addr, decl.size))
    }

    /// Whether the local currently holds a value (was
    /// written and not since cleared): the question the
    /// slot-sharing disambiguation asks of the locals that
    /// share one slot address. Handle-held locals answer
    /// from the table; slotted locals from the init map of
    /// their span — a span a slot-sharer wrote reads as
    /// held, the ambiguity native stack colouring has too.
    pub(crate) fn local_holds_value(&self, frame: &Frame, local: usize) -> bool {
        if self.local_handles.borrow().contains_key(&(frame.id, local)) {
            return true;
        }
        let Some((addr, size)) = self.local_slot_span(frame, local) else {
            return false;
        };
        if let Some(owner) = self
            .local_slot_owners
            .borrow()
            .get(&(frame.id, addr))
        {
            return *owner == local;
        }
        if size == 0 {
            return false;
        }
        !matches!(
            self.memory.borrow().init_span(addr, size),
            Some(InitSpan::AllUninit) | None
        )
    }

    /// Write `value` to local `local` of `frame`: through
    /// the codec at the local's slot address when the
    /// (type, value) pair has a byte image, else into the
    /// handle table. Writing `Value::Uninit` clears the
    /// local in both stores.
    pub(crate) fn store_local(
        &self,
        frames: &[Frame],
        frame: &Frame,
        local: usize,
        value: Value,
    ) -> InterpResult<()> {
        let key = (frame.id, local);
        // The local's slot address, declared type and size,
        // and whether its slot is shared, resolved once from
        // the frame's layout: every branch below asks the
        // same questions. The slot ownership bookkeeping is
        // consulted only for shared slots — an unshared
        // slot's only possible owner is this local itself, so
        // the checks below are vacuous there and no ownership
        // entry is ever recorded for one (the ownership
        // readers answer from the init map instead, which
        // tells an unshared slot's state exactly).
        let layout = self.frame_layout(frame);
        let slot: Option<(u64, &LocalDecl, bool)> = layout
            .as_ref()
            .and_then(|layout| self.local_slot_decl(layout, frame, local));
        let slot4: Option<(u64, &Ty, u64, bool)> =
            slot.map(|(addr, decl, shared)| (addr, &decl.ty, decl.size, shared));
        // Under the MIR-std configuration a stored vector
        // value takes the real aggregate form: the std
        // bodies that execute read a `Vec` local's fields
        // structurally (the buffer pointer in the `RawVec`,
        // the length beside it), and a modelled form's
        // fields are its elements, which a structural walk
        // mistakes for the bookkeeping fields. The builtin
        // consumers of the default configuration read every
        // form, so the conversion is gated on the
        // configuration that runs the real bodies.
        let value = if self.program.mir_std {
            // The declared type: the slot layout's when the
            // local has a slot, else the body declaration's
            // (a slotless local's declaration is underivable
            // for the layout, but the converted body still
            // names every local's type).
            let decl_ty = slot4.map(|(_, ty, _, _)| ty).or_else(|| {
                self.program()
                    .get(&frame.func)
                    .and_then(|body| {
                        body.local_ty(crate::ir::Local(local))
                    })
            });
            match decl_ty {
                Some(Ty::Adt(name))
                    if matches!(
                        name.as_str(),
                        "std::vec::Vec" | "alloc::vec::Vec"
                    ) =>
                {
                    match self.vec_modelled_to_real_form(&value) {
                        Some(converted) => {
                            converted
                        }
                        None => value,
                    }
                }
                _ => value,
            }
        } else {
            value
        };
        if matches!(value, Value::Uninit) {
            self.local_handles.borrow_mut().remove(&key);
            if let Some((addr, _, size, shared)) = slot4 {
                // The clear uninits this local's own bytes
                // only: where a sharing neighbour owns the
                // slot, the bytes are the neighbour's value,
                // and clearing this local must not reach
                // them (the legacy store cleared a per-local
                // entry; the shared span is not this local's
                // to uninit).
                let owner = if shared {
                    self.local_slot_owners
                        .borrow()
                        .get(&(frame.id, addr))
                        .copied()
                } else {
                    None
                };
                if size > 0 && (owner.is_none() || owner == Some(local)) {
                    self.memory.borrow_mut().mark_uninit(addr, size)?;
                }
                if owner == Some(local) {
                    self.local_slot_owners
                        .borrow_mut()
                        .remove(&(frame.id, addr));
                }
            }
            return Ok(());
        }
        let mut stored = false;
        let mut blocked = false;
        // A value carrying a word that names a byte of the
        // very slot it would be stored into keeps its value
        // in the handle table. The shape is a stack pointer
        // (or the integer a pointer was materialised as)
        // whose pointee is the slot the colouring gave it —
        // a pointer displaced past a neighbouring local's
        // end, whose past-end bytes are that slot: writing
        // the pointer word there would overwrite its own
        // pointee before the pending dereference reads it.
        // The handle value dereferences through the same
        // address, so nothing else changes.
        // Fast path for a plain scalar whose declared type
        // is that same scalar: the value carries no pointer
        // leaf to denominate (an integer leaf is the one
        // word the scans below would check, and it is
        // checked here), its byte image is the word itself,
        // and the codec's scalar arm would write exactly
        // these bytes -- the general path below is the same
        // store with the aggregate machinery around it.
        if let Some((addr, ty, size, shared)) = slot4 {
            if size > 0 {
                let word = match (ty, &value) {
                    (Ty::Uint(_), Value::Uint(v)) => Some(*v),
                    (Ty::Int(_), Value::Int(v)) => Some(*v as u128),
                    (Ty::Bool, Value::Bool(b)) => Some(u128::from(*b)),
                    _ => None,
                };
                if let Some(word) = word {
                    let word64 = word as u64;
                    let hit = matches!(value, Value::Uint(_) | Value::Int(_))
                        && ((word64 >= addr && word64 < addr + size)
                            || self.frame_id_at_address(word64).is_some());
                    if !hit {
                        let blocked = shared
                            && match self
                                .local_slot_owners
                                .borrow()
                                .get(&(frame.id, addr))
                            {
                                Some(&owner) if owner != local => {
                                    self.local_lives_in_slot(frame, owner)
                                }
                                _ => false,
                            };
                        if !blocked {
                            let bytes = word.to_le_bytes();
                            self.local_handles.borrow_mut().remove(&key);
                            self.memory.borrow_mut().write_bytes(
                                addr,
                                &bytes[..size as usize],
                            )?;
                            if shared {
                                self.local_slot_owners
                                    .borrow_mut()
                                    .insert((frame.id, addr), local);
                            }
                            return Ok(());
                        }
                    }
                }
            }
        }
        // Fast path for a tuple of plain scalars (the
        // checked-arithmetic temporary shape, (value,
        // overflow)): the codec's tuple arm writes each
        // element's scalar bytes at the element's offset,
        // so with the offsets derived once in the layout
        // the store is those same writes without the
        // denominate / encodable / layout walks around
        // them. The self-hit and slot-ownership questions
        // are the general path's, asked the same way; a
        // shape this path declines falls through to it.
        if let (Some((addr, decl, shared)), Some((_, _, size, _))) = (slot, slot4) {
            if size > 0 {
                if let (Ty::Tuple(ts), Value::Tuple(items), Some(elems)) =
                    (&decl.ty, &value, &decl.tuple_elems)
                {
                    let scalars = items.len() == ts.len()
                        && elems.len() == ts.len()
                        && items.iter().zip(ts.iter()).all(|(item, t)| {
                            matches!(
                                (item, t),
                                (Value::Uint(_), Ty::Uint(_))
                                    | (Value::Int(_), Ty::Int(_))
                                    | (Value::Bool(_), Ty::Bool)
                            )
                        });
                    if scalars {
                        let hit = value_words_hit(&value, addr, addr + size, 0)
                            || value_words_in_frames(&value, self, 0);
                        if !hit {
                            let blocked = shared
                                && match self
                                    .local_slot_owners
                                    .borrow()
                                    .get(&(frame.id, addr))
                                {
                                    Some(&owner) if owner != local => {
                                        self.local_lives_in_slot(frame, owner)
                                    }
                                    _ => false,
                                };
                            if blocked {
                                // The general path's outcome
                                // for this shape is already
                                // determined: denomination is
                                // the identity on scalar leaves
                                // and the pair is encodable, so
                                // it would compute the same
                                // `blocked`, keep the value in
                                // the handle table, and — the
                                // slot's recorded owner being
                                // the sharer, or none — release
                                // no ownership and mark no
                                // token.
                                self.local_handles.borrow_mut().insert(key, value);
                                return Ok(());
                            }
                            {
                                self.local_handles.borrow_mut().remove(&key);
                                {
                                    let mut mem = self.memory.borrow_mut();
                                    for (item, &(off, esz)) in
                                        items.iter().zip(elems.iter())
                                    {
                                        let word = match item {
                                            Value::Uint(v) => *v,
                                            Value::Int(v) => *v as u128,
                                            Value::Bool(b) => u128::from(*b),
                                            _ => unreachable!("scalar shape checked"),
                                        };
                                        let bytes = word.to_le_bytes();
                                        mem.write_bytes(
                                            addr + off,
                                            &bytes[..esz as usize],
                                        )?;
                                    }
                                }
                                if shared {
                                    self.local_slot_owners
                                        .borrow_mut()
                                        .insert((frame.id, addr), local);
                                }
                                return Ok(());
                            }
                        }
                    }
                }
            }
        }
        let self_hit = match slot4 {
            Some((addr, _, size, _)) if size > 0 => {
                value_words_hit(&value, addr, addr + size, 0)
            }
            _ => false,
        } || value_words_in_frames(&value, self, 0);
        // The value the byte-image attempt below denominates:
        // at a thin-pointer position, an aggregate whose only
        // pointer leaf is its payload (a `NonNull` chain and
        // its kin) denotes that payload — the two spellings
        // share the one word the slot holds. The shape arises
        // where a callee declares the bare pointer and the
        // caller holds the wrapper: a call through a function
        // pointer is the canonical case (the `fmt` argument's
        // formatter is a `fn(&T, _)` reached with the
        // argument's `NonNull<()>`), which no conversion can
        // see across. Denominating the aggregate itself would
        // refuse (its spelled leaves block aggregate
        // denomination by design), so the payload is picked
        // here and denominated at the root instead; the
        // handle-table fallback below keeps the value as
        // written whenever this candidate does not store.
        let store_value = match slot4 {
            Some((_, ty, size, _))
                if size > 0
                    && matches!(
                        ty,
                        Ty::Ref(pointee)
                            if !matches!(
                                &**pointee,
                                Ty::Slice(_) | Ty::Str | Ty::Dynamic(_)
                            )
                    ) =>
            {
                aggregate_payload_pointer(&value).unwrap_or_else(|| value.clone())
            }
            _ => value.clone(),
        };
        if let Some(denominated) = (!self_hit)
            .then(|| {
                self.denominate_value(frames, &store_value, Some((frame.id, local)))
            })
            .flatten()
        {
            if let Some((addr, ty, size, shared)) = slot4 {
                if size > 0 && Codec::new(self.program()).encodable(ty, &denominated) {
                    // Slot colouring shares this slot with
                    // other locals; when one of them currently
                    // lives in the slot's bytes, writing ours
                    // over it would destroy its value (the
                    // colouring's disjointness judgement was
                    // made when slots were addresses only and
                    // a wrong overlap cost pointer equality,
                    // not values). Keep this value in the
                    // handle table instead: reads consult the
                    // table first, so the local behaves the
                    // same, and the neighbour keeps its bytes.
                    blocked = shared
                        && match self
                            .local_slot_owners
                            .borrow()
                            .get(&(frame.id, addr))
                        {
                            Some(&owner) if owner != local => {
                                self.local_lives_in_slot(frame, owner)
                            }
                            _ => false,
                        };
                    if !blocked {
                        self.local_handles.borrow_mut().remove(&key);
                        Codec::new(self.program()).store(
                            &mut self.memory.borrow_mut(),
                            addr,
                            ty,
                            &denominated,
                        )?;
                        if shared {
                            self.local_slot_owners
                                .borrow_mut()
                                .insert((frame.id, addr), local);
                        }
                        stored = true;
                    }
                }
            }
        }
        if !stored {
            self.local_handles.borrow_mut().insert(key, value);
            // A handle-held value no longer occupies its
            // slot's bytes: release the ownership so a
            // sharing neighbour may take the slot over.
            if let Some((addr, _, _, shared)) = slot4 {
                if shared {
                    let mut owners = self.local_slot_owners.borrow_mut();
                    if owners.get(&(frame.id, addr)) == Some(&local) {
                        owners.remove(&(frame.id, addr));
                    }
                }
            }
            if !blocked {
                self.mark_local_token(frame, local);
            }
        }
        Ok(())
    }

    /// Load a local, mutate it in place, and store it back:
    /// the shape the legacy store's in-place slot mutations
    /// (projected clears, discriminant writes, in-place
    /// modifies) take now that a local's value is transient
    /// between its stack bytes and the handle table.
    pub(crate) fn modify_local<R>(
        &self,
        frames: &[Frame],
        frame: &Frame,
        local: usize,
        f: impl FnOnce(&mut Value) -> InterpResult<R>,
    ) -> InterpResult<R> {
        let mut value = self.load_local(frame, local)?;
        let out = f(&mut value)?;
        self.store_local(frames, frame, local, value)?;
        Ok(out)
    }

    /// Mark a handle-held local's slot span initialised: the
    /// bytes there are a token the guest may observe but the
    /// interpreter never decodes (loads consult the handle
    /// table first).
    fn mark_local_token(&self, frame: &Frame, local: usize) {
        if let (Some(addr), Some((_, size))) = (
            self.local_slot_addr(frame, local),
            self.local_decl(frame, local),
        ) {
            if size > 0 {
                // The span may be a live neighbour's value
                // (a shared slot): marking it would invent
                // initialised bytes inside that value.
                let owned_by_live_other = match self
                    .local_slot_owners
                    .borrow()
                    .get(&(frame.id, addr))
                {
                    Some(&owner) if owner != local => {
                        self.local_lives_in_slot(frame, owner)
                    }
                    _ => false,
                };
                if !owned_by_live_other {
                    self.memory.borrow_mut().mark_init(addr, size);
                }
            }
        }
    }

    /// Whether local `local`'s current value lives in its
    /// stack slot's bytes (as opposed to the handle table):
    /// it is not handle-held and its span is not wholly
    /// uninitialised.
    fn local_lives_in_slot(&self, frame: &Frame, local: usize) -> bool {
        if self.local_handles.borrow().contains_key(&(frame.id, local)) {
            return false;
        }
        let Some((addr, size)) = self.local_slot_span(frame, local) else {
            return false;
        };
        if let Some(owner) = self
            .local_slot_owners
            .borrow()
            .get(&(frame.id, addr))
        {
            return *owner == local;
        }
        if size == 0 {
            return false;
        }
        !matches!(
            self.memory.borrow().init_span(addr, size),
            Some(InitSpan::AllUninit) | None
        )
    }

    /// Rewrite a value's pointer leaves to their real
    /// addresses — the canonical form a stack read produces.
    /// `None` when some leaf has no derivable address or the
    /// value's form carries identity bytes cannot hold; the
    /// caller then keeps the value in the handle table.
    pub(crate) fn denominate_value(
        &self,
        frames: &[Frame],
        value: &Value,
        holder: Option<(u64, usize)>,
    ) -> Option<Value> {
        self.denominate_at(frames, value, holder, true)
    }

    fn denominate_at(
        &self,
        frames: &[Frame],
        value: &Value,
        holder: Option<(u64, usize)>,
        root: bool,
    ) -> Option<Value> {
        match value {
            Value::Ref(RefTarget::Address(_)) | Value::Ref(RefTarget::Null) => {
                Some(value.clone())
            }
            Value::Ref(target) => {
                // A spelled pointer leaf inside an aggregate
                // blocks the whole value's denomination:
                // consumers that walk aggregates match the
                // spelled target forms (drop glue follows a
                // box's field 0 only as a spelled allocation
                // reference), and rewriting the leaf to an
                // address silently changes what those
                // consumers see. The aggregate then stays in
                // the handle table with its spelled leaves.
                // A value that IS a pointer still denominates
                // under the root rules below, and a leaf
                // already in address form passes at any depth.
                if !root {
                    return None;
                }
                // A target with a projection is a position
                // inside storage, not a storage root: the
                // machinery that consumes stored references
                // extends such targets with further projection
                // steps (a sub-slice window over a fat base, an
                // element step over a buffer pointer), which
                // an address cannot carry. Position targets
                // keep their spelled form and resolve through
                // the spelled walk, as the legacy store's did;
                // only roots denominate in this increment.
                let projection: &[RefProj] = match target {
                    RefTarget::Place { projection, .. }
                    | RefTarget::Static { projection, .. }
                    | RefTarget::Alloc { projection, .. }
                    | RefTarget::Value(_, projection) => projection,
                    RefTarget::Address(_) | RefTarget::Null => &[],
                };
                if !projection.is_empty() {
                    return None;
                }
                // A reference to a thread-local's storage
                // keeps its spelled form: the storage lives
                // under a per-thread key, while the static's
                // address registers under the static's own
                // name — an address cannot name one thread's
                // storage in this increment.
                if let RefTarget::Static { name, .. } = target {
                    if name.starts_with("\u{1}tls\u{1}") {
                        return None;
                    }
                }
                // A root reference to a sequence's storage
                // keeps its spelled form for the same reason:
                // the slice machinery extends a stored
                // receiver with a sub-slice step when a range
                // index windows it (an array or vector
                // receiver of `IndexMut::index_mut`), and an
                // address cannot carry the step.
                let root_is_sequence = match target {
                    RefTarget::Place {
                        frame: fid,
                        local,
                        ..
                    } => frames
                        .iter()
                        .find(|f| f.id == *fid)
                        .and_then(|f| self.program().get(&f.func))
                        .and_then(|body| {
                            body.local_ty(crate::ir::Local(*local))
                        })
                        .is_some_and(|ty| sequence_root_ty(ty)),
                    RefTarget::Alloc { id, .. } => self
                        .alloc_ty(*id)
                        .is_some_and(|ty| sequence_root_ty(&ty)),
                    RefTarget::Static { name, .. } => self
                        .program()
                        .static_tys
                        .get(name)
                        .is_some_and(|ty| sequence_root_ty(ty)),
                    RefTarget::Value(base, _) => matches!(
                        &**base,
                        Value::Tuple(_)
                            | Value::SparseVec { .. }
                            | Value::Bytes(_)
                            | Value::Str(_)
                    ),
                    RefTarget::Address(_) | RefTarget::Null => false,
                };
                if root_is_sequence {
                    return None;
                }
                // A place root denominates only when the
                // local's value actually lives in its slot's
                // bytes. A handle-held local's slot holds a
                // token (or a slot-sharer's value), so an
                // address formed from it would read another
                // local's bytes on dereference — the shape
                // format-argument capture hits when the
                // captured temporary lost its slot to a
                // neighbour the colouring judged dead. The
                // spelled form resolves through the handle
                // table and stays correct.
                if let RefTarget::Place { .. } = target {
                    // A place root keeps its spelled form.
                    // An address formed from the local's slot
                    // resolves back through the slot-sharing
                    // disambiguation, whose pick among the
                    // sharers depends on which of them hold
                    // values at dereference time — a set that
                    // keeps changing as the frame runs (the
                    // captured-key reference of a hash-table
                    // lookup is the shape that breaks: stored
                    // while its target was the slot's only
                    // holder, read after a neighbour took a
                    // share). The spelled form names the local
                    // itself and dereferences through the
                    // frame's own load, which is always the
                    // right storage. Heap and static roots
                    // denominate below: their resolutions are
                    // exact (one allocation, one named
                    // storage), with no sharers to mis-pick.
                    return None;
                }
                if let RefTarget::Static { .. } = target {
                    // A static root keeps its spelled form.
                    // A static's storage is its entry in the
                    // statics store (its memory mirror is a
                    // byte image other readers consult, and
                    // distinct statics' addresses are not
                    // guaranteed disjoint in this increment),
                    // so a dereference must reach the store
                    // through the static's name, exactly as
                    // the legacy locals' spelling did. The
                    // storage moves into guest memory with
                    // the statics increment.
                    return None;
                }
                if let RefTarget::Alloc { .. } = target {
                    // An allocation root keeps its spelled
                    // form. The pointee still lives in the
                    // allocation store (the heap moves to
                    // guest memory in the next increment), and
                    // consumers that follow a stored pointer
                    // into its allocation — drop glue following
                    // a box's field 0 is the documented shape —
                    // match the spelled allocation reference.
                    // An address leaf would also change the
                    // form of every aggregate the pointer is
                    // later built into (a reconstructed box is
                    // exactly that), silently passing those
                    // consumers by. The spelled form resolves
                    // to the allocation exactly.
                    return None;
                }
                if let RefTarget::Value(..) = target {
                    // A reference to a constant value keeps
                    // its spelled form for the same reason in
                    // miniature: the value is its own storage,
                    // and the interned address an address
                    // rewrite would form denotes the value
                    // only through the intern table's reverse
                    // resolution, which the consumers of a
                    // stored key reference (a hash-table
                    // lookup's captured key) do not reproduce
                    // faithfully. The spelled form resolves
                    // to the value directly.
                    return None;
                }
                // Storage denomination prices through
                // `target_address` only. `pointer_address`'s
                // intern fallback — the reference value itself
                // interned in the const region — is an
                // address-observation device: an interned
                // address denotes the value, not the place's
                // storage, so a dereference through it yields
                // the reference itself. A target the walk
                // cannot price keeps its spelled form (the
                // caller then handle-holds the value), which
                // dereferences exactly as the legacy store's
                // spelling did.
                //
                // The priced address must also resolve back
                // to storage through `resolve_address` — the
                // dereference route every address-denominated
                // reference takes. A priced address with no
                // resolution (a sequence buffer's carve: its
                // contents live in the owning local's value
                // until the heap increment, and dereferences
                // reach them through the spelled place) keeps
                // its spelled form for the same reason.
                let word = self.target_address(frames, target, None)?;
                if word != 0 && self.resolve_address(frames, word).is_none() {
                    return None;
                }
                Some(if word == 0 {
                    Value::Ref(RefTarget::Null)
                } else {
                    Value::Ref(RefTarget::Address(word))
                })
            }
            Value::FatRef { base, len } => Some(Value::FatRef {
                base: Box::new(self.denominate_at(frames, base, holder, root)?),
                len: *len,
            }),
            Value::Tuple(items) => items
                .iter()
                .map(|item| self.denominate_at(frames, item, holder, false))
                .collect::<Option<Vec<_>>>()
                .map(Value::Tuple),
            Value::Enum { variant, fields } => {
                let fields = fields
                    .iter()
                    .map(|field| self.denominate_at(frames, field, holder, false))
                    .collect::<Option<Vec<_>>>()?;
                Some(Value::Enum {
                    variant: *variant,
                    fields,
                })
            }
            Value::Unit
            | Value::Bool(_)
            | Value::Int(_)
            | Value::Uint(_)
            | Value::Float(_)
            | Value::Float128(_)
            | Value::Str(_)
            | Value::Bytes(_)
            | Value::UnionBytes { .. } => Some(value.clone()),
            _ => None,
        }
    }

    /// The ids of frames `value` refers to by address: a
    /// pointer leaf naming an address inside a registered
    /// frame's slot area (its return-address word included)
    /// refers to that frame. The shape list mirrors the
    /// place-spelling walk in `referenced_below_frames`.
    pub(crate) fn collect_address_refs(
        &self,
        value: &Value,
        out: &mut sparagmos_mir::FastSet<u64>,
    ) {
        match value {
            Value::Ref(RefTarget::Address(addr)) => {
                if let Some(id) = self.frame_id_at_address(*addr) {
                    out.insert(id);
                }
            }
            Value::Ref(RefTarget::Value(inner, _)) => {
                self.collect_address_refs(inner, out)
            }
            Value::Tuple(items) | Value::SparseVec { elems: items, .. } => {
                for item in items {
                    self.collect_address_refs(item, out);
                }
            }
            Value::Enum { fields, .. } => {
                for field in fields {
                    self.collect_address_refs(field, out);
                }
            }
            Value::FatRef { base, .. } | Value::DynRef { base, .. } => {
                self.collect_address_refs(base, out)
            }
            Value::FmtArg { target, .. } => {
                self.collect_address_refs(target, out)
            }
            Value::Closure { env, .. } => {
                for item in env {
                    self.collect_address_refs(item, out);
                }
            }
            Value::ErasedBlock { relocs, .. } => {
                for (_, v) in relocs {
                    self.collect_address_refs(v, out);
                }
            }
            Value::FmtArguments(crate::value::FmtArguments::Template {
                args,
                ..
            }) => {
                for arg in args {
                    self.collect_address_refs(arg, out);
                }
            }
            Value::Coroutine {
                fields, saved, ..
            } => {
                for field in fields {
                    self.collect_address_refs(field, out);
                }
                for item in saved.iter().flatten() {
                    self.collect_address_refs(item, out);
                }
            }
            Value::Repeated {
                elem, overrides, ..
            } => {
                self.collect_address_refs(elem, out);
                for (_, v) in overrides {
                    self.collect_address_refs(v, out);
                }
            }
            _ => {}
        }
    }

    /// Whether `value` refers to frame `frame_id` by address
    /// (see [`Self::collect_address_refs`]): the address
    /// spelling of the reference the tail-call eligibility
    /// check and the parked-segment scan ask about, which a
    /// value read from a local now carries.
    pub(crate) fn value_addresses_frame(&self, value: &Value, frame_id: u64) -> bool {
        let mut set = sparagmos_mir::FastSet::default();
        self.collect_address_refs(value, &mut set);
        set.contains(&frame_id)
    }

    /// The frame whose registered stack footprint contains
    /// `addr`, if any: the slot area plus the return-address
    /// word past it (see `register_frame_base`).
    pub(crate) fn frame_id_at_address(&self, addr: u64) -> Option<u64> {
        if addr < self.stack_lo.get() {
            return None;
        }
        // Frame extents are disjoint, so the only entry
        // that can contain `addr` is the one with the
        // greatest base at or below it. (This was a linear
        // scan of every registered frame, called once per
        // integer leaf of every stored value: a frame
        // carrying a wide array local made each of its
        // stores quadratic in the live frame count.)
        let ranges = self.stack_ranges.borrow();
        let (base, (id, extent)) = ranges.range(..=addr).next_back()?;
        if addr < base + extent {
            Some(*id)
        } else {
            None
        }
    }

}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{IntTy, UintTy};

    fn program() -> Program {
        let mut program = Program::new();
        let body = Body::new(
            "guest::f",
            0,
            vec![
                Ty::Unit,
                Ty::Uint(UintTy::U64),
                Ty::Tuple(vec![Ty::Uint(UintTy::U8), Ty::Int(IntTy::I16)]),
                Ty::Adt("std::vec::Vec".to_string()),
            ],
            vec![],
        );
        program.add_function(body);
        program
    }

    fn frame() -> Frame {
        Frame {
            id: 1,
            func: "guest::f".to_string(),
            stack_base: 0,
            layout_cache: None,
            stack_bytes: 0,
            block: 0,
            stmt: 0,
            return_dest: None,
            return_block: None,
            unwind_payload: None,
            in_cleanup: false,
            call_once_env_drop: None,
            incoming_asm: None,
        }
    }

    #[test]
    fn locals_round_trip_through_stack_bytes() {
        let program = program();
        let interp = Interpreter::new(&program);
        let frames = vec![frame()];
        let frame = &frames[0];
        // Never written: `Uninit`, and not held.
        assert_eq!(interp.load_local(frame, 1).unwrap(), Value::Uninit);
        assert!(!interp.local_holds_value(frame, 1));
        // A scalar local encodes at its slot: the byte is in
        // guest memory at the slot address.
        interp
            .store_local(&frames, frame, 1, Value::Uint(0xAB))
            .unwrap();
        assert_eq!(interp.load_local(frame, 1).unwrap(), Value::Uint(0xAB));
        assert!(interp.local_holds_value(frame, 1));
        let addr = interp.local_slot_addr(frame, 1).expect("slot");
        let mut byte = [0u8; 1];
        interp
            .memory
            .borrow()
            .read_bytes(addr, &mut byte)
            .unwrap();
        assert_eq!(byte[0], 0xAB);
        // Clearing returns the local to uninitialised.
        interp
            .store_local(&frames, frame, 1, Value::Uninit)
            .unwrap();
        assert_eq!(interp.load_local(frame, 1).unwrap(), Value::Uninit);
        assert!(!interp.local_holds_value(frame, 1));
    }

    #[test]
    fn aggregate_local_keeps_per_field_uninit() {
        let program = program();
        let interp = Interpreter::new(&program);
        let frames = vec![frame()];
        let frame = &frames[0];
        let value = Value::Tuple(vec![Value::Uint(3), Value::Uninit]);
        interp.store_local(&frames, frame, 2, value.clone()).unwrap();
        assert_eq!(interp.load_local(frame, 2).unwrap(), value);
    }

    #[test]
    fn vec_local_lives_in_the_handle_table() {
        let program = program();
        let interp = Interpreter::new(&program);
        let frames = vec![frame()];
        let frame = &frames[0];
        // A `Vec` local has no slot (its positions denominate
        // in the buffer domain), and its element form is a
        // model form with no byte image either: both ways it
        // is handle-held, and reads return it exactly.
        assert!(interp.local_slot_addr(frame, 3).is_none());
        let value = Value::Enum {
            variant: 0,
            fields: vec![Value::Int(1), Value::Int(2)],
        };
        interp.store_local(&frames, frame, 3, value.clone()).unwrap();
        assert_eq!(interp.load_local(frame, 3).unwrap(), value);
        assert!(interp.local_holds_value(frame, 3));
    }

    #[test]
    fn unknown_local_is_the_legacy_error() {
        let program = program();
        let interp = Interpreter::new(&program);
        let frames = vec![frame()];
        assert!(matches!(
            interp.load_local(&frames[0], 9),
            Err(InterpError::UnknownLocal { local: 9, .. })
        ));
    }
}
