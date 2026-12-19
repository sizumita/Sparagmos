//! Pointer identity and distance for the pointer builtins.



use crate::error::InterpResult;
use crate::interp::{
    Frame, Interpreter, Resolved,
};
use crate::ir::Ty;
use crate::value::{RefProj, RefTarget, Value};

use super::*;

impl<'a> Interpreter<'a> {
    /// The signed distance, in elements of the pointee type the
    /// generic arguments name, between two resolved pointer
    /// targets, when both denote positions in the same place,
    /// static or allocation. Positions are compared through their
    /// projections: the interpreter's offset machinery leaves an
    /// element-aligned position as a trailing `Index` step, or —
    /// when the position cannot be resolved structurally — as a
    /// trailing byte displacement, so a trailing step of either
    /// shape is read back as the position's element index.
    /// A projection whose only position step is a trailing field
    /// step is ambiguous -- the field step can be an element
    /// position in a tuple-like base or the last step of the path
    /// to a sequence the field holds (whose base the projection
    /// then denotes) -- so both readings are offered and the one
    /// the two targets share decides. `None` when the two targets
    /// share no reading (their distance is then meaningless in
    /// the guest too).
/// A structural fingerprint of a value (an FNV-1a walk over
/// its shape and scalar leaves), used only as an identity key
/// for pointer-distance purposes: two pointers whose base
/// values share a fingerprint are treated as pointing into the
/// same allocation.
fn value_fingerprint(value: &Value) -> u64 {
    fn mix(h: &mut u64, x: u64) {
        *h ^= x;
        *h = h.wrapping_mul(0x100_0000_01b3);
    }
    fn walk(h: &mut u64, value: &Value) {
        match value {
            Value::Unit => mix(h, 1),
            Value::Bool(b) => {
                mix(h, 2);
                mix(h, *b as u64);
            }
            Value::Int(v) => {
                mix(h, 3);
                mix(h, *v as u64);
            }
            Value::Uint(v) => {
                mix(h, 4);
                mix(h, *v as u64);
            }
            Value::Float(v) => {
                mix(h, 5);
                mix(h, v.to_bits());
            }
            Value::Str(s) => {
                mix(h, 6);
                mix(h, s.len() as u64);
                for b in s.as_bytes() {
                    mix(h, *b as u64);
                }
            }
            Value::Bytes(b) => {
                mix(h, 7);
                mix(h, b.len() as u64);
                for byte in b {
                    mix(h, *byte as u64);
                }
            }
            Value::Tuple(items) => {
                mix(h, 8);
                mix(h, items.len() as u64);
                for item in items {
                    walk(h, item);
                }
            }
            Value::Enum { variant, fields } => {
                mix(h, 9);
                mix(h, *variant as u64);
                mix(h, fields.len() as u64);
                for field in fields {
                    walk(h, field);
                }
            }
            Value::Ref(target) => {
                mix(h, 11);
                for b in format!("{target:?}").as_bytes() {
                    mix(h, *b as u64);
                }
            }
            Value::FatRef { base, len } => {
                mix(h, 11);
                mix(h, *len as u64);
                walk(h, base);
            }
            Value::DynRef { base, vtable } => {
                mix(h, 11);
                mix(h, *vtable);
                walk(h, base);
            }
            Value::FnPtr(addr) => {
                mix(h, 12);
                mix(h, *addr);
            }
            Value::Closure { def, .. } => {
                mix(h, 13);
                for b in def.as_bytes() {
                    mix(h, *b as u64);
                }
            }
            other => {
                // The remaining shapes (uninitialized slots,
                // formatting arguments, SIMD vectors, ...) do
                // not underlie slice pointers in practice; a
                // Debug-shape hash keeps the key deterministic.
                mix(h, 14);
                let text = format!("{other:?}");
                mix(h, text.len() as u64);
                for b in text.as_bytes() {
                    mix(h, *b as u64);
                }
            }
        }
    }
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    walk(&mut h, value);
    h
}

    pub(super) fn pointer_distance(
        &self,
        frames: &[Frame],
        x: &Resolved,
        y: &Resolved,
        generic_args: &[String],
    ) -> InterpResult<Option<i128>> {
        let tag = generic_args.first().map(String::as_str).unwrap_or("");
        let elem_size = self.layout_of(tag).map(|(size, _)| size);
        // Split a target into its base identity and the element
        // index its projection's element position denotes, if
        // any.
        let split = |target: &Resolved| -> Option<Vec<(String, i128)>> {
            let (base, projection): (String, &[RefProj]) = match target {
                Resolved::Place {
                    frame_pos,
                    local,
                    projection,
                } => (format!("place:{frame_pos}:{local}"), projection),
                Resolved::Static { name, projection } => (format!("static:{name}"), projection),
                Resolved::Alloc { id, projection } => (format!("alloc:{id}"), projection),
                // Two pointers into the same value tree (a
                // cloned copy of one base value -- the shape a
                // slice iterator's start/end pair takes, both
                // derived from one fat reference) are the same
                // allocation for distance purposes: the base
                // value's structural fingerprint is the identity.
                // Pointers into different allocations that happen
                // to hold equal values would be conflated, but a
                // cross-allocation `offset_from` is undefined
                // behaviour in the guest, so no defined program
                // can observe the difference.
                Resolved::Value(base, projection) => {
                    (format!("value:{:016x}", Self::value_fingerprint(base)), projection)
                }
            };
            let key = |steps: &[RefProj]| {
                steps
                    .iter()
                    .map(|p| format!("{p:?}"))
                    .collect::<Vec<_>>()
                    .join("/")
            };
            // Trailing byte displacements are peeled first
            // and composed with the position the remaining
            // prefix denotes, below: a byte displacement is a
            // displacement of the position, however the guest
            // spelled the advance — one offset or several,
            // carried directly past the element step or past
            // a whole-value entry step that follows it (the
            // buffer pointer an in-place collect advances is
            // displaced after entering the pointer wrapper,
            // not before). Peeling only the last offset and
            // composing it with an immediately preceding
            // index step left those spellings keyed by the
            // full remaining path, so a byte-advanced pointer
            // and the element pointer at the same position
            // measured as unrelated allocations.
            let mut prefix = projection;
            let mut byte_disp: i128 = 0;
            while let Some((RefProj::ByteOffset(d), rest)) =
                prefix.split_last()
            {
                byte_disp += *d;
                prefix = rest;
            }
            let projection = prefix;
            // The position is the projection's element
            // step (see `element_position_step`): everything
            // before and after it — the base path and any wrapper
            // entry into the element itself — is the shared
            // identity the two pointers must agree on.
            let mut candidates = match element_position_step(projection) {
                Some((at, i)) => {
                    let mut steps: Vec<&RefProj> = projection[..at].iter().collect();
                    steps.extend(projection[at + 1..].iter());
                    let key = steps
                        .iter()
                        .map(|p| format!("{p:?}"))
                        .collect::<Vec<_>>()
                        .join("/");
                    // An index step is denominated in the
                    // sequence's own slots, whose size conversion
                    // recorded for the place (a byte-denominated
                    // buffer's slots are bytes); the distance is
                    // denominated in the intrinsic's elements, so
                    // a position over a sequence whose slots are
                    // narrower than the elements scales by the
                    // slot size. A position that does not land on
                    // an element boundary under that scaling
                    // denotes no element position at all. The
                    // field-step fallback reading (no index step
                    // in the projection) keeps the field number's
                    // own denomination, as before.
                    let position = if matches!(projection[at], RefProj::Index(_)) {
                        match (
                            self.distance_slot_size(frames, target, &projection[..at]),
                            elem_size,
                        ) {
                            (Some(slot), Some(es))
                                if slot > 0 && es > 0 && u128::from(slot) != es =>
                            {
                                let num = (i as i128).checked_mul(i128::from(slot))?;
                                if num % (es as i128) != 0 {
                                    return None;
                                }
                                num / (es as i128)
                            }
                            _ => i as i128,
                        }
                    } else {
                        i as i128
                    };
                    let mut candidates =
                        vec![(format!("{base}|{key}"), position)];
                    // When the element step is the projection's
                    // trailing field step (the fallback
                    // `element_position_step` applies when the
                    // projection carries no index step at all),
                    // the projection is ambiguous: the field step
                    // can equally be the last step of the path to
                    // a sequence the field holds, the whole
                    // projection then denoting that sequence's
                    // base -- element 0, the reading
                    // `array_position` gives a bare field base.
                    // Offer that reading as a second candidate;
                    // which reading the two targets share decides
                    // (a pointer to an element of the sequence and
                    // a pointer to its base must measure against
                    // each other).
                    if matches!(projection[at], RefProj::Field(_)) {
                        let full = projection
                            .iter()
                            .map(|p| format!("{p:?}"))
                            .collect::<Vec<_>>()
                            .join("/");
                        candidates.push((format!("{base}|{full}"), 0));
                    }
                    // Whole-value entry steps after the element
                    // step (a transparent wrapper's field-0
                    // entry, a downcast) enter the element
                    // itself: a pointer formed through the
                    // wrapper and a plain element pointer denote
                    // positions in the same sequence, so offer
                    // the reading whose key drops the entry
                    // steps as well.
                    let suffix = &projection[at + 1..];
                    if !suffix.is_empty()
                        && suffix.iter().all(|step| {
                            matches!(
                                step,
                                RefProj::Field(0) | RefProj::Downcast(_)
                            )
                        })
                    {
                        let prefix_key = projection[..at]
                            .iter()
                            .map(|p| format!("{p:?}"))
                            .collect::<Vec<_>>()
                            .join("/");
                        candidates.push((
                            format!("{base}|{prefix_key}"),
                            position,
                        ));
                    }
                    Some(candidates)
                }
                None => Some(vec![(format!("{base}|{}", key(projection)), 0)]),
            }?;
            // The peeled byte displacement composes with
            // every candidate reading of the prefix position:
            // the displacement is in bytes, denominated in
            // element units of the intrinsic's element type
            // (the reading this split has always used), and a
            // displacement that does not land on an element
            // boundary denotes no element position at all.
            if byte_disp != 0 {
                let size = elem_size.filter(|sz| *sz > 0)? as i128;
                if byte_disp % size != 0 {
                    return None;
                }
                for (_, pos) in &mut candidates {
                    *pos += byte_disp / size;
                }
            }
            Some(candidates)
        };
        Ok(match (split(x), split(y)) {
            (Some(xs), Some(ys)) => xs.iter().find_map(|(bx, ix)| {
                ys.iter()
                    .find(|(by, _)| by == bx)
                    .map(|(_, iy)| ix - iy)
            }),
            _ => None,
        })
    }

    /// The signed distance, in elements of the pointee type
    /// the generic arguments name, between two pointer values
    /// whose targets share no base reading ([`Self::pointer_distance`]
    /// declined): the difference of the addresses the model's
    /// canonical address derivation assigns them
    /// ([`Interpreter::pointer_address`]), the same addresses
    /// pointer-to-integer casts and pointer ordering already
    /// expose. Guest addresses are addresses in the guest
    /// memory substrate, so the difference is the arithmetic
    /// the native execution performs for any two pointers the
    /// guest forms, including pointers into different
    /// allocations (libtest and the teddy mask builders measure
    /// such pairs). `None` -- the caller's decline stands --
    /// when either value has no derivable address, when either
    /// denotes the null pointer (null names no storage, so a
    /// distance to or from it is not an address difference),
    /// when the element type has no recorded nonzero size, or
    /// when the byte difference is not a whole number of
    /// elements.
    pub(super) fn pointer_address_distance(
        &self,
        frames: &[Frame],
        x: &Value,
        y: &Value,
        generic_args: &[String],
    ) -> Option<i128> {
        if matches!(x, Value::Ref(RefTarget::Null))
            || matches!(y, Value::Ref(RefTarget::Null))
        {
            return None;
        }
        let tag = generic_args.first().map(String::as_str).unwrap_or("");
        let size = self
            .layout_of(tag)
            .map(|(size, _)| size)
            .filter(|size| *size > 0)? as i128;
        // The intrinsic's element type denominates the
        // address walk: a position over a value tree whose
        // elements carry no width of their own (a constant
        // array's integer elements above all) prices only
        // from the pointee type the caller names, and
        // without it the walk declines and each pointer
        // falls back to an unrelated identity address.
        let leaf = ty_from_tag(tag);
        let a = self.pointer_address(frames, x, leaf.as_ref())?;
        let b = self.pointer_address(frames, y, leaf.as_ref())?;
        let bytes = (a as i128).wrapping_sub(b as i128);
        if bytes % size != 0 {
            return None;
        }
        Some(bytes / size)
    }

    /// The slot size, in bytes, of the sequence a place or
    /// static target's element-step prefix denotes, from the
    /// records conversion left for it (the same records
    /// `array_position` prices pointer offsets by): a field
    /// path's recorded element size, an array local's element
    /// size, or a sequence ADT local's recorded element size.
    /// `None` when no record denominates the sequence — the
    /// distance then keeps the index step's own denomination.
    fn distance_slot_size(
        &self,
        frames: &[Frame],
        target: &Resolved,
        prefix: &[RefProj],
    ) -> Option<u64> {
        match target {
            Resolved::Place { frame_pos, local, .. } => {
                let frame = frames.get(*frame_pos)?;
                let body = self.program().functions.get(&frame.func)?;
                let mut path = Vec::new();
                for step in prefix {
                    match step {
                        RefProj::Field(f) => path.push(*f),
                        RefProj::UnionField { idx, .. } => path.push(*idx),
                        _ => return None,
                    }
                }
                if !path.is_empty() {
                    return body
                        .field_elem_sizes
                        .get(*local)
                        .and_then(|sizes| sizes.get(&path))
                        .copied();
                }
                match body.local_tys.get(*local)? {
                    Ty::Array(elem, _) => self.ty_size(elem),
                    Ty::Adt(_) => body.local_elem_sizes.get(*local).copied().flatten(),
                    _ => None,
                }
            }
            Resolved::Static { name, .. } if prefix.is_empty() => {
                match self.program().static_tys.get(name)? {
                    Ty::Array(elem, _) => self.ty_size(elem),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

/// Registration fragment of the builtin name registry: the memory and raw-pointer surface.
///
/// One contiguous slice of the table that [`lookup`] chains in
/// registry order; the fragment lives with the family that serves
/// these builtins, so a new name is registered here, in the
/// family's own module, and nowhere else.
///
/// [`lookup`]: super::lookup
pub(crate) fn pointer_lookup(canonical: &str) -> Option<Builtin> {
    Some(match canonical {
        "std::mem::drop" => Builtin::MemDrop,
        "std::mem::swap" => Builtin::MemSwap,
        "std::ptr::swap_nonoverlapping" | "core::ptr::swap_nonoverlapping"
        | "std::intrinsics::typed_swap_nonoverlapping"
        | "core::intrinsics::typed_swap_nonoverlapping" => Builtin::SwapNonoverlapping,
        // The over-threshold slice-rotation branches (see
        // `Builtin::PtrRotate`): the calls are diverted at
        // conversion (see `ptr_rotate_terminator` in
        // `mir_convert`), because both branches have collected
        // bodies the ordinary resolution would bind.
        "core::slice::rotate::ptr_rotate_gcd"
        | "core::slice::rotate::ptr_rotate_swap" => Builtin::PtrRotate,
        "std::mem::size_of" => Builtin::MemSizeOf,
        "std::mem::align_of" => Builtin::MemAlignOf,
        "std::mem::size_of_val" => Builtin::MemSizeOfVal,
        "std::mem::align_of_val" => Builtin::MemAlignOfVal,
        // The same two intrinsics in their direct call form
        // (`Layout::for_value` inside a converted std body calls
        // them as functions, not as `std::mem` wrappers).
        "std::intrinsics::size_of_val" | "core::intrinsics::size_of_val" => {
            Builtin::MemSizeOfVal
        }
        "std::intrinsics::align_of_val" | "core::intrinsics::align_of_val" => {
            Builtin::MemAlignOfVal
        }
        // The vtable header loads: the size / alignment
        // stored in the vtable a raw pointer denotes.
        "std::intrinsics::vtable_size" | "core::intrinsics::vtable_size" => {
            Builtin::VtableSize
        }
        "std::intrinsics::vtable_align" | "core::intrinsics::vtable_align" => {
            Builtin::VtableAlign
        }
        "std::intrinsics::fadd_fast" | "core::intrinsics::fadd_fast" => {
            Builtin::FastFloat(FastFloatOp::Add)
        }
        "std::intrinsics::fsub_fast" | "core::intrinsics::fsub_fast" => {
            Builtin::FastFloat(FastFloatOp::Sub)
        }
        "std::intrinsics::fmul_fast" | "core::intrinsics::fmul_fast" => {
            Builtin::FastFloat(FastFloatOp::Mul)
        }
        "std::intrinsics::fdiv_fast" | "core::intrinsics::fdiv_fast" => {
            Builtin::FastFloat(FastFloatOp::Div)
        }
        "std::intrinsics::frem_fast" | "core::intrinsics::frem_fast" => {
            Builtin::FastFloat(FastFloatOp::Rem)
        }
        "std::intrinsics::float_to_int_unchecked" | "core::intrinsics::float_to_int_unchecked" => {
            Builtin::FloatToIntUnchecked
        }
        "std::mem::needs_drop" => Builtin::MemNeedsDrop,
        _ if canonical.starts_with("std::mem::ManuallyDrop") && canonical.ends_with(">::new") => {
            Builtin::ManuallyDropNew
        }
        _ => return None,
    })
}

/// Registration fragment of the builtin name registry: the volatile and copy intrinsics.
///
/// One contiguous slice of the table that [`lookup`] chains in
/// registry order; the fragment lives with the family that serves
/// these builtins, so a new name is registered here, in the
/// family's own module, and nowhere else.
///
/// [`lookup`]: super::lookup
pub(crate) fn volatile_lookup(canonical: &str) -> Option<Builtin> {
    Some(match canonical {
        // A volatile access is a plain access in this
        // single-threaded interpreter: volatility constrains the
        // compiler's reordering and caching, neither of which the
        // interpreter performs, and no concurrent observer exists.
        "std::intrinsics::volatile_load" | "core::intrinsics::volatile_load" => {
            Builtin::VolatileLoad
        }
        "std::intrinsics::unaligned_volatile_load"
        | "core::intrinsics::unaligned_volatile_load" => Builtin::AtomicLoad,
        "std::intrinsics::volatile_store" | "core::intrinsics::volatile_store" => {
            Builtin::VolatileStore
        }
        // A nontemporal store is a plain store in this
        // interpreter: the nontemporal hint only relaxes the
        // cache behaviour of the access, which no observer of
        // the sequential execution can distinguish.
        "std::intrinsics::nontemporal_store" | "core::intrinsics::nontemporal_store" => {
            Builtin::VolatileStore
        }
        "std::intrinsics::unaligned_volatile_store"
        | "core::intrinsics::unaligned_volatile_store" => Builtin::AtomicStore,
        "std::intrinsics::volatile_copy_memory" | "core::intrinsics::volatile_copy_memory" => {
            Builtin::VolatileCopy
        }
        "std::intrinsics::volatile_copy_nonoverlapping_memory"
        | "core::intrinsics::volatile_copy_nonoverlapping_memory" => Builtin::VolatileCopy,
        // The `copy` intrinsics in their call form (the statement
        // form of `copy_nonoverlapping` is handled in the
        // interpreter proper): the same element copy as the
        // `std::ptr` wrappers, whose snapshot makes it a correct
        // memmove.
        "std::intrinsics::copy" | "core::intrinsics::copy" => Builtin::PtrCopy,
        "std::intrinsics::copy_nonoverlapping" | "core::intrinsics::copy_nonoverlapping" => {
            Builtin::PtrCopy
        }
        "std::intrinsics::write_bytes" | "core::intrinsics::write_bytes" => Builtin::WriteBytes,
        "std::intrinsics::volatile_set_memory" | "core::intrinsics::volatile_set_memory" => {
            Builtin::VolatileSet
        }
        "std::intrinsics::arith_offset" | "core::intrinsics::arith_offset" => {
            Builtin::ArithOffset { wrapping: true }
        }
        "std::intrinsics::offset" | "core::intrinsics::offset" => {
            Builtin::ArithOffset { wrapping: false }
        }
        "std::intrinsics::ptr_offset_from" | "core::intrinsics::ptr_offset_from" => {
            Builtin::PtrOffsetFrom { unsigned: false }
        }
        "std::intrinsics::ptr_offset_from_unsigned"
        | "core::intrinsics::ptr_offset_from_unsigned" => {
            Builtin::PtrOffsetFrom { unsigned: true }
        }
        _ => return None,
    })
}

/// Registration fragment of the builtin name registry: the pointer constructors.
///
/// One contiguous slice of the table that [`lookup`] chains in
/// registry order; the fragment lives with the family that serves
/// these builtins, so a new name is registered here, in the
/// family's own module, and nowhere else.
///
/// [`lookup`]: super::lookup
pub(crate) fn ptr_lookup(canonical: &str) -> Option<Builtin> {
    Some(match canonical {
        "std::mem::zeroed" => Builtin::MemZeroed,
        "std::ptr::null" | "std::ptr::null_mut" => Builtin::PtrNull,
        "std::ops::FnPtr::addr" | "core::ops::FnPtr::addr" => {
            Builtin::FnPtrAddr
        }
        "std::ops::FnPtr::as_ptr" | "core::ops::FnPtr::as_ptr" => {
            Builtin::FnPtrAsPtr
        }
        "std::ops::FnPtr::from_ptr" | "core::ops::FnPtr::from_ptr" => {
            Builtin::FnPtrFromPtr
        }
        "std::ptr::copy_nonoverlapping" | "std::ptr::copy" => Builtin::PtrCopy,
        "std::intrinsics::compare_bytes" | "core::intrinsics::compare_bytes" => {
            Builtin::CompareBytes
        }
        "std::intrinsics::raw_eq" | "core::intrinsics::raw_eq" => Builtin::RawEq,
        _ => return None,
    })
}
