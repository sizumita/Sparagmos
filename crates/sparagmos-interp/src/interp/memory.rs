//! Resolved reads and writes: the memory-model core.

use super::*;
use crate::error::{InterpError, InterpResult};

use crate::value::{RefProj, RefTarget, Value};
use std::borrow::Cow;

/// One byte of a function's code image (see
/// [`Interpreter::fn_code_deref`]): a splitmix64-style
/// finaliser over the image seed and the byte's offset, so
/// the stream is deterministic and position-dependent, and
/// any byte can be served without materialising the image.
fn code_byte(seed: u64, offset: usize) -> u8 {
    let mut z = seed.wrapping_add(
        0x9E37_79B9_7F4A_7C15u64.wrapping_mul(offset as u64 + 1),
    );
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    ((z ^ (z >> 31)) >> 56) as u8
}

/// The integer a code read of `bits` width assembles: the
/// image's bytes at `offset`, little-endian, as a native
/// little-endian load of the same width from the function's
/// bytes yields.
fn code_int(seed: u64, offset: usize, bits: u32) -> u128 {
    let bytes = (bits as usize).div_ceil(8);
    let mut value: u128 = 0;
    for i in 0..bytes {
        value |= u128::from(code_byte(seed, offset + i)) << (8 * i);
    }
    value
}

/// Whether `items` (the slots of an array value) positively
/// hold the model's scalar-packed form over the first `n`
/// bytes: the first slot is one scalar, every later slot is
/// uninitialised, and the scalar carries a nonzero byte past
/// the first element's own width -- a genuinely written first
/// element followed by uninitialised slots has no such byte,
/// so the two shapes stay apart exactly where they disagree.
/// A range inside the first element is the packed form's
/// bytes under either reading and does not count as evidence.
/// The storage size in bytes of a scalar type, from the
/// width its tag records.
fn ty_scalar_size(ty: &Ty) -> Option<usize> {
    match ty {
        Ty::Int(t) => Some((t.bits() / 8) as usize),
        Ty::Uint(t) => Some((t.bits() / 8) as usize),
        Ty::Float(t) => Some((t.bits() / 8) as usize),
        Ty::Bool => Some(1),
        _ => None,
    }
}

/// The element a byte-displaced index step over a
/// materialised window denotes: an index step followed
/// by a byte displacement (the shape a displaced
/// element pointer's read leaves, `p.add(k)` priced in
/// bytes) selects the element at the combined byte
/// position, when the read's own type is a scalar whose
/// size the position divides. Any other shape is not
/// this fold's to price.
fn byte_displaced_window_element(
    window: &Value,
    suffix: &[RefProj],
    elem_size: Option<usize>,
) -> Option<Value> {
    let Value::Tuple(items) = window else {
        return None;
    };
    let (index, disp) = match suffix {
        [RefProj::Index(k), RefProj::ByteOffset(d)] => (*k, *d),
        [RefProj::ByteOffset(d)] => (0, *d),
        _ => return None,
    };
    if disp < 0 {
        return None;
    }
    let size = elem_size?;
    if size == 0 {
        return None;
    }
    let byte_pos = index
        .checked_mul(size)?
        .checked_add(usize::try_from(disp).ok()?)?;
    if byte_pos % size != 0 {
        return None;
    }
    items.get(byte_pos / size).cloned()
}

fn packed_scalar_form(items: &[Value], slot: usize, n: usize) -> bool {
    if items.len() < 2 || n <= slot {
        return false;
    }
    if scalar_storage_len(&items[0]).is_none() {
        return false;
    }
    if items[1..].iter().any(|item| *item != Value::Uninit) {
        return false;
    }
    (slot..n).any(|k| scalar_storage_byte(&items[0], k).is_some_and(|b| b != 0))
}

/// The first `n` bytes of a scalar-packed array value (see
/// [`packed_scalar_form`]): the packed scalar's own storage
/// bytes. `None` when the value is not positively the packed
/// form, or a byte past the scalar's storage is asked for.
fn packed_scalar_bytes(items: &[Value], slot: usize, n: usize) -> Option<Vec<u8>> {
    if !packed_scalar_form(items, slot, n) {
        return None;
    }
    let mut out = Vec::with_capacity(n);
    for k in 0..n {
        out.push(scalar_storage_byte(&items[0], k)?);
    }
    Some(out)
}

/// A scalar element value constructed from its little-endian
/// storage `bytes` under the element type `ty` (the read side
/// of the scalar-packed form). `None` for a non-scalar type or
/// a byte pattern the type rejects (a `char` out of range).
fn scalar_elem_from_bytes(ty: &Ty, bytes: &[u8]) -> Option<Value> {
    let mut buf = [0u8; 16];
    buf[..bytes.len()].copy_from_slice(bytes);
    let bits = u128::from_le_bytes(buf);
    Some(match ty {
        Ty::Bool => Value::Bool(bytes.first().copied().unwrap_or(0) != 0),
        Ty::Uint(t) => Value::Uint(bits & t.max()),
        Ty::Int(t) => Value::Int(wrap_signed(bits as i128, t.bits())),
        Ty::Float(f) => match f {
            crate::ir::FloatTy::F16 => {
                Value::Float(crate::mir_convert::f16_to_f64(bits as u16))
            }
            crate::ir::FloatTy::F32 => {
                Value::Float(crate::f128::f32_bits_to_f64_exact(bits as u32))
            }
            crate::ir::FloatTy::F64 => Value::Float(f64::from_bits(bits as u64)),
            crate::ir::FloatTy::F128 => Value::Float128(bits),
        },
        _ => return None,
    })
}

/// Whether a value is a leaf scalar: a single datum with no
/// interior (the uninitialised marker, the unit value, a
/// boolean, an integer — a `char` rides as one — or a float).
/// A bulk copy's element that is anything else is a whole
/// value — an aggregate, a pointer, a string — that fills a
/// destination position by itself.
fn is_leaf_scalar(value: &Value) -> bool {
    matches!(
        value,
        Value::Uninit
            | Value::Unit
            | Value::Bool(_)
            | Value::Int(_)
            | Value::Uint(_)
            | Value::Float(_)
            | Value::Float128(_)
    )
}

/// The number of leaf slots in a value's stored form: the
/// count a fresh slot's payload storage holds for a value of
/// this shape (a tuple's or an aggregate's fields summed, a
/// fat reference's base and length, anything else one).
fn leaf_slot_count(value: &Value) -> usize {
    match value {
        Value::Tuple(items) => {
            items.iter().map(leaf_slot_count).sum()
        }
        Value::Enum { fields, .. } => {
            fields.iter().map(leaf_slot_count).sum()
        }
        Value::FatRef { base, .. } => leaf_slot_count(base) + 1,
        _ => 1,
    }
}

/// Whether a stored form carries no initialised content at
/// all: the uninitialised marker, or an aggregate every field
/// of which is itself uninitialised. Such a destination holds
/// no live elements a copy must preserve.
fn value_all_uninit(value: &Value) -> bool {
    match value {
        Value::Uninit => true,
        Value::Tuple(items) => items.iter().all(value_all_uninit),
        Value::Enum { fields, .. } => {
            fields.iter().all(value_all_uninit)
        }
        _ => false,
    }
}

/// The element count at which a byte vector crossing the
/// return boundary keeps its dense byte denomination (see
/// `Value::ByteVec`) instead of expanding into the element
/// form: the same bound the byte-buffer ingress applies to
/// the aggregate it builds (see
/// `builtins::process::BYTE_BUFFER_AGGREGATE_LIMIT`).
const DENSE_BYTE_VEC_LIMIT: usize = 4096;

impl<'a> Interpreter<'a> {
    /// The base value a bulk byte operation reads at `target`:
    /// the resolved value, or -- for a pointer displaced into a
    /// scalar's storage -- the byte the pointer denotes. The
    /// operation's element is a byte by construction, so the
    /// displaced position is a byte position here; a displaced
    /// read anywhere else (a wider element load) stays the
    /// explicit projection error `project_value` raises.
    /// `elem` is the operation's element type when the call
    /// site knows it; it judges the uninitialized outcome as
    /// in [`read_resolved_typed`].
    fn read_bulk_base(
        &self,
        frames: &[Frame],
        target: &Resolved,
        elem: Option<&Ty>,
    ) -> InterpResult<Value> {
        match self.read_resolved_typed(frames, target, elem) {
            Ok(v) => Ok(v),
            Err(e) => {
                // A byte-displaced aggregate target: the byte
                // view of the base value's storage denotes the
                // byte (the scalar fallback below prices the
                // displacement within the head element's slot,
                // which is only the position when the
                // displacement stays inside that element).
                if let Some(Ok(byte)) = self.byte_view_read(frames, target, 0, false) {
                    return Ok(byte);
                }
                match self.displaced_scalar_byte(frames, target) {
                    Ok(Some(byte)) => Ok(byte),
                    _ => Err(e),
                }
            }
        }
    }

    /// The byte at the displacement of a target whose projection
    /// ends in a byte-offset step into a scalar's storage, when
    /// the base under the displacement is a scalar; `None` for
    /// every other shape.
    fn displaced_scalar_byte(
        &self,
        frames: &[Frame],
        target: &Resolved,
    ) -> InterpResult<Option<Value>> {
        let (base_target, disp) = match target {
            Resolved::Place {
                frame_pos,
                local,
                projection,
            } => match projection.split_last() {
                Some((&RefProj::ByteOffset(d), head)) if d >= 0 => (
                    Resolved::Place {
                        frame_pos: *frame_pos,
                        local: *local,
                        projection: head.to_vec(),
                    },
                    d as usize,
                ),
                _ => return Ok(None),
            },
            Resolved::Static { name, projection } => match projection.split_last() {
                Some((&RefProj::ByteOffset(d), head)) if d >= 0 => (
                    Resolved::Static {
                        name: name.clone(),
                        projection: head.to_vec(),
                    },
                    d as usize,
                ),
                _ => return Ok(None),
            },
            Resolved::Alloc { id, projection } => match projection.split_last() {
                Some((&RefProj::ByteOffset(d), head)) if d >= 0 => (
                    Resolved::Alloc {
                        id: *id,
                        projection: head.to_vec(),
                    },
                    d as usize,
                ),
                _ => return Ok(None),
            },
            Resolved::Value(base, projection) => match projection.split_last() {
                Some((&RefProj::ByteOffset(d), head)) if d >= 0 => (
                    Resolved::Value(base.clone(), head.to_vec()),
                    d as usize,
                ),
                _ => return Ok(None),
            },
        };
        let base = self.read_resolved(frames, &base_target)?;
        // The base's declared kind, when the target's root
        // type is recorded and the type walk follows the head
        // projection to the base's position: a float storage
        // narrower than the model form yields its own width's
        // byte (see `scalar_storage_byte_as`), the same
        // declared-width answer the byte view gives the
        // targets it judges. An unrecorded root (a value
        // target above all) keeps the evidence-free byte.
        let kind = self
            .byte_view_base(frames, &base_target)
            .and_then(|(head, _, root_ty, _, _)| {
                step_ty_across(Some(self.program()), Some(root_ty), &head)
            })
            .and_then(|ty| byte_scalar_of_ty(Some(&ty)));
        Ok(scalar_storage_byte_as(&base, kind, disp).map(|byte| Value::Uint(u128::from(byte))))
    }

    /// The elements a scalar-packed array value denotes (see
    /// `packed_scalar_bytes`): element values constructed from
    /// the packed scalar's storage bytes under the element
    /// type. `None` when the value is not positively the packed
    /// form or an element cannot be constructed.
    fn packed_scalar_elems(
        &self,
        base: &Value,
        elem: &Ty,
        n: usize,
    ) -> Option<Vec<Value>> {
        let es = usize::try_from(self.ty_size(elem)?).ok()?;
        let bytes = match base {
            Value::Tuple(items) => packed_scalar_bytes(items, es, n)?,
            // The packed form can also surface as one bare
            // scalar: the whole array's storage held in a
            // single scalar value (the shape a sequence of
            // displaced writes into an uninit-born nested array
            // leaves behind, where the place read itself
            // collapses to the scalar). The evidence rule is
            // the same as the tuple form's: a nonzero byte
            // past the first element's own width, which a
            // genuinely lone scalar followed by uninitialised
            // storage cannot produce.
            scalar => {
                if n <= 1 || scalar_storage_len(scalar).is_none() {
                    return None;
                }
                let total = n.checked_mul(es)?;
                if !(es..total).any(|k| {
                    scalar_storage_byte(scalar, k).is_some_and(|b| b != 0)
                }) {
                    return None;
                }
                let mut bytes = Vec::with_capacity(total);
                for k in 0..total {
                    bytes.push(scalar_storage_byte(scalar, k)?);
                }
                bytes
            }
        };
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            out.push(scalar_elem_from_bytes(elem, &bytes[i * es..(i + 1) * es])?);
        }
        Some(out)
    }

    /// A byte-granular copy over an array-shaped destination
    /// whose elements are wider than a byte (the destination
    /// the element-indexed write cannot denominate: a byte
    /// copy into an uninit-born nested array, whose slots the
    /// indexed access would name as whole elements). The
    /// transfer moves the source's bytes into the destination
    /// array value's own slots -- into the packed scalar when
    /// the destination positively holds the scalar-packed
    /// form, otherwise into each element slot the byte
    /// position falls in -- and writes the array value back
    /// whole. `None` when either end's shape is not one this
    /// transfer judges (the caller keeps the existing paths);
    /// `Some` carries the write's own result.
    fn byte_copy_into_array(
        &self,
        frames: &mut Vec<Frame>,
        src_target: &Resolved,
        src_base: &Value,
        dst_target: &Resolved,
        n: usize,
        elem: Option<&Ty>,
    ) -> Option<InterpResult<()>> {
        let dst_projection = match dst_target {
            Resolved::Place { projection, .. }
            | Resolved::Static { projection, .. }
            | Resolved::Alloc { projection, .. }
            | Resolved::Value(_, projection) => projection.clone(),
        };
        let Value::Tuple(items) = self.read_resolved(frames, dst_target).ok()?
        else {
            return None;
        };
        // An empty destination denominates no slot: the
        // width derivations below divide by the slot count.
        // The transfer declines and the caller keeps the
        // general paths.
        if items.is_empty() {
            return None;
        }
        // The width of one destination slot: the sequence's
        // recorded element size when conversion recorded it,
        // otherwise the denoted type's size divided by the
        // array's element count (a wrapper the type walk can
        // size but not see through), otherwise -- for a copy
        // that exactly fills the array's slots with scalar
        // storage -- the copy's own length divided by the
        // count.
        let slot = self
            .seq_slot_size(frames, dst_target, &dst_projection)
            .and_then(|size| usize::try_from(size).ok())
            .filter(|size| *size > 1)
            .or_else(|| {
                let ty =
                    self.target_denoted_ty(frames, dst_target, &dst_projection)?;
                let size = usize::try_from(self.ty_size(&ty)?).ok()?;
                (size > items.len() && size % items.len() == 0)
                    .then(|| size / items.len())
            })
            .or_else(|| {
                (n % items.len() == 0
                    && items.iter().all(|item| {
                        *item == Value::Uninit
                            || scalar_storage_len(item).is_some()
                    }))
                .then(|| n / items.len())
            })?;
        if slot <= 1 || items.len().checked_mul(slot)? < n {
            return None;
        }
        // The source's bytes: the value-level reading of the
        // source base when it is an array value (packed or
        // per-element), otherwise the sequence snapshot the
        // scalar-tree reroute above also takes.
        let bytes = match self.array_value_bytes(frames, src_target, src_base, n) {
            Some(bytes) => bytes,
            None => {
                fn seq_byte(value: &Value) -> Option<u8> {
                    match value {
                        Value::Uint(b) if *b <= 0xFF => Some(*b as u8),
                        Value::Int(b) if (0..=255).contains(b) => {
                            Some(*b as u8)
                        }
                        Value::Enum { fields, .. } if fields.len() == 1 => {
                            seq_byte(&fields[0])
                        }
                        _ => None,
                    }
                }
                let mut bytes = Vec::with_capacity(n);
                for i in 0..n {
                    match self.read_seq_at_with_elem(frames, src_target, i, elem) {
                        Ok(v) => bytes.push(seq_byte(&v)?),
                        Err(_) => return None,
                    }
                }
                bytes
            }
        };
        let mut items = items;
        if packed_scalar_form(&items, slot, n) {
            // The destination holds the packed form: the bytes
            // splice into the first slot's scalar, the form's
            // own storage (see `packed_scalar_bytes`).
            for (pos, byte) in bytes.iter().enumerate() {
                if !splice_scalar_storage_byte_as(
                    &mut items[0],
                    None,
                    pos,
                    *byte,
                ) {
                    return None;
                }
            }
        } else {
            for (pos, byte) in bytes.iter().enumerate() {
                if !splice_scalar_storage_byte_as(
                    &mut items[pos / slot],
                    None,
                    pos % slot,
                    *byte,
                ) {
                    return None;
                }
            }
        }
        Some(self.write_resolved(frames, dst_target, Value::Tuple(items)))
    }

    /// The first `n` storage bytes of an array value (a tuple
    /// of scalar element slots), read value-level: from the
    /// packed scalar when the value positively holds the
    /// scalar-packed form, otherwise from each element slot's
    /// own storage bytes priced by the sequence's recorded
    /// slot size. `None` when the value is not such an array
    /// or a byte position holds no definite byte.
    fn array_value_bytes(
        &self,
        frames: &[Frame],
        target: &Resolved,
        base: &Value,
        n: usize,
    ) -> Option<Vec<u8>> {
        let Value::Tuple(items) = base else {
            return None;
        };
        let projection = match target {
            Resolved::Place { projection, .. }
            | Resolved::Static { projection, .. }
            | Resolved::Alloc { projection, .. }
            | Resolved::Value(_, projection) => projection.clone(),
        };
        let slot = self
            .seq_slot_size(frames, target, &projection)
            .and_then(|size| usize::try_from(size).ok())
            .filter(|size| *size > 0)
            .or_else(|| {
                let ty = self.target_denoted_ty(frames, target, &projection)?;
                let size = usize::try_from(self.ty_size(&ty)?).ok()?;
                (size > items.len() && size % items.len() == 0)
                    .then(|| size / items.len())
            })?;
        if items.len().checked_mul(slot)? < n {
            return None;
        }
        if let Some(bytes) = packed_scalar_bytes(items, slot, n) {
            return Some(bytes);
        }
        let mut out = Vec::with_capacity(n);
        for pos in 0..n {
            out.push(scalar_storage_byte(&items[pos / slot], pos % slot)?);
        }
        Some(out)
    }

    /// The element copy behind `copy_nonoverlapping`, shared by the
    /// `StatementKind::Intrinsic` form (a direct
    /// `core::intrinsics::copy_nonoverlapping` call in MIR) and the
    /// `std::ptr::copy_nonoverlapping` / `std::ptr::copy` builtin
    /// (the same operation arriving as an ordinary call). The source
    /// elements are snapshotted before any write, so the copy is
    /// exact even if the ranges overlapped (which the
    /// non-overlapping contract forbids, and which makes the shared
    /// implementation a correct `memmove` for `ptr::copy`).
    ///
    /// The copy machinery's wrapper unwrap: like
    /// `builtins::unwrap_wrapper`, but the descent stops at a
    /// leaf-data aggregate (an aggregate of scalars — a byte
    /// buffer's stored form), which is the element's core, not
    /// one more wrapper layer. A one-element buffer has
    /// exactly the one-field shape a wrapper layer has (a
    /// one-byte path's byte list is the case that matters:
    /// descending into it mistakes the buffer for a wrapper
    /// and the byte inside for the element's core). The
    /// general `unwrap_wrapper` keeps its unconditional
    /// descent: its other callers (the atomic operations, the
    /// pointer unwraps) unwrap genuine scalar wrappers whose
    /// payload field is a one-field scalar aggregate.
    fn copy_unwrap<'v>(&self, value: &'v Value) -> &'v Value {
        let mut current = value;
        while let Value::Enum {
            variant: 0,
            fields,
        } = current
        {
            if fields.len() != 1 || is_leaf_data_aggregate(&fields[0]) {
                break;
            }
            current = &fields[0];
        }
        current
    }

    /// The write-side mirror of [`Self::copy_unwrap`]: rebuild
    /// `current`'s wrapper chain around a new core, stopping
    /// the descent at the same leaf-data boundary.
    fn copy_rewrap(&self, current: &Value, core: Value) -> Value {
        match current {
            Value::Enum {
                variant: 0,
                fields,
            } if fields.len() == 1 && !is_leaf_data_aggregate(&fields[0]) => {
                Value::Enum {
                    variant: 0,
                    fields: vec![self.copy_rewrap(&fields[0], core)],
                }
            }
            _ => core,
        }
    }

    /// The declared type of the whole position `target`
    /// denotes, when the copy machinery can name it: a whole
    /// place's declared local type, a whole allocation's
    /// recorded creation type, a whole static's recorded type.
    /// A projected target denotes the position its projection
    /// names (a sequence element, a field), whose value the
    /// read has already denominated, and an element block's
    /// slots are its elements by construction, so both are
    /// `None` here: no denomination is owed for them.
    fn copy_source_place_ty(&self, frames: &[Frame], target: &Resolved) -> Option<Ty> {
        match target {
            Resolved::Place {
                frame_pos,
                local,
                projection,
            } if projection.is_empty() => frames
                .get(*frame_pos)
                .and_then(|f| self.program.get(&f.func))
                .and_then(|b| b.local_ty(Local(*local)))
                .cloned(),
            Resolved::Alloc { id, projection }
                if projection.is_empty() && !self.is_elem_block(*id) =>
            {
                self.alloc_ty(*id)
            }
            Resolved::Static { name, projection } if projection.is_empty() => {
                self.program.static_tys.get(name).cloned()
            }
            _ => None,
        }
    }

    /// The first element a `src_single` copy moves, and
    /// whether it was peeled out of a wrapper the source
    /// pointer names. The pointer names the element itself
    /// whenever the source target denotes the element (an
    /// element position, or a whole place / allocation /
    /// static OF the element type): the value found there IS
    /// the element, in whatever form it stands -- its own
    /// one-field layers are part of the element (an
    /// `OsString`'s `Buf` layer, its buffer's `NonNull`), not
    /// a wrapper around it, so the snapshot keeps the value
    /// whole. (The shape-based unwrap cannot tell those layers
    /// from a wrapper: it peeled an `OsString` element down to
    /// its inner `Vec`, and neither the destination-side
    /// rewrap -- which counts the destination's old occupant's
    /// chain, a different form of the same type -- nor the
    /// sequence write rebuilt them, so the copied element was
    /// a hybrid no consumer recognises: equality against an
    /// intact element answered false, and `Deref` / `cmp`
    /// stopped on it.) Only a whole position of a DIFFERENT
    /// type wraps the element (a transparent wrapper place a
    /// cast pointer names): the element is its field-0 core,
    /// reached by descending while the denoting type differs
    /// from the element type, walking the declared field
    /// types, so the descent stops at the element type and
    /// never enters the element's own layers. A shape the
    /// walk cannot denominate keeps the shape-based core
    /// (`copy_unwrap`), as before.
    fn copy_snapshot_first(
        &self,
        frames: &[Frame],
        target: &Resolved,
        value: &Value,
        elem: &Ty,
    ) -> (Value, bool) {
        let Some(place_ty) = self.copy_source_place_ty(frames, target) else {
            return (value.clone(), false);
        };
        if place_ty == *elem {
            return (value.clone(), false);
        }
        let mut current_ty = place_ty;
        let mut current = value;
        while current_ty != *elem {
            let Some(field_ty) = self.adt_field_ty(&current_ty, 0, 0) else {
                return (self.copy_unwrap(value).clone(), true);
            };
            match current {
                Value::Enum {
                    variant: 0,
                    fields,
                } if fields.len() == 1 => {
                    current = &fields[0];
                    current_ty = field_ty;
                }
                _ => return (self.copy_unwrap(value).clone(), true),
            }
        }
        (current.clone(), true)
    }

    /// The denomination a sequence element read out of storage
    /// takes for a copy whose element type is `elem`: an element
    /// stored in a `MaybeUninit` slot arrives in the union form
    /// over its payload — the slot's own denomination — while
    /// the copy moves the payload itself, denominated in the
    /// element type. The judgement mirrors the single-element
    /// path's (`copy_unwrap` over `value_fits_ty`): the wrapper
    /// peels only when the wrapped value is not itself a value
    /// of the element type but its core is, so a genuine
    /// one-field aggregate element (which fits its ADT type as
    /// it stands) is never peeled. A union over uninitialized
    /// content denominates to the uninitialized marker: an
    /// untouched slot's payload is uninitialized content, not a
    /// value of the element type.
    fn copy_denominate(&self, unit: Value, elem: Option<&Ty>) -> Value {
        let Some(ty) = elem else {
            return unit;
        };
        if value_fits_ty(&unit, ty) {
            return unit;
        }
        let core = self.copy_unwrap(&unit);
        if matches!(core, Value::Uninit) {
            return Value::Uninit;
        }
        if value_fits_ty(core, ty) {
            return core.clone();
        }
        // An element that arrives in byte form — a scalar leaf
        // or a byte string the source storage held, where the
        // copy's element type is an aggregate those bytes
        // denote (a byte-form `ptr::read` copy out of a byte
        // array into a typed place): denominate it by
        // constructing the element type's value from the
        // element's byte image, the same decoding the byte-view
        // read paths perform.
        if let Some(image) = self.copy_element_image(&unit, ty) {
            if let Some(built) = self.construct_from_bytes(ty, &image) {
                if value_fits_ty(&built, ty) {
                    return built;
                }
            }
        }
        unit
    }

    /// The byte image of one copy element held in byte form:
    /// a scalar leaf's little-endian pattern at the element
    /// type's width (the leaf's own bits, extended with the
    /// sign or zero the leaf's form carries — the width is
    /// the element type's, the storage the copy priced), or a
    /// byte string's bytes, its tail past its own length left
    /// indeterminate. `None` for a value whose form carries
    /// no byte image a construction could consume, and for a
    /// byte string longer than the element it would denote.
    fn copy_element_image(
        &self,
        unit: &Value,
        ty: &Ty,
    ) -> Option<Vec<Option<u8>>> {
        let size = usize::try_from(self.ty_size(ty)?).ok()?;
        let le_bytes = |bits: u128, fill: u8| -> Vec<Option<u8>> {
            (0..size)
                .map(|i| {
                    Some(if i < 16 {
                        (bits >> (8 * i)) as u8
                    } else {
                        fill
                    })
                })
                .collect()
        };
        match unit {
            Value::Uint(v) => Some(le_bytes(*v, 0)),
            Value::Int(v) => Some(le_bytes(
                *v as u128,
                if *v < 0 { 0xff } else { 0 },
            )),
            Value::Float(f) => {
                let bits: u128 = match size {
                    4 => u128::from((*f as f32).to_bits()),
                    8 => u128::from(f.to_bits()),
                    _ => return None,
                };
                Some(le_bytes(bits, 0))
            }
            Value::Bytes(b) => {
                if b.len() > size {
                    return None;
                }
                let mut image: Vec<Option<u8>> =
                    b.iter().map(|x| Some(*x)).collect();
                image.resize(size, None);
                Some(image)
            }
            Value::Str(s) => {
                let b = s.as_bytes();
                if b.len() > size {
                    return None;
                }
                let mut image: Vec<Option<u8>> =
                    b.iter().map(|x| Some(*x)).collect();
                image.resize(size, None);
                Some(image)
            }
            _ => None,
        }
    }

    /// Whether the position a resolved target denotes is a
    /// `MaybeUninit` slot's own position: the target's root is
    /// a `MaybeUninit` value, or a step on the way to the
    /// position enters one. The walk follows the same
    /// field-type table [`Self::target_denoted_ty`] uses. A
    /// byte-displaced or sub-slice step ends it — such a
    /// position is denominated in bytes, not in the slot's
    /// payload — as does a step whose type the table cannot
    /// follow before any union is entered.
    fn target_in_maybe_uninit_slot(
        &self,
        frames: &[Frame],
        target: &Resolved,
        projection: &[RefProj],
    ) -> bool {
        let root_ty = match target {
            Resolved::Place {
                frame_pos, local, ..
            } => frames
                .get(*frame_pos)
                .and_then(|f| self.program.get(&f.func))
                .and_then(|b| b.local_tys.get(*local))
                .cloned(),
            Resolved::Static { name, .. } => {
                self.program.static_tys.get(name).cloned()
            }
            Resolved::Alloc { id, .. } => self.alloc_ty(*id),
            Resolved::Value(..) => None,
        };
        let Some(mut ty) = root_ty else {
            return false;
        };
        let mut crossed = is_maybe_uninit_ty(&ty);
        let mut variant = 0usize;
        for step in projection {
            // A byte-denominated or synthetic step anywhere on
            // the way disqualifies the position, crossed or
            // not: it is not the payload's own position.
            if matches!(
                step,
                RefProj::ByteOffset(_)
                    | RefProj::Subslice { .. }
                    | RefProj::VecLen
            ) {
                return false;
            }
            if crossed {
                continue;
            }
            match step {
                RefProj::Field(i) | RefProj::UnionField { idx: i, .. } => {
                    let union = matches!(step, RefProj::UnionField { .. });
                    let Ty::Adt(name) = &ty else {
                        return false;
                    };
                    let name = name.clone();
                    let Some(next) = self.instance_field_ty(
                        &name,
                        &ty,
                        if union { 0 } else { variant },
                        *i,
                    ) else {
                        return false;
                    };
                    ty = next;
                    variant = 0;
                }
                RefProj::Index(i) => {
                    ty = match &ty {
                        Ty::Array(elem, _) => (**elem).clone(),
                        Ty::Tuple(ts) => match ts.get(*i) {
                            Some(t) => t.clone(),
                            None => return false,
                        },
                        _ => return false,
                    };
                }
                RefProj::Downcast(v) => {
                    variant = *v as usize;
                    continue;
                }
                RefProj::View(view_ty) => {
                    ty = view_ty.clone();
                }
                _ => return false,
            }
            if is_maybe_uninit_ty(&ty) {
                crossed = true;
            }
        }
        crossed
    }

    /// `elem` is the copy's element type when the call site knows
    /// it (both call paths take it from the pointer operands'
    /// declared types); with `None` the copy reads the element
    /// boundary off the values' shapes alone, as it did before the
    /// type was threaded through.
    /// The destination side of a byte-granular copy whose
    /// source read as one scalar tree (see
    /// `exec_copy_nonoverlapping`): the copy has already
    /// denominated the value's exact byte image through
    /// `tree_to_bytes`, so when the destination is a raw
    /// element block the bytes land in its guest memory at
    /// the byte position the target names -- the bare value
    /// is not re-denominated at the block's write paths,
    /// where its leaf widths cannot be recovered (a bucket
    /// copied out of a hash table at `(i32, i32)` would
    /// otherwise be re-priced at the platform word,
    /// overwriting the neighbouring bucket and recording a
    /// false element type, or demote the block outright).
    /// The tree's denominated type is recorded for the
    /// block when it has none: it is the type the copy
    /// itself just proved the bytes decode under, and the
    /// block's later displaced field reads denominate
    /// through it. `None` when the destination is not such
    /// a block, is handle-held (its fiction is the store
    /// the copy's value write must reach), or the position
    /// does not land inside the block.
    /// Whether a whole-value read at `target` would price
    /// its position by the allocation's recorded element
    /// denomination rather than by the byte position a
    /// byte-granular copy means: the target is a
    /// memory-resident raw element block, whose slots are
    /// byte positions for the copy's byte-denominated
    /// pointers, while `read_resolved` walks the block's
    /// element sequence at the recorded width. A tree read
    /// at such a position can land on a different element
    /// (or on the block's byte-priced tail regions) and
    /// still serialise as a plausible scalar tree, so a
    /// byte copy must not source its bytes from it.
    fn copy_probe_mispriced(&self, target: &Resolved) -> bool {
        let Resolved::Alloc { id, .. } = target else {
            return false;
        };
        self.is_elem_block(*id) && !self.alloc_is_handle_held(*id)
    }

    /// The `n` bytes a byte-granular copy moves out of a
    /// memory-resident raw block, read from the block's
    /// guest memory at the copy's own byte position (the
    /// position `copy_bytes_into_elem_block` writes to:
    /// a bare offset or index step denominates a byte
    /// position there). The block's bytes are the
    /// authoritative image of its content -- the codec is
    /// the only value/bytes path for a memory-resident
    /// block, and a byte copy moves bytes -- so they, not
    /// a whole-value read at a possibly element-priced
    /// position, denominate the transfer. `None` when the
    /// target is not such a block, the position does not
    /// resolve, or the span is not fully initialised (the
    /// caller's other paths judge those copies).
    fn copy_source_memory_bytes(
        &self,
        target: &Resolved,
        n: usize,
    ) -> Option<Vec<u8>> {
        let Resolved::Alloc { id, projection } = target else {
            return None;
        };
        let id = *id;
        if self.alloc_is_handle_held(id) {
            return None;
        }
        let info = self.alloc_entry(id)?;
        if !info.elem_block && !info.flat_bytes {
            return None;
        }
        let pos: u64 = match projection.as_slice() {
            [] => 0,
            [RefProj::ByteOffset(d)] if *d >= 0 => *d as u64,
            [RefProj::Index(k)] => *k as u64,
            _ => return None,
        };
        let addr = self.alloc_addrs.borrow().get(&id).copied()?;
        let mut buf = vec![0u8; n];
        let span = self
            .memory
            .borrow()
            .read_span(addr + pos, &mut buf)
            .ok()?;
        if matches!(span, Some(crate::interp::guestmem::InitSpan::AllInit)) {
            Some(buf)
        } else {
            None
        }
    }

    /// As `copy_source_memory_bytes`, but the span may
    /// contain uninitialised bytes: an element's byte
    /// image includes its type's padding, which no store
    /// initialises, so a bulk copy out of a raw block
    /// (a table's resize moving its buckets) spans holes
    /// by construction. Returns the bytes -- zeroes in
    /// the holes -- with the holes' mask, so the caller
    /// can return the destination's holes to the
    /// uninitialised state after the copy, keeping the
    /// copy's byte-and-init image exact.
    fn copy_source_memory_bytes_maybe(
        &self,
        target: &Resolved,
        n: usize,
    ) -> Option<(Vec<u8>, Vec<bool>)> {
        let Resolved::Alloc { id, projection } = target else {
            return None;
        };
        let id = *id;
        if self.alloc_is_handle_held(id) {
            return None;
        }
        let info = self.alloc_entry(id)?;
        if !info.elem_block && !info.flat_bytes {
            return None;
        }
        let pos: u64 = match projection.as_slice() {
            [] => 0,
            [RefProj::ByteOffset(d)] if *d >= 0 => *d as u64,
            [RefProj::Index(k)] => *k as u64,
            _ => return None,
        };
        let addr = self.alloc_addrs.borrow().get(&id).copied()?;
        let bytes = self
            .memory
            .borrow()
            .read_bytes_maybe(addr + pos, n as u64)
            .ok()?;
        let mut out = Vec::with_capacity(n);
        let mut init = Vec::with_capacity(n);
        for byte in bytes {
            init.push(byte.is_some());
            out.push(byte.unwrap_or(0));
        }
        Some((out, init))
    }

    /// The `n` bytes a byte-granular copy moves out of
    /// the storage a source target denotes, read from the
    /// target root's own byte image at the target's offset
    /// within it (see `value_byte_image` and
    /// `value_projection_byte_offset`): the sequence paths
    /// price the copy's units as elements of the sequence
    /// the source's projection spells -- a window into
    /// wider storage, or an element of one, denominates
    /// its units in the window's elements, so a byte unit
    /// inside an element has no sequence position and the
    /// copy stops at the sequence's length -- while the
    /// pointer the copy moves from denotes a position in
    /// the root storage, whose bytes the image composes.
    /// `None` when the root does not read, the target's
    /// offset or the root's image is not value-determined
    /// (a bare scalar leaf in a mixed aggregate, whose
    /// width is the type's to say, not the value's), a
    /// leaf on the way is uninitialised (the copy's own
    /// paths keep the uninitialised verdict), or the
    /// range leaves the root's image (a copy ranging past
    /// the storage keeps its error there).
    fn copy_source_root_bytes(
        &self,
        frames: &[Frame],
        target: &Resolved,
        n: usize,
    ) -> Option<Vec<u8>> {
        let (root, projection) = match target {
            Resolved::Place {
                frame_pos,
                local,
                projection,
            } => (
                self.read_resolved(
                    frames,
                    &Resolved::Place {
                        frame_pos: *frame_pos,
                        local: *local,
                        projection: Vec::new(),
                    },
                )
                .ok()?,
                projection,
            ),
            Resolved::Static { name, projection } => {
                (self.static_value(name).ok()?, projection)
            }
            Resolved::Alloc { id, projection } => {
                (self.alloc_value(*id)?, projection)
            }
            Resolved::Value(base, projection) => {
                (base.clone(), projection)
            }
        };
        let offset = Self::value_projection_byte_offset(&root, projection)?;
        let image = Self::value_byte_image(&root)?;
        image.get(offset..offset.checked_add(n)?).map(<[u8]>::to_vec)
    }

    /// The byte image of a stored value whose layout the
    /// value itself determines: byte arrays and the
    /// aggregates built from them, whose leaves in storage
    /// order are the value's bytes. A bare scalar leaf of
    /// a mixed aggregate has no value-determined width (a
    /// `u32` field's stored value does not say it spans
    /// four bytes), so such an aggregate declines, as
    /// does any value holding an uninitialised leaf.
    fn value_byte_image(value: &Value) -> Option<Vec<u8>> {
        fn byte_of(value: &Value) -> Option<u8> {
            match value {
                Value::Uint(b) if *b <= 0xFF => Some(*b as u8),
                Value::Int(b) if (0..=255).contains(b) => {
                    Some(*b as u8)
                }
                Value::Bool(b) => Some(u8::from(*b)),
                _ => None,
            }
        }
        if let Some(byte) = byte_of(value) {
            return Some(vec![byte]);
        }
        match value {
            Value::Tuple(items) | Value::Enum { fields: items, .. } => {
                // An all-byte aggregate is a byte array:
                // its image is its elements in order. A
                // mixed aggregate's image is the
                // concatenation of its fields' images, and
                // a bare scalar field has none of its own
                // (see the width note above).
                if items.iter().all(|item| byte_of(item).is_some()) {
                    items.iter().map(&byte_of).collect()
                } else {
                    let mut out = Vec::new();
                    for item in items {
                        if byte_of(item).is_some() {
                            return None;
                        }
                        out.extend(Self::value_byte_image(item)?);
                    }
                    Some(out)
                }
            }
            _ => None,
        }
    }

    /// The byte offset a projection denotes within the
    /// byte image of the value it projects into (see
    /// `value_byte_image`): the fields and elements
    /// before the denoted position contribute their
    /// images' lengths. `None` when a step's displacement
    /// the values do not determine -- a step other than a
    /// field, element, window or final byte displacement,
    /// or a sibling with no byte image.
    fn value_projection_byte_offset(
        value: &Value,
        projection: &[RefProj],
    ) -> Option<usize> {
        let elem_image_len = |items: &[Value]| -> Option<usize> {
            let len = Self::value_byte_image(items.first()?)?.len();
            if items.iter().any(|item| {
                Self::value_byte_image(item)
                    .is_none_or(|image| image.len() != len)
            }) {
                return None;
            }
            Some(len)
        };
        let mut offset = 0usize;
        let mut current = value;
        let mut window_base = 0usize;
        for (at, step) in projection.iter().enumerate() {
            match step {
                RefProj::Field(i) => {
                    if window_base != 0 {
                        return None;
                    }
                    let fields = match current {
                        Value::Tuple(items) => items,
                        Value::Enum { fields, .. } => fields,
                        _ => return None,
                    };
                    for field in fields.iter().take(*i) {
                        offset += Self::value_byte_image(field)?.len();
                    }
                    current = fields.get(*i)?;
                }
                RefProj::Index(k) => {
                    let Value::Tuple(items) = current else {
                        return None;
                    };
                    let len = elem_image_len(items)?;
                    offset += k.checked_mul(len)?;
                    current = items.get(window_base + k)?;
                    window_base = 0;
                }
                RefProj::Subslice {
                    offset: start, ..
                } => {
                    let Value::Tuple(items) = current else {
                        return None;
                    };
                    let len = elem_image_len(items)?;
                    if *start > items.len() {
                        return None;
                    }
                    offset += start.checked_mul(len)?;
                    window_base = *start;
                }
                RefProj::Downcast(v) => {
                    match current {
                        Value::Enum { variant, .. }
                            if *variant == *v =>
                        {
                            window_base = 0;
                        }
                        _ => return None,
                    }
                }
                RefProj::ByteOffset(d) => {
                    if at + 1 != projection.len() || *d < 0 {
                        return None;
                    }
                    offset += usize::try_from(*d).ok()?;
                }
                _ => return None,
            }
        }
        Some(offset)
    }

    /// As `copy_bytes_into_elem_block`, reporting the byte
    /// position the image landed at alongside the outcome.
    fn copy_bytes_into_elem_block_at(
        &self,
        dst_target: &Resolved,
        tree: &Value,
        bytes: &[u8],
    ) -> Option<(u64, InterpResult<()>)> {
        let pos = match dst_target {
            Resolved::Alloc { projection, .. } => match projection.as_slice() {
                [] => Some(0u64),
                [RefProj::ByteOffset(d)] if *d >= 0 => Some(*d as u64),
                [RefProj::Index(k)] => Some(*k as u64),
                _ => None,
            },
            _ => None,
        }?;
        self.copy_bytes_into_elem_block(dst_target, tree, bytes)
            .map(|done| (pos, done))
    }

    fn copy_bytes_into_elem_block(
        &self,
        dst_target: &Resolved,
        tree: &Value,
        bytes: &[u8],
    ) -> Option<InterpResult<()>> {
        let Resolved::Alloc { id, projection } = dst_target else {
            return None;
        };
        let id = *id;
        if !self.is_elem_block(id) || self.alloc_is_handle_held(id) {
            return None;
        }
        // The copy is byte-granular, so the target's lone
        // step denominates a byte position in either form.
        let pos: u64 = match projection.as_slice() {
            [] => 0,
            [RefProj::ByteOffset(d)] if *d >= 0 => *d as u64,
            [RefProj::Index(k)] => *k as u64,
            _ => return None,
        };
        let extent = self
            .alloc_entry(id)
            .map(|info| info.size)
            .unwrap_or(0);
        if pos + bytes.len() as u64 > extent {
            return None;
        }
        let addr = self.alloc_addrs.borrow().get(&id).copied()?;
        // A copy landing at the block's base denominates
        // the block's elements with its tree's type; a
        // copy into a later region (a raw table's control
        // bytes cloned into their mirror at the block's
        // tail is the standing example) denominates only
        // the bytes it touches -- recording its byte type
        // as the block's element type would misprice
        // every element access that trusts the record.
        if pos == 0 && self.alloc_ty(id).is_none() {
            if let Some(t) = Self::scalar_tree_ty(tree, bytes.len()) {
                self.record_alloc_ty(id, t);
            }
        }
        // A copy of exactly one element at any position
        // denominates the block's elements with its
        // tree's type as well (a growth's rehash copies
        // its buckets one by one into the new block at
        // their byte positions): the tree's type prices
        // at exactly the copied span, which a byte copy
        // (a control region's mirror clone, whose tree
        // denominates a single byte, or a wider span of
        // them) never does. Without the record the block
        // keeps no element type, and a later untyped
        // byte-displaced probe read at a bucket position
        // has no denomination but the byte there -- the
        // bucket's first byte read back as its key.
        if self.alloc_ty(id).is_none() {
            if let Some(t) = Self::scalar_tree_ty(tree, bytes.len()) {
                if bytes.len() > 1
                    && self.ty_size_full(&t)
                        == Some(bytes.len() as u64)
                {
                    self.record_alloc_ty(id, t);
                }
            }
        }
        let mut mem = self.memory.borrow_mut();
        Some(mem.write_bytes(addr + pos, bytes))
    }

    /// The type a scalar tree denominates when serialised
    /// to exactly `total` bytes (the denomination
    /// `tree_to_bytes` proves): every leaf shares one
    /// width, `total * 8 / leaf_count` bits, and one kind.
    /// `None` for a shape with no such denomination -- a
    /// mixed tree, a non-scalar leaf, an ADT structure the
    /// model cannot name as a type from a value alone, or
    /// a width the model does not store.
    fn scalar_tree_ty(value: &Value, total: usize) -> Option<Ty> {
        fn leaves(value: &Value, out: &mut Vec<Value>) -> Option<()> {
            match value {
                Value::Tuple(items) => {
                    for item in items {
                        leaves(item, out)?;
                    }
                    Some(())
                }
                Value::Enum { fields, .. } => {
                    for field in fields {
                        leaves(field, out)?;
                    }
                    Some(())
                }
                Value::Int(_)
                | Value::Uint(_)
                | Value::Float(_)
                | Value::Bool(_) => {
                    out.push(value.clone());
                    Some(())
                }
                _ => None,
            }
        }
        let mut flat = Vec::new();
        leaves(value, &mut flat)?;
        let count = flat.len() as u32;
        if count == 0 || (total as u32).checked_mul(8)? % count != 0 {
            return None;
        }
        let width = total as u32 * 8 / count;
        let first = &flat[0];
        if !flat.iter().all(|leaf| {
            matches!(
                (first, leaf),
                (Value::Int(_), Value::Int(_))
                    | (Value::Uint(_), Value::Uint(_))
                    | (Value::Float(_), Value::Float(_))
                    | (Value::Bool(_), Value::Bool(_))
            )
        }) {
            return None;
        }
        fn build(value: &Value, width: u32) -> Option<Ty> {
            match value {
                Value::Int(_) => Some(Ty::Int(match width {
                    8 => crate::ir::IntTy::I8,
                    16 => crate::ir::IntTy::I16,
                    32 => crate::ir::IntTy::I32,
                    64 => crate::ir::IntTy::I64,
                    128 => crate::ir::IntTy::I128,
                    _ => return None,
                })),
                Value::Uint(_) => Some(Ty::Uint(match width {
                    8 => crate::ir::UintTy::U8,
                    16 => crate::ir::UintTy::U16,
                    32 => crate::ir::UintTy::U32,
                    64 => crate::ir::UintTy::U64,
                    128 => crate::ir::UintTy::U128,
                    _ => return None,
                })),
                Value::Float(_) => Some(Ty::Float(match width {
                    32 => crate::ir::FloatTy::F32,
                    64 => crate::ir::FloatTy::F64,
                    _ => return None,
                })),
                Value::Bool(_) => {
                    if width == 8 {
                        Some(Ty::Bool)
                    } else {
                        None
                    }
                }
                Value::Tuple(items) => Some(Ty::Tuple(
                    items
                        .iter()
                        .map(|item| build(item, width))
                        .collect::<Option<Vec<_>>>()?,
                )),
                Value::Enum { .. } => None,
                _ => None,
            }
        }
        build(value, width)
    }

    /// Whether a bulk copy's source target denotes one
    /// element of a sequence whose later slots hold real
    /// values: the target's trailing element step (an
    /// index step, or a sub-slice step, ahead of any
    /// whole-value entry steps) enters a sequence value
    /// with a non-uninitialised slot past the entered
    /// position. The scalar-packed reading of the base
    /// (see `packed_scalar_elems`) presumes the base's
    /// storage holds the whole sequence -- the packed
    /// form's own evidence, judged over the value's
    /// slots by `packed_scalar_form` -- and a lone
    /// element's storage bytes past its own width are
    /// its sign extension or its wider value's high
    /// bytes, not packed siblings: a byte copy out of a
    /// plain array's first element unpacked the
    /// element's two's-complement word over the whole
    /// range that way, and every later element read as
    /// the first element's second byte. A target that
    /// denotes the whole sequence, a sequence whose
    /// later slots are all uninitialised (the packed
    /// form's standing shape), and a head that does not
    /// read as a sequence value all answer false.
    fn copy_source_has_real_siblings(
        &self,
        frames: &[Frame],
        target: &Resolved,
    ) -> bool {
        let projection = match target {
            Resolved::Place { projection, .. }
            | Resolved::Static { projection, .. }
            | Resolved::Alloc { projection, .. }
            | Resolved::Value(_, projection) => projection.as_slice(),
        };
        // Peel the whole-value entry steps the element
        // step may carry (see `seq_element_target`).
        let mut at = projection.len();
        while at > 0 {
            match projection[at - 1] {
                RefProj::Field(0)
                | RefProj::Downcast(_)
                | RefProj::View(_) => at -= 1,
                _ => break,
            }
        }
        let (head_len, entered) = match projection[..at].last() {
            Some(RefProj::Index(k)) => (at - 1, *k),
            Some(RefProj::Subslice { offset, .. }) => (at - 1, *offset),
            _ => return false,
        };
        let head = match target {
            Resolved::Place {
                frame_pos, local, ..
            } => Resolved::Place {
                frame_pos: *frame_pos,
                local: *local,
                projection: projection[..head_len].to_vec(),
            },
            Resolved::Static { name, .. } => Resolved::Static {
                name: name.clone(),
                projection: projection[..head_len].to_vec(),
            },
            Resolved::Alloc { id, .. } => Resolved::Alloc {
                id: *id,
                projection: projection[..head_len].to_vec(),
            },
            Resolved::Value(base, _) => Resolved::Value(
                base.clone(),
                projection[..head_len].to_vec(),
            ),
        };
        let Ok(head_value) = self.read_resolved(frames, &head) else {
            return false;
        };
        match head_value {
            Value::Tuple(items) => items.get(entered + 1..).is_some_and(|rest| {
                rest.iter().any(|item| *item != Value::Uninit)
            }),
            Value::Bytes(bytes) => bytes.len() > entered + 1,
            Value::Str(text) => text.len() > entered + 1,
            _ => false,
        }
    }

    pub(crate) fn exec_copy_nonoverlapping(
        &self,
        frames: &mut Vec<Frame>,
        src_value: Value,
        dst_value: Value,
        count_value: Value,
        elem: Option<&Ty>,
    ) -> InterpResult<()> {
                let n = match count_value {
                    Value::Uint(n) => usize::try_from(n).map_err(|_| {
                        InterpError::type_mismatch(
                            "copy_nonoverlapping count",
                            "count that fits in usize",
                            format!("{n}"),
                        )
                    })?,
                    Value::Int(n) if n >= 0 => n as usize,
                    other => {
                        return Err(InterpError::type_mismatch(
                            "copy_nonoverlapping count",
                            "unsigned integer",
                            other.kind_name(),
                        ))
                    }
                };
                if n == 0 {
                    // A zero-count copy touches no memory: the
                    // pointers are never dereferenced, so even a
                    // null or dangling pointer is a legal operand.
                    return Ok(());
                }
                if let Some(elem) = elem {
                    if self.ty_size_full(elem) == Some(0) {
                        // A copy of zero-sized elements moves no
                        // bytes whatever the count: neither pointer
                        // is dereferenced, exactly as the native
                        // intrinsic leaves both untouched. The
                        // null pointers a zero-sized
                        // copy_nonoverlapping passes -- and the
                        // copies inside ptr::swap of a zero-sized
                        // type -- are the canonical shapes.
                        return Ok(());
                    }
                }
                let src_target = self.deref_value(frames, &src_value)?;
                let dst_target = self.deref_value(frames, &dst_value)?;
                // Snapshot the source elements before writing: the
                // intrinsic's contract is that the ranges do not
                // overlap, and the snapshot keeps the copy exact
                // element-for-element either way. A pointer in this
                // model denotes either an aggregate (an array place,
                // a fat pointer's base) whose elements are indexed, or
                // a single element, which a count of 1 copies directly
                // and larger counts continue at its siblings (the
                // sequence access in `read_seq_at` / `write_seq_at`).
                // A byte-granular copy whose other end is one
                // structured scalar value — the byte copy an
                // unaligned vector load/store lowers to, filling
                // or draining a vector local — moves the bytes
                // through the value's leaf structure: the
                // indexed access cannot address a vector value's
                // bytes (it would walk the storage array's lanes
                // as elements). Only whole structured values are
                // rerouted; every other shape keeps the element
                // path below. The reroute is only for copies
                // whose elements are bytes: when the element type
                // is known and is not a byte type, the count
                // counts elements, and a structured element value
                // at either end is one of the elements being
                // copied -- treating it as a byte tree would
                // patch the first element with the following
                // elements' leading bytes and drop the rest (the
                // shifted tail of a `Vec::insert` of one-field
                // wrapper elements).
                let byte_granular = match elem {
                    None => true,
                    Some(ty) => matches!(
                        ty,
                        Ty::Uint(UintTy::U8) | Ty::Int(IntTy::I8)
                    ),
                };
                // The exact byte image the byte-granular path
                // below computes for this copy, kept when no
                // branch there consumes the copy: the element
                // path's snapshot denominates from it when the
                // source base is a bare scalar (see the
                // snapshot below).
                let mut byte_image: Option<Vec<u8>> = None;
                if n > 1 && byte_granular {
                    // A memory-resident raw block source gives
                    // up its bytes directly (see
                    // `copy_source_memory_bytes`): the block's
                    // recorded element denomination must not
                    // reprice the copy's byte position, the
                    // divergence that let a raw table's resize
                    // copy its control region over a bucket.
                    let src_mem_bytes =
                        self.copy_source_memory_bytes(&src_target, n);
                    // A span the strict read refuses for
                    // its uninitialised holes (an element's
                    // padding) still copies byte-exactly
                    // between two raw blocks: the bytes move
                    // with their holes, and the holes are
                    // returned to uninitialised at the
                    // destination after the write.
                    let (src_mem_bytes, src_mem_holes) =
                        match (src_mem_bytes, &src_target, &dst_target) {
                            (None, Resolved::Alloc { .. }, Resolved::Alloc { .. }) => {
                                match self.copy_source_memory_bytes_maybe(
                                    &src_target,
                                    n,
                                ) {
                                    Some((bytes, init)) => {
                                        (Some(bytes), Some(init))
                                    }
                                    None => (None, None),
                                }
                            }
                            (bytes, _, _) => (bytes, None),
                        };
                    let dst_tree = if self.copy_probe_mispriced(&dst_target) {
                        None
                    } else {
                        self.read_resolved(frames, &dst_target)
                            .ok()
                            .filter(|v| is_scalar_tree(v))
                    };
                    let src_tree = if dst_tree.is_none()
                        && src_mem_bytes.is_none()
                        && !self.copy_probe_mispriced(&src_target)
                    {
                        self.read_resolved(frames, &src_target)
                            .ok()
                            .filter(|v| is_scalar_tree(v))
                    } else {
                        None
                    };
                    if dst_tree.is_some()
                        || src_tree.is_some()
                        || src_mem_bytes.is_some()
                    {
                        let bytes = match &src_tree {
                            Some(tree) => tree_to_bytes(tree, n),
                            None if src_mem_bytes.is_some() => {
                                src_mem_bytes.clone()
                            }
                            None => {
                                // The source's units as bytes: a
                                // unit can be a one-field wrapper
                                // over the byte (a control byte's
                                // tag in a raw block), which the
                                // byte view unwraps.
                                fn seq_byte(value: &Value) -> Option<u8> {
                                    match value {
                                        Value::Uint(b) if *b <= 0xFF => Some(*b as u8),
                                        Value::Int(b) if (0..=255).contains(b) => {
                                            Some(*b as u8)
                                        }
                                        Value::Enum { fields, .. } if fields.len() == 1 => {
                                            seq_byte(&fields[0])
                                        }
                                        _ => None,
                                    }
                                }
                                let mut bytes = Vec::with_capacity(n);
                                let mut all_bytes = true;
                                for i in 0..n {
                                    match self.read_seq_at_with_elem(frames, &src_target, i, elem) {
                                        Ok(v) => match seq_byte(&v) {
                                            Some(b) => bytes.push(b),
                                            None => {
                                                all_bytes = false;
                                                break;
                                            }
                                        },
                                        _ => {
                                            all_bytes = false;
                                            break;
                                        }
                                    }
                                }
                                if all_bytes {
                                    Some(bytes)
                                } else {
                                    None
                                }
                            }
                        };
                        // A source the sequence reads cannot
                        // price -- a window into wider storage
                        // spells the target as an element of
                        // the window, so a byte unit inside the
                        // element has no sequence position --
                        // still gives up its bytes from the
                        // storage the pointer denotes: the
                        // source root's own byte image at the
                        // target's offset within it, which the
                        // copy's range is judged against.
                        let mut bytes_from_root_image = false;
                        let bytes = match bytes {
                            Some(bytes) => Some(bytes),
                            None => match self.copy_source_root_bytes(
                                frames, &src_target, n,
                            ) {
                                Some(bytes) => {
                                    bytes_from_root_image = true;
                                    Some(bytes)
                                }
                                None => None,
                            },
                        };
                        if let Some(bytes) = bytes {
                            if let Some(tree) = &dst_tree {
                                if let Some(patched) = byte_patch_tree(tree, &bytes) {
                                    self.write_resolved(frames, &dst_target, patched)?;
                                    return Ok(());
                                }
                            }
                            // A raw element block destination
                            // takes the byte image itself,
                            // whatever denominated the source:
                            // the bytes are exact by
                            // construction on every path that
                            // reaches here (a serialised tree,
                            // the block's own memory image, or
                            // the per-unit sequence reads).
                            if src_tree.is_none() {
                                let marker = Value::Bytes(bytes.clone());
                                if let Some((pos, done)) = self
                                    .copy_bytes_into_elem_block_at(
                                        &dst_target, &marker, &bytes,
                                    )
                                {
                                    // The copy denominates the
                                    // destination block: a verbatim
                                    // image of whole elements of the
                                    // source block's recorded element
                                    // type, landing at an element
                                    // boundary, names that type as
                                    // the destination's element type
                                    // when the destination has none on
                                    // record -- the denomination the
                                    // tree-carrying copy path used to
                                    // record from the source tree, and
                                    // the one the table's own later
                                    // element writes are judged by.
                                    if done.is_ok() {
                                        if let Some(init) = &src_mem_holes {
                                            if let Resolved::Alloc {
                                                id: dst_id,
                                                ..
                                            } = &dst_target
                                            {
                                                if let Some(dst_addr) = self
                                                    .alloc_addrs
                                                    .borrow()
                                                    .get(dst_id)
                                                    .copied()
                                                {
                                                    let mut mem =
                                                        self.memory
                                                            .borrow_mut();
                                                    let mut run: Option<
                                                        u64,
                                                    > = None;
                                                    for (off, is_init) in
                                                        init.iter()
                                                            .enumerate()
                                                    {
                                                        let at = pos
                                                            + off as u64;
                                                        match (
                                                            is_init, run,
                                                        ) {
                                                            (false, None) => {
                                                                run =
                                                                    Some(at);
                                                            }
                                                            (true, Some(
                                                                start,
                                                            )) => {
                                                                let _ = mem
                                                                    .mark_uninit(
                                                                        dst_addr
                                                                            + start,
                                                                        at - start,
                                                                    );
                                                                run = None;
                                                            }
                                                            _ => {}
                                                        }
                                                    }
                                                    if let Some(start) =
                                                        run
                                                    {
                                                        let _ = mem
                                                            .mark_uninit(
                                                                dst_addr
                                                                    + start,
                                                                pos + init
                                                                    .len()
                                                                    as u64
                                                                    - start,
                                                            );
                                                    }
                                                }
                                            }
                                        }
                                        if let (
                                            Resolved::Alloc { id: src_id, .. },
                                            Resolved::Alloc { id: dst_id, .. },
                                        ) = (&src_target, &dst_target)
                                        {
                                            if self.alloc_ty(*dst_id).is_none() {
                                                if let Some(t) =
                                                    self.alloc_ty(*src_id)
                                                {
                                                    if let Some(size) = self
                                                        .ty_size_full(&t)
                                                    {
                                                        if size > 0
                                                            && (bytes.len()
                                                                as u64)
                                                                % size
                                                                == 0
                                                            && pos % size == 0
                                                        {
                                                            self.record_alloc_ty(
                                                                *dst_id,
                                                                t.clone(),
                                                            );
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    return done;
                                }
                            }
                            if let Some(tree) = &src_tree {
                                // The copy moves exactly the source
                                // value's bytes (`tree_to_bytes`
                                // only succeeds at the value's own
                                // length): write the value itself as
                                // one slot. Writing its bytes one by
                                // one would shred the structured
                                // value into byte slots that a later
                                // whole-value read cannot reassemble
                                // (a hash table's resize copying its
                                // buckets byte-granularly).
                                let tree = tree.clone();
                                // A raw element block destination
                                // takes the byte image itself: the
                                // copy has already denominated it
                                // exactly, and the bare value's leaf
                                // widths cannot be re-derived at
                                // the block's write paths (see
                                // `copy_bytes_into_elem_block`).
                                if let Some(done) = self
                                    .copy_bytes_into_elem_block(
                                        &dst_target, &tree, &bytes,
                                    )
                                {
                                    return done;
                                }
                                // The one-slot write presumes the
                                // target denotes the whole value's
                                // own position. A target whose
                                // projection ends in a step into a
                                // sequence or a byte displacement
                                // denotes an element position
                                // instead -- the base of the slice
                                // field a counted handle's bulk
                                // copy fills, whose pointer the
                                // projection spells with the
                                // field's first element -- and the
                                // tree is the whole source
                                // sequence, not that element:
                                // storing it as the element wraps
                                // the sequence in a one-element
                                // sequence of its own, so the
                                // field's length prices as one and
                                // its element reads meet the
                                // sequence where the element type
                                // belongs. Such a copy belongs to
                                // the element path below, whose
                                // sequence writes denominate the
                                // base target by its elements.
                                let dst_projection = match &dst_target {
                                    Resolved::Place { projection, .. }
                                    | Resolved::Static {
                                        projection, ..
                                    }
                                    | Resolved::Alloc { projection, .. }
                                    | Resolved::Value(_, projection) => {
                                        projection.as_slice()
                                    }
                                };
                                if !matches!(
                                    dst_projection.last(),
                                    Some(
                                        RefProj::Index(_)
                                            | RefProj::Subslice { .. }
                                            | RefProj::ByteOffset(_)
                                            | RefProj::VecLen
                                    )
                                ) {
                                    self.write_resolved(
                                        frames,
                                        &dst_target,
                                        tree,
                                    )?;
                                    return Ok(());
                                }
                            }
                            if bytes_from_root_image {
                                // The bytes came from the
                                // source root's own image (see
                                // `copy_source_root_bytes`):
                                // a partial image of a wider
                                // value, which no structured
                                // consumer above denominates
                                // (the one-slot write stores
                                // whole values, the block write
                                // whole elements). The copy is
                                // priced in bytes, so the
                                // destination takes the bytes
                                // as its own byte units.
                                for (i, byte) in bytes.iter().enumerate() {
                                    self.write_seq_at_with_elem(
                                        frames,
                                        &dst_target,
                                        i,
                                        Value::Uint(u128::from(*byte)),
                                        elem,
                                    )?;
                                }
                                return Ok(());
                            }
                            byte_image = Some(bytes);
                        }
                    }
                }
                let aggregate = |v: &Value| {
                    matches!(
                        v,
                        Value::Tuple(_) | Value::FatRef { .. } | Value::Bytes(_) | Value::Str(_)
                    )
                };
                let src_base = self.read_bulk_base(frames, &src_target, elem)?;
                if n > 1 && byte_granular {
                    // A byte copy over an array-shaped
                    // destination whose elements are wider than
                    // a byte (see `byte_copy_into_array`): the
                    // transfer denominates in bytes over the
                    // array value's own slots, which the element
                    // paths below cannot express.
                    if let Some(result) = self.byte_copy_into_array(
                        frames,
                        &src_target,
                        &src_base,
                        &dst_target,
                        n,
                        elem,
                    ) {
                        result?;
                        return Ok(());
                    }
                }
                // The elements are values of the element type. When
                // that type is known and the value found at the
                // source IS one element -- possibly inside a
                // one-field wrapper, since a pointer into a
                // transparent wrapper names the wrapper place, whose
                // only field is the pointee at that address -- the
                // first element is that value, not the first lane
                // of it. (This is the shape `Simd::load`'s copy
                // has: the element is an array, and the source is
                // the array itself.) Without a known element type
                // the shape rule applies: a non-aggregate source is
                // one element, an aggregate source is indexed.
                // A `MaybeUninit` element is the union value
                // over its storage (see `maybe_uninit_form`):
                // the base denotes one element unless it is a
                // sequence of them, and the element the copy
                // moves is the union form of the content found,
                // never the bare payload the wrapper judgement
                // below peels off for transparent one-field
                // structs -- peeling a union loses the form its
                // own readers (the union field read behind
                // `assume_init`, the whole-place move) require.
                let mu_elem = matches!(elem, Some(ty) if is_maybe_uninit_ty(ty));
                // A union place whose payload holds a raw
                // storage array (a `MaybeUninit` temporary
                // buffer, as in slice rotation) is a sequence
                // buffer, not one element: its stored form is
                // an enum value, which the single-element
                // judgements on both sides would otherwise take
                // for an element and read / replace whole.
                let src_projection = match &src_target {
                    Resolved::Place { projection, .. }
                    | Resolved::Static { projection, .. }
                    | Resolved::Alloc { projection, .. }
                    | Resolved::Value(_, projection) => projection.clone(),
                };
                let src_union_buffer = self
                    .union_storage_descent(frames, &src_target, &src_projection, elem)?
                    .is_some();
                let src_single = !src_union_buffer
                    && match elem {
                        Some(_) if mu_elem => {
                            !aggregate(&src_base)
                                && !matches!(src_base, Value::SparseVec { .. })
                        }
                        Some(ty) => {
                            value_fits_ty(self.copy_unwrap(&src_base), ty)
                        }
                        None => n == 1 && !aggregate(&src_base),
                    };
                // A source array holding the scalar-packed
                // form (see `packed_scalar_bytes`): its elements
                // are the packed scalar's bytes, which neither
                // the single-element reading nor the indexed
                // access can take apart (the indexed slots past
                // the first are the uninitialised slots the form
                // packs over).
                let packed_elems = elem.and_then(|e| {
                    // The packed reading presumes the
                    // base's storage holds the whole
                    // sequence (see `packed_scalar_elems`):
                    // a base that is one element of a
                    // sequence with real later slots is
                    // read by the indexed snapshot instead,
                    // whose elements those slots are.
                    if self.copy_source_has_real_siblings(frames, &src_target) {
                        None
                    } else {
                        self.packed_scalar_elems(&src_base, e, n)
                    }
                });
                // Whether the first element's snapshot was
                // peeled out of a wrapper the source pointer
                // names (see `copy_snapshot_first`): only a
                // peeled element is ever rewrapped at the
                // destination; an element the source denotes
                // directly is stored as it stands.
                let mut first_peeled = true;
                // A bare-scalar source base under a multi-byte
                // copy: the scalar is the packed storage of the
                // copy's first elements (a counted handle's
                // byte copy out of a boxed scalar reads the
                // pointee whole, denominated in its own wider
                // element), but the value carries no width, so
                // neither the packed-form evidence above nor
                // the single-element judgement below can price
                // it as more than one element of the copy's
                // type -- the snapshot would read the following
                // elements out of the source position's own
                // denomination and run off its end. The byte
                // path already denominated this copy exactly
                // (a memory block's image, a tree's
                // serialisation): denominate the elements from
                // that image instead.
                let image_elems = match (&byte_image, elem) {
                    (Some(image), Some(ty))
                        if matches!(
                            src_base,
                            Value::Uint(_)
                                | Value::Int(_)
                                | Value::Float(_)
                                | Value::Bool(_)
                        ) =>
                    {
                        self.ty_size(ty).and_then(|size| {
                            let es = usize::try_from(size).ok()?;
                            if es == 0 || image.len() != n.checked_mul(es)? {
                                return None;
                            }
                            let mut out = Vec::with_capacity(n);
                            for i in 0..n {
                                out.push(scalar_elem_from_bytes(
                                    ty,
                                    &image[i * es..(i + 1) * es],
                                )?);
                            }
                            Some(out)
                        })
                    }
                    (Some(image), None)
                        if matches!(
                            src_base,
                            Value::Uint(_)
                                | Value::Int(_)
                                | Value::Float(_)
                                | Value::Bool(_)
                        ) && image.len() == n =>
                    {
                        Some(
                            image
                                .iter()
                                .map(|b| Value::Uint(u128::from(*b)))
                                .collect(),
                        )
                    }
                    _ => None,
                };
                let elems: Vec<Value> = if let Some(packed) = packed_elems {
                    packed
                } else if let Some(image_elems) = image_elems {
                    image_elems
                } else if src_single {
                    let mut elems = Vec::with_capacity(n);
                    if mu_elem {
                        elems.push(maybe_uninit_form(src_base.clone()));
                        for i in 1..n {
                            let unit = self.read_seq_at_with_elem(frames, &src_target, i, elem)?;
                            elems.push(maybe_uninit_form(unit));
                        }
                    } else {
                        let (first, peeled) = match elem {
                            Some(ty) => {
                                self.copy_snapshot_first(frames, &src_target, &src_base, ty)
                            }
                            None => (self.copy_unwrap(&src_base).clone(), true),
                        };
                        first_peeled = peeled;
                        elems.push(first);
                        for i in 1..n {
                            let unit =
                                self.read_seq_at_with_elem(frames, &src_target, i, elem)?;
                            elems.push(self.copy_denominate(unit, elem));
                        }
                    }
                    elems
                } else {
                    let mut elems = Vec::with_capacity(n);
                    for i in 0..n {
                        // A unit of the source range that was
                        // never written copies as uninit: a
                        // byte-granular copy over a raw block
                        // spans model slots that carry no value
                        // (the block's element occupies one slot;
                        // its byte size counts the rest).
                        let unit = match self.read_seq_at_with_elem(frames, &src_target, i, elem) {
                            Ok(v) => v,
                            Err(InterpError::UninitializedRead { .. }) => Value::Uninit,
                            Err(e) => return Err(e),
                        };
                        let unit = if mu_elem {
                            maybe_uninit_form(unit)
                        } else {
                            self.copy_denominate(unit, elem)
                        };
                        elems.push(unit);
                    }
                    elems
                };
                // The destination, mirroring the source: with a
                // known element type it denotes one element when
                // the value found there is not an aggregate of
                // elements (a wrapper place being filled, a scalar
                // place, an element-shaped aggregate itself). An
                // unreadable (not yet written) destination is a
                // buffer being filled: the indexed path is the one
                // that can create its elements — with one
                // exception, judged below: a count of one carrying
                // a whole value into a destination that holds no
                // live content fills that destination whole.
                let dst_current = self.read_resolved(frames, &dst_target).ok();
                let dst_projection = match &dst_target {
                    Resolved::Place { projection, .. }
                    | Resolved::Static { projection, .. }
                    | Resolved::Alloc { projection, .. }
                    | Resolved::Value(_, projection) => projection.clone(),
                };
                let dst_union_buffer = self
                    .union_storage_descent(frames, &dst_target, &dst_projection, elem)?
                    .is_some();
                // The unwritten whole-value destination: the
                // count is one, the element is a whole value
                // (anything but a leaf scalar), and the
                // destination holds no live content — its stored
                // form is entirely uninitialised, or it cannot be
                // read at all. That is a fresh slot being filled
                // whole: the `MaybeUninit` temporary behind
                // `Simd::load` and `Simd::to_array`, whose payload
                // storage is denominated in the payload's own
                // slots (an array payload's slot reads back as a
                // tuple of uninitialised elements, so the stored
                // form fits no element type and the judgement
                // above declines). Writing the element as slot
                // zero of a fresh sequence instead wraps it in a
                // one-element tuple beside an uninitialised slot,
                // a form no consumer denominates as the element.
                // A leaf-scalar element keeps the indexed path: a
                // byte copy into an uninitialised array place
                // replaces one slot of a sequence position, not
                // the position whole. And the destination must be
                // a `MaybeUninit` slot's own position: an element
                // position inside a live buffer can hold an
                // entirely uninitialised slot too (a sort scratch
                // buffer's unwritten element, whose buffer reads
                // back as a tuple of uninitialised wrapper forms),
                // and its write belongs to the sequence machinery
                // that knows the position's displacement. The
                // storage found at the position must also be the
                // element's own storage: a slot's payload storage
                // has exactly the element's slot count, while a
                // sequence position's storage holds every
                // element's slots (a scratch array of 48 strings
                // against the one string being written).
                let unwritten_single = n == 1
                    && self.target_in_maybe_uninit_slot(
                        frames,
                        &dst_target,
                        &dst_projection,
                    )
                    && match (elems.first(), &dst_current) {
                        (Some(first), Some(cur)) => {
                            !is_leaf_scalar(first)
                                && match cur {
                                    Value::Tuple(items) => {
                                        value_all_uninit(cur)
                                            && items.len()
                                                == leaf_slot_count(
                                                    first,
                                                )
                                    }
                                    _ => value_all_uninit(cur),
                                }
                        }
                        (Some(first), None) => {
                            !is_leaf_scalar(first)
                        }
                        _ => false,
                    };
                let dst_single = match elem {
                    Some(ty) => match &dst_current {
                        Some(cur) => {
                            !dst_union_buffer
                                && (!aggregate(cur)
                                    || value_fits_ty(
                                        self.copy_unwrap(cur),
                                        ty,
                                    )
                                    || unwritten_single)
                        }
                        None => !dst_union_buffer && unwritten_single,
                    },
                    None => {
                        let dst_aggregate = dst_current
                            .as_ref()
                            .map(|v| aggregate(v))
                            .unwrap_or(true);
                        n == 1 && !dst_aggregate
                    }
                };
                // A byte-granular copy whose snapshot is one
                // whole value followed by uninitialised units:
                // the source position holds exactly one value,
                // denominated in a wider form than the copy's
                // bytes (a counted handle's `from_box_in`
                // byte-copying a boxed string into the handle's
                // value field), so the first unit read is the
                // value itself and every byte past it reads as
                // uninitialised -- there are no further elements
                // at the position. Writing the snapshot as
                // elements would store the value at element
                // zero and uninitialised bytes over the rest of
                // the destination slot, a form no reader
                // denominates as the value. When the
                // destination is itself a whole-value position
                // holding no live content, the copy is a
                // whole-value move: store the value as it
                // stands. A live buffer's element position is
                // excluded by the projection test (its trailing
                // step names an element), and a snapshot whose
                // first unit is a leaf or a peeled part of the
                // base by the equality test.
                if byte_granular
                    && n > 1
                    && !matches!(
                        dst_projection.last(),
                        Some(
                            RefProj::Index(_)
                                | RefProj::Subslice { .. }
                                | RefProj::ByteOffset(_)
                                | RefProj::VecLen
                        )
                    )
                    && match &dst_current {
                        None => true,
                        Some(cur) => value_all_uninit(cur),
                    }
                    && elems.len() == n
                    && elems.first() == Some(&src_base)
                    && !is_leaf_scalar(&src_base)
                    && elems[1..]
                        .iter()
                        .all(|e| matches!(e, Value::Uninit))
                {
                    self.write_resolved(frames, &dst_target, src_base.clone())?;
                    return Ok(());
                }
                // The element writes below denominate by the
                // destination block's recorded type (see
                // `alloc_element_write`): a copy that knows
                // its element type into an element block with
                // no type on record supplies that denomination,
                // as the byte path above records a type onto an
                // unrecorded destination. Without it an
                // aggregate element's write declines every
                // denomination the block carries (a width
                // record prices scalar values only) and falls
                // to the demote, whose stores the block's other
                // readers cannot see: the bulk copy inside
                // `Vec::append_elements` into a just-grown
                // buffer lost every element past the first
                // that way.
                if let (Resolved::Alloc { id, .. }, Some(ty)) =
                    (&dst_target, elem)
                {
                    // Only an aggregate element type is
                    // recorded: scalar elements are priced by
                    // the block's width record, and byte
                    // elements by the byte path above, while a
                    // denomination recorded for either would
                    // override denominations their own readers
                    // judge by. A union element type is not a
                    // denomination either: a union's elements
                    // are priced by their storage, and
                    // recording the union as the block's type
                    // makes its readers take the type for the
                    // storage's authority (a `MaybeUninit`
                    // byte copy into a reader's buffer).
                    if self.is_elem_block(*id)
                        && !self.alloc_was_demoted(*id)
                        && self.alloc_ty(*id).is_none()
                        && matches!(
                            ty,
                            Ty::Adt(..) | Ty::Tuple(_) | Ty::Array(..)
                        )
                        && !is_maybe_uninit_ty(ty)
                    {
                        self.record_alloc_ty(*id, ty.clone());
                    }
                }
                if dst_single {
                    // The destination place's declared type, when
                    // the target is a whole local of some frame: a
                    // place whose declared type IS the element type
                    // holds the element itself, not a wrapper
                    // around it, so its value is replaced outright;
                    // any other whole place the pointer names is a
                    // wrapper whose payload slot the element fills
                    // (the write-side mirror of `unwrap_wrapper`,
                    // as atomic stores do).
                    let dst_place_ty = match &dst_target {
                        Resolved::Place {
                            frame_pos,
                            local,
                            projection,
                        } if projection.is_empty() => frames
                            .get(*frame_pos)
                            .and_then(|f| self.program.get(&f.func))
                            .and_then(|b| b.local_ty(Local(*local)))
                            .cloned(),
                        _ => None,
                    };
                    let mut elems = elems.into_iter();
                    let first = elems.next().expect("count is nonzero");
                    // Whether the incoming first element replaces
                    // the destination value outright. Only an
                    // element the source side peeled out of a
                    // wrapper chain (`src_single`) is ever
                    // rewrapped: it arrived as the chain's core and
                    // belongs back inside the wrapper shape the
                    // destination carries. An element read whole
                    // from its sequence IS the destination element,
                    // and wrapping it would store the element
                    // inside itself. When the destination is a
                    // whole local, its declared type decides
                    // whether the peeled core needs the rewrap (a
                    // matching type means the core already is the
                    // element). A projected place (an array
                    // element, a vector buffer slot) has no
                    // declared type here, so a peeled element is
                    // rewrapped into the old element's shape --
                    // the shifted tail of a `Vec::insert`, and the
                    // form a sort's temporary takes, seen through
                    // the element's own wrapper chain.
                    let cur_is_element = match &dst_place_ty {
                        Some(_) => dst_place_ty.as_ref() == elem || !src_single,
                        None => match elem {
                            Some(_) => !src_single || !first_peeled,
                            None => true,
                        },
                    };
                    let stored = match &dst_current {
                        Some(cur) if !cur_is_element => {
                            // The slot's current form is the
                            // authority for its representation: an
                            // incoming value that already carries
                            // that form (the element read from a
                            // sibling slot of the same buffer) is
                            // stored as it stands, and only a value
                            // arriving as the wrapped core is
                            // rebuilt into the slot's wrapper chain.
                            // Rebuilding unconditionally would wrap
                            // a whole element in a second copy of
                            // itself whenever the element type is a
                            // one-field aggregate (a `Vec<E>` tail
                            // shift's first element).
                            if crate::builtins::same_wrapper_form(cur, &first) {
                                first
                            } else {
                                self.copy_rewrap(cur, first)
                            }
                        }
                        _ => first,
                    };
                    self.write_resolved(frames, &dst_target, stored)?;
                    for (i, value) in elems.enumerate() {
                        self.write_seq_at_with_elem(frames, &dst_target, i + 1, value, elem)?;
                    }
                } else {
                    for (i, value) in elems.into_iter().enumerate() {
                        self.write_seq_at_with_elem(frames, &dst_target, i, value, elem)?;
                    }
                }
                Ok(())
    }

    // ----- place resolution --------------------------------------------------
    //
    // A place is resolved against the frame stack. `Field`, `Index`,
    // `ConstantIndex` and `Downcast` steps accumulate as constant
    // `RefProj` steps on a (frame, local) pair; a `Deref` step reads
    // the reference value found there and continues at its target.
    // `Index` locals are read in the *executing* frame: a place is
    // syntactic to the function that contains it, so its index locals
    // always live there, even when earlier steps crossed into another
    // frame through a reference.

    pub(crate) fn frame_pos(&self, frames: &[Frame], id: u64) -> InterpResult<usize> {
        frames.iter().position(|f| f.id == id).ok_or_else(|| {
            InterpError::type_mismatch(
                "dereference",
                "reference into a live frame",
                format!("reference into finished frame #{id}"),
            )
        })
    }

    /// Classify a `BoxDerefTransmute` cast operand: when the
    /// operand is a place naming a `Box` or one of its pointer
    /// wrappers (`Unique` / `NonNull`), return the resolved operand
    /// place, the resolved place of the pointee, and the number of
    /// single-field wrapper layers an aggregate-built box value
    /// carries above its pointer (the box itself carries 3 — Box,
    /// Unique, NonNull — and each field already projected away
    /// removes one). Returns `None` for any other operand, whose
    /// cast keeps the strict wrapper-chain reading.
    pub(crate) fn box_cast_places(
        &self,
        frames: &[Frame],
        body: &Body,
        operand: &Operand,
    ) -> Option<(Resolved, Resolved, usize)> {
        let place = match operand {
            Operand::Copy(place) | Operand::Move(place) => place,
            Operand::Constant(_) => return None,
        };
        let Ty::Adt(name) = body.local_ty(place.local)? else {
            return None;
        };
        let segment = name.rsplit("::").next().unwrap_or(name.as_str());
        let is_box = matches!(name.as_str(), "std::boxed::Box" | "alloc::boxed::Box");
        let (depth, pointee_field) = match (segment, place.projection.as_slice()) {
            ("Box", []) if is_box => (3, true),
            ("Box", [ProjectionElem::Field(0)]) if is_box => (2, false),
            ("Unique", []) => (2, false),
            ("NonNull", []) => (1, false),
            _ => return None,
        };
        let operand_target = self.resolve_place(frames, body, place).ok()?;
        // A built box (see `Interpreter::new_box`) holds its
        // pointee in the allocation store, not in the aggregate:
        // when the operand value is the box aggregate itself, or
        // the allocation pointer stored at the bottom of the
        // pointer-wrapper chain above it, the pointee place
        // is the allocation itself. Naming the allocation keeps
        // the extracted pointer valid after this frame is gone
        // and makes every copy of the box extract the same
        // pointer — the two properties of a real heap pointer
        // this cast exists to expose.
        if let Ok(value) = self.read_resolved(frames, &operand_target) {
            let alloc = box_alloc_pointer(&value)
                .or_else(|| wrapper_alloc_pointer(&value))
                .or_else(|| match &value {
                    Value::Ref(RefTarget::Alloc { id, projection }) => {
                        Some((*id, projection.clone()))
                    }
                    _ => None,
                });
            if let Some((id, projection)) = alloc {
                return Some((
                    operand_target,
                    Resolved::Alloc { id, projection },
                    depth,
                ));
            }
            // The operand place holds the extracted pointer
            // itself, not the wrapper chain this classification
            // presumes: a read out of the chain's pointer fields
            // (a copy of `box.0.0` is the canonical case) already
            // unwrapped the layers and denominated the pointer,
            // so the value in the operand slot is the pointer the
            // cast must yield, and the strict wrapper-chain
            // reading of the cast arm yields exactly it. A
            // pointee place fabricated from the operand place
            // below would instead name the operand slot itself,
            // and every access through the extracted pointer
            // would land in that slot rather than the pointee.
            if matches!(
                value,
                Value::Ref(_) | Value::FatRef { .. } | Value::DynRef { .. }
            ) {
                return None;
            }
        }
        let Resolved::Place {
            frame_pos,
            local,
            projection,
        } = operand_target.clone()
        else {
            return None;
        };
        let mut pointee_projection = projection.clone();
        if pointee_field {
            pointee_projection.push(RefProj::Field(0));
        }
        let pointee_target = Resolved::Place {
            frame_pos,
            local,
            projection: pointee_projection,
        };
        Some((operand_target, pointee_target, depth))
    }

    /// The reference value naming a resolved place (the value a
    /// `BoxDerefTransmute` cast yields in the builtin box model).
    pub(crate) fn pointee_ref(frames: &[Frame], target: &Resolved) -> Value {
        match target {
            Resolved::Place {
                frame_pos,
                local,
                projection,
            } => Value::Ref(RefTarget::place(
                frames[*frame_pos].id,
                *local,
                projection.clone(),
            )),
            Resolved::Value(base, projection) => {
                Value::Ref(RefTarget::Value(
                    Box::new(base.clone()),
                    projection.clone(),
                ))
            }
            Resolved::Static { name, projection } => Value::Ref(RefTarget::Static {
                name: name.clone(),
                projection: projection.clone(),
            }),
            Resolved::Alloc { id, projection } => Value::Ref(RefTarget::Alloc {
                id: *id,
                projection: projection.clone(),
            }),
        }
    }
}

impl<'a> Interpreter<'a> {
    /// Read an `Index` projection's local in the executing frame.
    pub(crate) fn read_index_local(
        &self,
        frames: &[Frame],
        body: &Body,
        local: Local,
        place: &Place,
    ) -> InterpResult<usize> {
        let frame = frames.last().expect("frame");
        let value = self.load_local(frame, local.0)?;
        match value {
            Value::Uint(v) => usize::try_from(v).map_err(|_| {
                InterpError::panic(format!("index {v} does not fit in usize"))
            }),
            Value::Int(v) if v >= 0 => usize::try_from(v).map_err(|_| {
                InterpError::panic(format!("index {v} does not fit in usize"))
            }),
            Value::Int(v) => Err(InterpError::panic(format!(
                "index out of bounds: negative index {v} used for {place}"
            ))),
            Value::Uninit => Err(InterpError::UninitializedRead {
                func: body.name.clone(),
                place: place.to_string(),
            }),
            other => Err(InterpError::type_mismatch(
                format!("index of {place}"),
                "integer index",
                other.kind_name(),
            )),
        }
    }

    /// The resolution of a dereference of a storage-less
    /// pointer -- a null pointer, or an address no allocation
    /// owns (the dangling pointer std serves every zero-sized
    /// allocation with) -- whose pointee needs no storage to
    /// denote: a zero-sized pointee's single value, or a union
    /// pointee's uninit form. `None` when the pointer denotes
    /// storage, the pointee type is unknown or not zero-sized,
    /// or its single value cannot be fabricated.
    pub(crate) fn storage_less_zst_deref(
        &self,
        value: &Value,
        pointee_ty: Option<&Ty>,
    ) -> Option<Resolved> {
        let storage_less = match value {
            Value::Ref(RefTarget::Null) => true,
            Value::Ref(RefTarget::Address(addr)) => {
                !self.address_has_storage(*addr)
            }
            _ => false,
        };
        if !storage_less {
            return None;
        }
        let ty = pointee_ty?;
        let single = self.zst_single_value(ty).or_else(|| {
            // A union pointee (a MaybeUninit above all) has a
            // value form that needs no storage either: the
            // union's uninit form, one field holding the uninit
            // value -- the shape MaybeUninit::uninit()
            // materialises. The strict fabrication above
            // refuses it when this instantiation's size is not
            // recorded (the name-keyed tables hold no layout
            // for the ADT in this program), but the form is
            // the same whatever the payload's size: a payload
            // read through it reports the uninit value it
            // finds rather than invented data.
            match ty {
                Ty::Adt(name)
                    if matches!(
                        self.debug_shape_for_def(name)
                            .map(|shape| &shape.kind),
                        Some(sparagmos_mir::AdtShapeKind::Union)
                    ) =>
                {
                    Some(Value::Enum {
                        variant: 0,
                        fields: vec![Value::Uninit],
                    })
                }
                _ => None,
            }
        })?;
        Some(Resolved::Value(single, Vec::new()))
    }

    /// The unwritten form of a union-typed value (a
    /// `MaybeUninit` above all): the union's uninit
    /// form, one field holding the uninit value -- the
    /// shape `MaybeUninit::uninit()` materialises and
    /// `storage_less_zst_deref` fabricates for a union
    /// pointee. `None` when the type is not a union.
    pub(crate) fn union_uninit_slot(&self, ty: &Ty) -> Option<Value> {
        match ty {
            Ty::Adt(name)
                if matches!(
                    self.debug_shape_for_def(name)
                        .map(|shape| &shape.kind),
                    Some(sparagmos_mir::AdtShapeKind::Union)
                ) =>
            {
                Some(Value::Enum {
                    variant: 0,
                    fields: vec![Value::Uninit],
                })
            }
            _ => None,
        }
    }

    /// The resolution of a dereference of a pointer whose
    /// address denotes a function: a function pointer exposed
    /// as an integer (its code slot, in the `fn_by_addr` side
    /// table) and rebuilt as a data pointer --
    /// the `foo as usize as *const u8` shape code-inspection
    /// code uses to read a function's machine code. The
    /// pointee is the function's code image: a deterministic
    /// byte stream keyed by the body's canonical form (see
    /// [`Self::code_seed`]), shaped here into the pointee
    /// type -- a scalar integer assembled little-endian from
    /// the stream, or a byte array's worth of it. Two
    /// functions whose converted bodies are canonically
    /// identical share an image, exactly as two functions
    /// codegen reduces to the same instruction stream share
    /// their bytes natively; that is the property
    /// cross-crate-inlining tests read through this shape.
    /// `None` when the address denotes no recorded function,
    /// the function has no converted body, or the pointee
    /// type is not a shape a byte stream can fill.
    pub(super) fn fn_code_deref(
        &self,
        value: &Value,
        pointee_ty: Option<&Ty>,
    ) -> Option<Resolved> {
        let Value::Ref(RefTarget::Address(addr)) = value else {
            return None;
        };
        // A function's code address is its slot base in the
        // code range (see `init_address_space`): the slot an
        // address falls in names the function, and the
        // in-slot displacement is the offset into its code
        // image.
        let (base, name) = self
            .fn_by_addr
            .borrow()
            .range(..=*addr)
            .next_back()
            .map(|(b, n)| (*b, n.clone()))?;
        let offset = (addr - base) as usize;
        if offset >= self.fn_slot_stride() as usize {
            return None;
        }
        let seed = self.code_seed(&name)?;
        let value = match pointee_ty? {
            Ty::Bool => Value::Bool(code_byte(seed, offset) != 0),
            Ty::Uint(ty) => {
                let bits = ty.bits();
                Value::Uint(wrap_unsigned(code_int(seed, offset, bits), bits))
            }
            Ty::Int(ty) => {
                let bits = ty.bits();
                Value::Int(wrap_signed(
                    code_int(seed, offset, bits) as i128,
                    bits,
                ))
            }
            Ty::Array(elem, n)
                if matches!(&**elem, Ty::Uint(UintTy::U8)) && *n <= (1 << 20) =>
            {
                Value::Bytes(
                    (0..*n as usize)
                        .map(|i| code_byte(seed, offset + i))
                        .collect(),
                )
            }
            _ => return None,
        };
        Some(Resolved::Value(value, Vec::new()))
    }

    /// The seed of a function's code image: an FNV-1a hash
    /// of the body's canonical form -- its argument count,
    /// its locals' types and its blocks, the parts that
    /// determine what the function does. The body's name
    /// and its source and debug records take no part:
    /// natively, a function's bytes carry neither its name
    /// nor its source positions, so two bodies that differ
    /// only in those share an image here too. `None` when
    /// the program holds no converted body for the name: a
    /// builtin-modelled function has no code in this model,
    /// and a read of its bytes keeps the address-only
    /// verdict.
    fn code_seed(&self, name: &str) -> Option<u64> {
        if let Some(seed) = self.code_seeds.borrow().get(name) {
            return Some(*seed);
        }
        let body = self.program().functions.get(name)?;
        let canonical = format!(
            "{}\u{1}{:?}\u{1}{:?}",
            body.arg_count, body.local_tys, body.blocks
        );
        let mut seed: u64 = 0xcbf2_9ce4_8422_2325;
        for &b in canonical.as_bytes() {
            seed ^= u64::from(b);
            seed = seed.wrapping_mul(0x0000_0100_0000_01b3);
        }
        self.code_seeds.borrow_mut().insert(name.to_string(), seed);
        Some(seed)
    }

    /// The single value of a zero-sized type, when the type
    /// has one and it can be fabricated: the structural forms
    /// [`zst_value_of_ty`] covers, and a single-variant ADT
    /// whose fields are all single-valued (their declared
    /// types are the program's recorded field skeletons).
    /// `None` for a type of unknown or nonzero size, or a
    /// multi-variant ADT (its zero-sized values are not
    /// unique).
    pub(crate) fn zst_single_value(&self, ty: &Ty) -> Option<Value> {
        self.zst_single_value_proven(ty, false)
    }

    /// [`Self::zst_single_value`] with the caller's evidence
    /// that the value being fabricated is zero-sized: an
    /// enclosing ADT whose recorded layout is zero-sized
    /// proves every field of the value zero-sized too, so the
    /// evidence propagates into the fields. The layout table
    /// holds one entry per ADT name, and for a generic ADT
    /// (MaybeUninit, ManuallyDrop, ...) the entry a field's
    /// own name resolves to may belong to a different
    /// instantiation than the one at hand -- a ManuallyDrop
    /// wrapping a future outweighs the one wrapping a
    /// zero-sized payload in the same program -- while the
    /// enclosing value's proof is about this instantiation.
    /// A field whose skeleton names no type (a generic
    /// parameter of the ADT) fabricates as the uninit value
    /// under that proof, and refuses without it.
    fn zst_single_value_proven(&self, ty: &Ty, proven: bool) -> Option<Value> {
        match ty {
            Ty::Adt(name) => {
                let proven = proven || self.ty_size_full(ty) == Some(0);
                let variants = self.program().adt_field_tys.get(name)?;
                if variants.len() != 1 {
                    return None;
                }
                let mut fields = Vec::with_capacity(variants[0].len());
                for field in &variants[0] {
                    match field {
                        Some(field_ty) => fields.push(
                            self.zst_single_value_proven(field_ty, proven)?,
                        ),
                        None => {
                            if !proven {
                                return None;
                            }
                            fields.push(Value::Uninit);
                        }
                    }
                }
                Some(Value::Enum {
                    variant: 0,
                    fields,
                })
            }
            _ => {
                if !proven && self.ty_size_full(ty) != Some(0) {
                    return None;
                }
                zst_value_of_ty(self, ty)
            }
        }
    }

    /// Follow a reference value to what it points at.
    pub(crate) fn deref_value(
        &self,
        frames: &[Frame],
        value: &Value,
    ) -> InterpResult<Resolved> {
        match value {
            Value::Ref(RefTarget::Place {
                frame,
                local,
                projection,
            }) => Ok(Resolved::Place {
                frame_pos: match self.frame_pos(frames, *frame) {
                    Ok(p) => p,
                    Err(e) => {
                        return Err(e);
                    }
                },
                local: *local,
                projection: projection.clone(),
            }),
            Value::Ref(RefTarget::Value(v, projection)) => {
                Ok(Resolved::Value((**v).clone(), projection.clone()))
            }
            Value::Ref(RefTarget::Static { name, projection }) => Ok(Resolved::Static {
                name: name.clone(),
                projection: projection.clone(),
            }),
            Value::Ref(RefTarget::Alloc { id, projection }) => Ok(Resolved::Alloc {
                id: *id,
                projection: projection.clone(),
            }),
            Value::Ref(RefTarget::Null) => {
                // Dereferencing the null pointer is a guest
                // memory fault, not a shape error: native
                // execution dies on SIGSEGV here (see
                // `InterpError::Segfault`).
                Err(InterpError::Segfault { address: 0 })
            }
            Value::Ref(RefTarget::Address(addr)) => {
                // An address denoting storage in the guest
                // address space resolves to that storage (see
                // `resolve_address`): dereferencing it reaches
                // the stored value, exactly as dereferencing
                // the pointer the address was formed from
                // would. An address denoting no storage is a
                // raw number: dereferencing it is the null
                // fault at address 0, and a shape error
                // anywhere else.
                match self.resolve_address(frames, *addr) {
                    Some(resolved) => Ok(resolved),
                    None if *addr == 0 => {
                        // Address 0 is the null address (see
                        // `RefTarget::Address`): dereferencing it
                        // is the null dereference above.
                        Err(InterpError::Segfault { address: 0 })
                    }
                    None => {

                        Err(InterpError::type_mismatch(
                            "dereference",
                            "reference",
                            "address-only pointer (no pointee in this model)",
                        ))
                    }
                }
            }
            // A byte-array reference local holds the byte data
            // itself (see `normalize_for_ty`), and a `&str` value
            // that was materialised as bare string data likewise:
            // dereferencing yields the data value.
            Value::Bytes(_) | Value::Str(_) => {
                Ok(Resolved::Value(value.clone(), Vec::new()))
            }
            // Dereferencing a fat pointer whose base is a reference
            // reaches through to the base place. A self-contained
            // fat pointer (a slice constant: the base is the element
            // aggregate itself) derefs to the slice value itself, so
            // `Len` and index bounds see the fat pointer's length.
            Value::FatRef { base, .. } => match &**base {
                // A sparse element aggregate (see
                // `Value::SparseVec`) is self-contained in the
                // same way: the fat pointer's own length is the
                // slice's length.
                Value::Tuple(_) | Value::SparseVec { .. } => {
                    Ok(Resolved::Value(value.clone(), Vec::new()))
                }
                // An address-only base denoting no storage has
                // no pointee to reach: the fat pointer is
                // self-contained (a dangling slice constant, a
                // `from_raw_parts` result over unowned memory),
                // and dereferencing it yields the slice value
                // itself — the same treatment as the aggregate-
                // base case. An address denoting storage in the
                // guest address space reaches that storage, as
                // the bare address arm above does: a fat pointer
                // reconstructed from its words (a union field
                // read, a transmute round trip) carries an
                // address base, and its pointee is the storage
                // the address names.
                Value::Ref(RefTarget::Address(addr)) => {
                    match self.resolve_address(frames, *addr) {
                        Some(resolved) => Ok(resolved),
                        None => Ok(Resolved::Value(value.clone(), Vec::new())),
                    }
                }
                _ => self.deref_value(frames, base),
            },
            // Dereferencing a dyn fat pointer reaches the value it
            // was formed over: through the base pointer for a
            // reference or slice base, and to the held pointee for
            // a box base (the box aggregate itself — exactly what
            // `Deref::deref` for `Box` yields).
            Value::DynRef { base, .. } => {
                // A reference-counted base names its pointee in the
                // allocation store, not inside the handle value.
                // The handle reading is licensed by the
                // allocation's contents (`rc_inner_id`), not by
                // the base's shape alone: a plain aggregate can
                // share the handle's shape (a `CString` value is
                // a one-field aggregate over a one-field box
                // aggregate over an allocation pointer), and
                // reading it as a handle would name a position
                // inside its buffer instead of the value.
                if let Some((id, mut projection)) = self.rc_inner_loc(base) {
                    projection.push(RefProj::Field(2));
                    return Ok(Resolved::Alloc { id, projection });
                }
                match &**base {
                    // A built box base: its single field is the
                    // allocation pointer, and the pointee lives in
                    // the allocation store behind it.
                    Value::Enum { fields, .. }
                        if fields.len() == 1
                            && matches!(fields[0], Value::Ref(RefTarget::Alloc { .. })) =>
                    {
                        self.deref_value(frames, &fields[0])
                    }
                    Value::Enum { fields, .. } if fields.len() == 1 => {
                        Ok(Resolved::Value(fields[0].clone(), Vec::new()))
                    }
                    // An aggregate-built box base (a
                    // `Box::from_raw` product): the `Unique`
                    // sits at field 0 beside the allocator
                    // field, so the single-field arms above do
                    // not apply; the data-pointer extraction
                    // names the pointer the pointee lives
                    // behind.
                    Value::Enum { fields, .. } if fields.len() > 1 => {
                        let ptr = self.dyn_data_pointer(base);
                        self.deref_value(frames, &ptr)
                    }
                    _ => self.deref_value(frames, base),
                }
            },
            // Dereferencing a built box value itself (or a
            // one-field pointer wrapper holding an allocation
            // pointer, such as a `NonNull` extracted from a built
            // box) reaches the allocation's storage: the field is
            // the pointer, and the pointee lives behind it.
            Value::Enum { fields, .. }
                if fields.len() == 1
                    && matches!(fields[0], Value::Ref(RefTarget::Alloc { .. })) =>
            {
                match &fields[0] {
                    Value::Ref(RefTarget::Alloc { id, projection }) => {
                        Ok(Resolved::Alloc {
                            id: *id,
                            projection: projection.clone(),
                        })
                    }
                    _ => unreachable!("field shape checked by the guard"),
                }
            }
            // A pointer-wrapper aggregate in dereference
            // position (a `NonNull` chain and its kin) is the
            // pointer it wraps: the wrapper's bytes are the
            // pointer's word, the transparency
            // `pointer_address` already prices. The shape
            // reaches a dereference where a callee declares
            // the bare pointer and the caller holds the
            // wrapper — a call through a function pointer,
            // where no conversion can spell the equivalence
            // (the `fmt` argument's formatter is a `fn(&T, _)`
            // reached with the argument's `NonNull<()>`).
            // The payload search requires the aggregate's
            // only pointer leaf to be its payload, so an
            // aggregate with data of its own beside the
            // pointer keeps the shape error below.
            value
                if matches!(value, Value::Enum { .. } | Value::Tuple(_)) =>
            {
                match aggregate_payload_pointer(value) {
                    Some(ptr) => self.deref_value(frames, &ptr),
                    None => Err(InterpError::type_mismatch(
                        "dereference",
                        "reference",
                        value.kind_name(),
                    )),
                }
            }
            other => Err(InterpError::type_mismatch(
                "dereference",
                "reference",
                other.kind_name(),
            )),
        }
    }

    /// Whether a fat pointer's base sits at the sequence
    /// container itself: its target value is the element
    /// aggregate (a tuple of elements, a sparse sequence, a byte
    /// string) and its projection does not already end at an
    /// element position (an index step). See the `FatRef` arm of
    /// [`Self::ptr_field_value`].
    fn fat_base_denotes_sequence(&self, frames: &[Frame], base: &Value) -> bool {
        let Ok(target) = self.deref_value(frames, base) else {
            return false;
        };
        let projection = match &target {
            Resolved::Place { projection, .. }
            | Resolved::Static { projection, .. }
            | Resolved::Alloc { projection, .. }
            | Resolved::Value(_, projection) => projection,
        };
        if matches!(projection.last(), Some(RefProj::Index(_))) {
            return false;
        }
        matches!(
            self.read_resolved(frames, &target),
            Ok(Value::Tuple(_)
                | Value::SparseVec { .. }
                | Value::Bytes(_)
                | Value::Str(_))
        )
    }

    /// The pointer a transparent-wrapper cast produces (see
    /// [`Rvalue::PtrField`]): the operand pointer with a field-0
    /// projection appended, so it denotes the wrapper's only
    /// field. A pointer to a constant aggregate is projected
    /// eagerly (such pointers are read-only in this model anyway,
    /// so nothing observable is lost); null and address-only
    /// pointers denote no field and pass through unchanged.
    pub(crate) fn ptr_field_value(
        &self,
        frames: &[Frame],
        body: &Body,
        value: Value,
        depth: u32,
    ) -> InterpResult<Value> {
        match value {
            Value::Ref(RefTarget::Place {
                frame,
                local,
                mut projection,
            }) => {
                projection.extend((0..depth).map(|_| RefProj::Field(0)));
                Ok(Value::Ref(RefTarget::Place {
                    frame,
                    local,
                    projection,
                }))
            }
            Value::Ref(RefTarget::Static {
                name,
                mut projection,
            }) => {
                projection.extend((0..depth).map(|_| RefProj::Field(0)));
                Ok(Value::Ref(RefTarget::Static { name, projection }))
            }
            Value::Ref(RefTarget::Alloc {
                id,
                mut projection,
            }) => {
                projection.extend((0..depth).map(|_| RefProj::Field(0)));
                Ok(Value::Ref(RefTarget::Alloc { id, projection }))
            }
            Value::Ref(RefTarget::Value(v, projection)) => {
                let mut projection = projection.clone();
                projection.extend((0..depth).map(|_| RefProj::Field(0)));
                Ok(Value::Ref(RefTarget::Value(v.clone(), projection)))
            }
            Value::Ref(RefTarget::Null) | Value::Ref(RefTarget::Address(_)) => Ok(value),
            Value::FatRef { base, len } => match *base {
                Value::Ref(_) => {
                    // A fat pointer's base denotes the sequence's
                    // first element position. When the base sits at
                    // the sequence container itself (its target is
                    // the element aggregate), the entry the cast
                    // denotes is into the first element, so the
                    // position is first re-expressed as that
                    // element (an index step) — the shape the
                    // projection composition machinery (pointer
                    // offsets, fat index composition) already
                    // ranges over when it advances the position to
                    // the later elements. A base that already ends
                    // at an element position, and one whose target
                    // is a single wrapper aggregate around the
                    // sequence (a whole-buffer
                    // `MaybeUninit<[T; N]>`), keeps the plain field
                    // entry: there the field step enters the
                    // wrapper, not an element.
                    let base = if self.fat_base_denotes_sequence(frames, &base) {
                        fat_base_first_element(*base)
                    } else {
                        *base
                    };
                    let base = self.ptr_field_value(frames, body, base, depth)?;
                    Ok(Value::FatRef {
                        base: Box::new(base),
                        len,
                    })
                }
                ref other => Err(InterpError::type_mismatch(
                    "transparent wrapper pointer cast",
                    "fat pointer over a reference",
                    other.kind_name(),
                )),
            },
            other => Err(InterpError::type_mismatch(
                "transparent wrapper pointer cast",
                "pointer to an UnsafeCell/MaybeUninit wrapper",
                other.kind_name(),
            )),
        }
    }


    /// The pointer an array / slice / `str` to element cast
    /// produces (see [`Rvalue::PtrFirstElem`]): the operand pointer
    /// retargeted at the aggregate's first element. A thin pointer
    /// denotes the aggregate itself (its type says so), so an
    /// index-0 projection is appended. A fat pointer's base can
    /// denote either the slice's own storage (a `Vec` value, an
    /// unsized array value: the aggregate whose elements are the
    /// slice's) or its first element's position in the container
    /// the slice lives in (a raw-pointer-derived subslice base).
    /// The storage case takes the appended index 0 like the thin
    /// case; the element case is already the first-element
    /// pointer, and appending index 0 there would denote the
    /// element's own first element instead. A base position is the
    /// element case exactly when its projection already ends at
    /// an element position (an index step, possibly followed by
    /// whole-value entry steps into that element) and the value
    /// there is not the slice's storage (see
    /// [`Self::deref_denotes_storage`]); a position
    /// denoting a whole scalar or aggregate (a one-element slice
    /// over a lone scalar, say) is storage whatever its shape. The projection is carried
    /// on the target like every other retargeting in this model
    /// (a value target's projection applies when the reference
    /// resolves); a fat pointer loses its metadata, as the cast's
    /// result is a thin pointer; null and address-only pointers
    /// denote no element and pass through unchanged.
    /// A `Vec` value assembled in its real aggregate form
    /// ([buffer, length], see `crate::builtins::vec_real_aggregate_parts`)
    /// translated to the element form every consumer reads:
    /// the elements are the ones the buffer pointer denotes,
    /// read through it as a slice of the declared length, and
    /// the result is the vector value at that length (see
    /// `crate::builtins::vec_with_len`). `None` when the value
    /// is not in the real form.
    /// The elements of the window `offset..offset + count`
    /// over the buffer a header value names, when `header`
    /// is a buffer header in one of its real forms: a
    /// vector in the real aggregate form, a one-field
    /// wrapper around one (a `String`), or the buffer
    /// header field itself (a `RawVec`, which stores a
    /// capacity rather than a length, so the window's own
    /// end bounds the read there). `None` when the value
    /// is no such header -- a modelled vector (its elements
    /// as its fields) above all, whose windows the ordinary
    /// projections serve -- or when the window runs past
    /// the buffer's elements.
    pub(crate) fn header_buffer_window(
        &self,
        frames: &[Frame],
        header: &Value,
        offset: usize,
        count: usize,
    ) -> Option<InterpResult<Vec<Value>>> {
        let window_end = offset.saturating_add(count);
        let resolved_ptr = Self::real_vec_buffer_ptr(header)
            .and_then(|ptr| {
                crate::interp::vec_value_len(header)
                    .map(|total| (ptr, total))
            })
            .or_else(|| {
                let Value::Enum { fields, .. } = header else {
                    return None;
                };
                if fields.len() != 1 {
                    return None;
                }
                let inner = &fields[0];
                let ptr = Self::real_vec_buffer_ptr(inner)?;
                crate::interp::vec_value_len(inner).map(|total| (ptr, total))
            })
            .or_else(|| {
                let ptr = crate::interp::header_rawvec_buffer_ptr(header)?;
                Some((ptr, window_end as u128))
            });
        let (ptr, total) = resolved_ptr?;
        let view = Value::FatRef {
            base: Box::new(ptr),
            len: total,
        };
        match self.slice_elements(frames, &view) {
            Ok((elems, _)) if window_end <= elems.len() => {
                Some(Ok(elems[offset..window_end].to_vec()))
            }
            Ok(_) => None,
            Err(e) => Some(Err(e)),
        }
    }

    pub(crate) fn real_vec_buffer_ptr(value: &Value) -> Option<Value> {
        let (buf, _) = crate::builtins::vec_real_aggregate_parts(value)?;
        let Value::Enum {
            fields: buf_fields, ..
        } = &buf
        else {
            return None;
        };
        let Value::Enum {
            fields: inner, ..
        } = buf_fields.first()?
        else {
            return None;
        };
        match inner.first()? {
            Value::Enum { fields, .. } if fields.len() == 1 => match &fields[0] {
                v @ (Value::Ref(_) | Value::FatRef { .. }) => Some(v.clone()),
                _ => None,
            },
            v @ (Value::Ref(_) | Value::FatRef { .. }) => Some(v.clone()),
            _ => None,
        }
    }

    /// The (buffer pointer, capacity) of a `String` value in
    /// its real aggregate form — the one-field wrapper around
    /// the real-form `Vec<u8>` — or `None` for the abstract
    /// string form and every other shape.
    pub(crate) fn string_real_buffer(value: &Value) -> Option<(Value, u128)> {
        let Value::Enum { fields, .. } = value else {
            return None;
        };
        let inner = fields.first()?;
        if crate::builtins::vec_real_aggregate_parts(inner).is_none() {
            return None;
        }
        let ptr = Self::real_vec_buffer_ptr(inner)?;
        let cap = Self::real_vec_cap(inner)?;
        Some((ptr, cap))
    }

    /// The capacity a vector value in its real aggregate
    /// form stores in its `RawVecInner` slot (the one-field
    /// `UsizeNoHighBit` wrapper around the count), or `None`
    /// for any other shape.
    pub(crate) fn real_vec_cap(value: &Value) -> Option<u128> {
        let (buf, _) = crate::builtins::vec_real_aggregate_parts(value)?;
        let Value::Enum {
            fields: buf_fields, ..
        } = &buf
        else {
            return None;
        };
        let Value::Enum {
            fields: inner, ..
        } = buf_fields.first()?
        else {
            return None;
        };
        match inner.get(1)? {
            Value::Uint(n) => Some(*n),
            Value::Int(n) if *n >= 0 => Some(*n as u128),
            Value::Enum { fields, .. } if fields.len() == 1 => match &fields[0] {
                Value::Uint(n) => Some(*n),
                Value::Int(n) if *n >= 0 => Some(*n as u128),
                _ => None,
            },
            _ => None,
        }
    }

    pub(crate) fn vec_from_real_form(
        &self,
        frames: &[Frame],
        value: &Value,
    ) -> Option<InterpResult<Value>> {
        let (buf, len) = crate::builtins::vec_real_aggregate_parts(value)?;
        // The capacity the real form's `RawVec` declares: the
        // translated value keeps accounting that storage (see
        // `vec_with_len`), so a capacity the guest's own
        // aggregate records is not lost in translation.
        let prev_cap = crate::builtins::vec_real_aggregate_cap(&buf).unwrap_or(0);
        // The buffer's pointer: the `RawVec`'s inner triple
        // (`RawVecInner`) holds it in a `NonNull` wrapper at
        // field 0.
        let ptr = (|| {
            let Value::Enum {
                fields: buf_fields, ..
            } = &buf
            else {
                return None;
            };
            let Value::Enum {
                fields: inner, ..
            } = buf_fields.first()?
            else {
                return None;
            };
            match inner.first()? {
                Value::Enum { fields, .. } if fields.len() == 1 => {
                    Some(fields[0].clone())
                }
                v @ (Value::Ref(_) | Value::FatRef { .. }) => Some(v.clone()),
                _ => None,
            }
        })();
        // A zero-length vector's elements are no elements,
        // whatever its buffer pointer denotes (a dangling
        // address-only pointer an allocator model handed out
        // for a `with_capacity` buffer has no pointee to read).
        // A capacity the real form declares is still the
        // vector's storage: the sparse form accounts it over
        // the empty element list.
        if len == 0 {
            return Some(Ok(if prev_cap > 0 {
                Value::SparseVec {
                    elems: Vec::new(),
                    len: 0,
                    cap: prev_cap,
                }
            } else {
                Value::Enum {
                    variant: 0,
                    fields: Vec::new(),
                }
            }));
        }
        // Reading the elements can fail for a buffer the model
        // does not hold (an address-only allocation): the
        // translation then declines — the caller keeps the real
        // form, exactly as it would have without the
        // translation — instead of failing the return.
        // A byte buffer at or past the dense bound keeps its
        // dense denomination across the boundary (see
        // `Value::ByteVec`): the element form would expand it
        // to one host `Value` per byte, and every later
        // wholesale clone of the value would copy the
        // expansion. The reading is borrowed where possible;
        // only the byte block itself is copied out. Any other
        // element form takes the ordinary element translation
        // below, with its elided-store rescue and sparse
        // materialisation guard.
        let translate = |fat: &Value| -> InterpResult<Value> {
            if len >= DENSE_BYTE_VEC_LIMIT {
                if let Ok((elems, _)) = self.slice_elements_ref(frames, fat) {
                    if let crate::builtins::SliceElems::Bytes(bytes) = elems {
                        let mut bytes = bytes.into_owned();
                        bytes.truncate(len);
                        if bytes.len() == len {
                            return Ok(Value::ByteVec {
                                bytes,
                                len: len as u128,
                                cap: prev_cap.max(len as u128),
                            });
                        }
                    }
                }
            }
            self.slice_elements(frames, fat).map(|(elems, _)| {
                crate::builtins::vec_with_len(elems, len, &Value::Uninit, prev_cap)
            })
        };
        let result = match ptr {
            Some(p @ Value::Ref(_)) => {
                let fat = Value::FatRef {
                    base: Box::new(p),
                    len: len as u128,
                };
                translate(&fat)
            }
            Some(fat @ Value::FatRef { .. }) => translate(&fat),
            _ => Err(InterpError::type_mismatch(
                "Vec value in its real aggregate form",
                "a buffer pointer in the RawVec fields",
                "no pointer value",
            )),
        };
        match result {
            Ok(value) => Some(Ok(value)),
            Err(_) => None,
        }
    }

    /// The drop glue's translation of a vector in its real
    /// aggregate form (see [`Self::vec_from_real_form`]): the
    /// plain translation where it reads the buffer, and where
    /// it declines because the buffer is a storage-less
    /// snapshot -- the fat pointer value a zero-sized buffer's
    /// construction leaves in the pointer slot, whose own base
    /// denotes no storage -- a translation to the recorded
    /// length of uninitialised slots. A storage-less buffer
    /// holds no stored element values, so the slots are the
    /// elided-store form: the glue's element plans supply each
    /// element type's single value where it has one (see
    /// `DropPlan::Elided`), exactly as for an elided store
    /// into materialised storage. The plain translation's
    /// other callers (a function's return, a clone) keep the
    /// real form when it declines: a value the caller goes on
    /// using must keep the buffer its later operations
    /// address, and the recorded length they consult is the
    /// aggregate's own.
    pub(crate) fn vec_drop_translation(
        &self,
        frames: &[Frame],
        value: &Value,
    ) -> Option<InterpResult<Value>> {
        if let Some(translated) = self.vec_from_real_form(frames, value) {
            return Some(translated);
        }
        let (buf, len) = crate::builtins::vec_real_aggregate_parts(value)?;
        if len == 0 {
            return None;
        }
        let prev_cap =
            crate::builtins::vec_real_aggregate_cap(&buf).unwrap_or(0);
        let ptr = Self::real_vec_buffer_ptr(value)?;
        // The fat pointer value the buffer pointer denotes:
        // the pointer slot either holds the snapshot itself or
        // a reference to it (entered at its first element).
        let snapshot = match &ptr {
            Value::FatRef { .. } => Some(ptr.clone()),
            Value::Ref(_) => match self.deref_value(frames, &ptr) {
                Ok(Resolved::Value(v, _)) => Some(v),
                _ => None,
            },
            _ => None,
        };
        let is_storageless_snapshot = match &snapshot {
            Some(Value::FatRef { base, .. }) => {
                self.deref_value(frames, base).is_err()
            }
            _ => false,
        };
        if !is_storageless_snapshot {
            return None;
        }
        let elems = vec![Value::Uninit; len];
        Some(Ok(crate::builtins::vec_with_len(
            elems,
            len,
            &Value::Uninit,
            prev_cap,
        )))
    }

    /// Materialise, in the slot itself, the storage a
    /// string's raw parts denote, when the slot holds the
    /// abstract string form: a fresh allocation holding the
    /// text's bytes, wrapped in the real aggregate form (the
    /// `[RawVec, len]` vector inside the one-field string
    /// wrapper) a converted body builds field by field.
    ///
    /// The slot a `Vec::reserve` on a string's vector place
    /// denotes is the string place's own slot (the wrapper
    /// chain makes the two the same storage), and `reserve`
    /// is the first step of the body-level raw-parts walks
    /// -- the collected `Vec::append_elements` an inlined
    /// `push_str` reaches, above all: it reads the buffer
    /// pointer out of the aggregate, offsets it, writes the
    /// new bytes through it and stores the advanced length
    /// back. The abstract form has no buffer to point at:
    /// the field-chain read returns the string itself and
    /// the pointer offset is refused. A string reaches that
    /// walk in the abstract form whenever a modelled mutator
    /// rewrote it (a `String::push` the model serves stores
    /// the text back as a plain string) or it was born
    /// abstract (the `format!` result). Rewriting the slot
    /// at the walk's own entry binds the data pointer to
    /// the place; a slot holding any other form is left
    /// exactly as it stands.
    /// Materialise the root of a projected write that
    /// addresses the interior of a `String` (or of the
    /// vector a string place denotes) while the root still
    /// holds the abstract string form: a field-chain write
    /// out of a collected body -- the growth body's pointer
    /// and capacity stores above all -- navigates the
    /// aggregate's fields, and the abstract form has no
    /// fields to navigate (the wrapper steps that serve
    /// its reads stand still, so the stores would land on
    /// the string value itself). Rewriting the root first
    /// (see `materialise_string_slot`) gives the chain the
    /// aggregate it addresses; a root of any other form, or
    /// a whole-root write, stands exactly as it is.
    pub(crate) fn materialise_projected_string_root(
        &self,
        slot: &mut Value,
        root_ty: Option<&Ty>,
        projection: &[RefProj],
    ) {
        if !self.program.mir_std {
            return;
        }
        if projection.is_empty()
            || !matches!(
                projection.first(),
                Some(RefProj::Field(_)) | Some(RefProj::Index(_))
            )
        {
            return;
        }
        let Some(root_ty) = root_ty else {
            return;
        };
        let Some((prefix, name)) =
            self.find_string_position(root_ty, slot, projection, false)
        else {
            return;
        };
        if let Ok(sub) = navigate_mut(
            slot,
            &prefix,
            "<projected write>",
            "string position",
        ) {
            if matches!(sub, Value::Str(_)) {
                self.materialise_str_slot_for_ty(sub, &name);
            }
        }
    }

    /// Rewrite a slot holding the abstract string form as
    /// the real aggregate the named container type denotes:
    /// the string wrapper for a `String` position, the
    /// vector aggregate alone for a `Vec` position (the
    /// place denotes the string's own vector -- the wrapper
    /// chain makes the two the same storage). Any other
    /// type name leaves the slot as it stands.
    pub(crate) fn materialise_str_slot_for_ty(&self, slot: &mut Value, name: &str) {
        if !self.program.mir_std {
            return;
        }
        match name {
            "std::string::String" | "alloc::string::String" => {
                self.materialise_string_slot(slot);
            }
            "std::vec::Vec" | "alloc::vec::Vec" => {
                self.materialise_string_slot(slot);
                if let Value::Enum { fields, .. } = slot {
                    if fields.len() == 1 {
                        *slot = fields.pop().expect("len checked");
                    }
                }
            }
            _ => {}
        }
    }

    /// Prepare the root of a resolved read whose projection
    /// enters a container's buffer interior -- the
    /// `String`/`Vec` field chain through the vector's
    /// buffer field into the `RawVec` fields -- while the
    /// root local still holds the abstract string form: the
    /// structural read of such a chain stands still on the
    /// abstract form (its wrapper steps return the string
    /// itself), so a collected body reading its buffer
    /// pointer out of the chain would take the string value
    /// for the pointer, and the capacity for the length.
    /// Materialising the root first (see
    /// `materialise_string_slot`) gives the chain the
    /// aggregate it addresses. The model's own synthesised
    /// positions over the abstract form -- the whole value,
    /// its first field, its length slot -- are not buffer
    /// interior and keep their answers, as does any root of
    /// another form or type.
    pub(crate) fn materialise_string_root_for_chain(
        &self,
        frames: &[Frame],
        target: &Resolved,
    ) {
        if !self.program.mir_std {
            return;
        }
        match target {
            Resolved::Place {
                frame_pos,
                local,
                projection,
            } => {
                if projection.len() < 2 {
                    return;
                }
                let Some(frame) = frames.get(*frame_pos) else {
                    return;
                };
                let root_ty = self
                    .program()
                    .get(&frame.func)
                    .and_then(|body| body.local_ty(Local(*local)))
                    .cloned();
                let Some(root_ty) = root_ty else {
                    return;
                };
                let Ok(mut root) = self.load_local(frame, *local) else {
                    return;
                };
                let Some((prefix, name)) = self.find_string_position(
                    &root_ty, &root, projection, true,
                ) else {
                    return;
                };
                let place_desc = describe_resolved(*local, &prefix);
                let Ok(slot) = navigate_mut(
                    &mut root, &prefix, &frame.func, &place_desc,
                ) else {
                    return;
                };
                if self.materialise_chain_slot(slot, &name) {
                    let _ = self.store_local(frames, frame, *local, root);
                }
            }
            Resolved::Alloc { id, projection } => {
                self.materialise_alloc_string_position(
                    frames, *id, projection, true,
                );
            }
            _ => {}
        }
    }

    /// The first `String`/`Vec` position a projection
    /// enters, as the prefix of steps that reach it and
    /// the position's ADT name: the declared type is
    /// walked from the root's declared type through the
    /// field and index steps, by the conversion-recorded
    /// field-type table (for ADTs and tuples) and the
    /// type itself (for slices and arrays). In chain mode
    /// the steps still ahead of the position must be the
    /// buffer chain's own two wrapper steps; in write mode
    /// they must begin with a field step (the write
    /// addresses the position's interior). The root itself
    /// is the prefix of length zero, the case the
    /// preparations were built for; a container nested in
    /// a guest struct's field, or in a vector's element, is
    /// the same position one or more steps in, and its
    /// chain and interior writes need the same
    /// materialisation -- the walk that takes the buffer
    /// pointer out of the field's chain otherwise stands
    /// still on the abstract form exactly as at the root,
    /// and the pointer it manufactures denotes the string
    /// value itself, which no write can mutate through.
    ///
    /// The walk is keyed on declared types throughout:
    /// the field-type table records no type for a field
    /// whose type mentions a generic parameter at its
    /// head, so type tracking ends there and no position
    /// is found inside a generic frame -- the boundary
    /// the root keying has always kept. (A preparation
    /// keyed on the value's form alone, generalised over
    /// positions, rewrote modelled std-internal state on
    /// generic frames and was withdrawn for it; the
    /// declared-type keying is what makes the position
    /// generalisation safe.)
    fn find_string_position(
        &self,
        root_ty: &Ty,
        root_value: &Value,
        projection: &[RefProj],
        chain: bool,
    ) -> Option<(Vec<RefProj>, String)> {
        let mut cur_ty = root_ty.clone();
        let mut path: Vec<RefProj> = Vec::new();
        let mut step_idx = 0usize;
        let mut downcast: Option<usize> = None;
        loop {
            if let Ty::Adt(name) = &cur_ty {
                if matches!(
                    name.as_str(),
                    "std::string::String"
                        | "alloc::string::String"
                        | "std::vec::Vec"
                        | "alloc::vec::Vec"
                ) {
                    let rest = &projection[step_idx..];
                    let hit = if chain {
                        rest.len() >= 2
                            && rest[0] == RefProj::Field(0)
                            && rest[1] == RefProj::Field(0)
                    } else {
                        matches!(rest.first(), Some(RefProj::Field(_)))
                    };
                    if hit {
                        // The type walk denominates the
                        // position by the payload type, but the
                        // stored value there can sit inside a
                        // `MaybeUninit` wrapper the walk cannot
                        // see: an element block records its
                        // element type as the payload's, while a
                        // body's spare-capacity writes leave the
                        // union's shell in the slot. The position
                        // the materialisation rewrites is the
                        // payload's own, inside the shell -- the
                        // entry the dereference walk's
                        // `peel_maybe_uninit_entry` makes at the
                        // same evidence, judged by the same
                        // `wrapper_payload_matches`: without it
                        // the chain conversion rewrites the
                        // shell's field (the payload value
                        // itself) as if the shell were the
                        // string, fabricating a vector out of
                        // the payload and leaving every later
                        // read through the entered target one
                        // level off.
                        let named_ty = Ty::Adt(name.clone());
                        if let Some(Value::Enum { variant, fields }) =
                            self.project_position(root_value, &path)
                        {
                            let variant = *variant;
                            if let Some(field) = fields.first() {
                                if *field != Value::Uninit {
                                    if self.wrapper_payload_matches(
                                        field,
                                        variant,
                                        &named_ty,
                                        fields.len(),
                                    ) {
                                        path.push(RefProj::Field(0));
                                    }
                                } else {
                                    // The wrapper's raw form (see
                                    // the peel): the payload in
                                    // the one live member, inside
                                    // that member's own one-field
                                    // form.
                                    let mut live = fields
                                        .iter()
                                        .enumerate()
                                        .filter(|(_, f)| {
                                            **f != Value::Uninit
                                        });
                                    if let Some((idx, member)) =
                                        live.next()
                                    {
                                        if live.next().is_none() {
                                            if let Value::Enum {
                                                fields: inner,
                                                ..
                                            } = member
                                            {
                                                if inner.len() == 1
                                                    && self
                                                        .wrapper_payload_matches(
                                                            &inner[0],
                                                            variant,
                                                            &named_ty,
                                                            1,
                                                        )
                                                {
                                                    path.push(
                                                        RefProj::Field(
                                                            idx,
                                                        ),
                                                    );
                                                    path.push(
                                                        RefProj::Field(0),
                                                    );
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        return Some((path, name.clone()));
                    }
                }
            }
            match projection.get(step_idx) {
                Some(RefProj::Downcast(v)) => {
                    downcast = Some(*v as usize);
                    path.push(RefProj::Downcast(*v));
                    step_idx += 1;
                }
                Some(RefProj::Field(idx)) => {
                    let idx = *idx;
                    // The variant the field step selects: a
                    // downcast step names it; otherwise the
                    // value at the position names its own
                    // (an enum value), and any other
                    // aggregate form is the single-variant
                    // case.
                    let variant = match downcast {
                        Some(v) => v,
                        None => {
                            match self.project_position(root_value, &path) {
                                Some(Value::Enum { variant, .. }) => {
                                    *variant as usize
                                }
                                _ => 0,
                            }
                        }
                    };
                    cur_ty = self.adt_field_ty(&cur_ty, variant, idx)?;
                    downcast = None;
                    path.push(RefProj::Field(idx));
                    step_idx += 1;
                }
                Some(RefProj::Index(idx)) => {
                    let idx = *idx;
                    cur_ty = match &cur_ty {
                        Ty::Slice(elem) => (**elem).clone(),
                        Ty::Array(elem, _) => (**elem).clone(),
                        _ => return None,
                    };
                    downcast = None;
                    path.push(RefProj::Index(idx));
                    step_idx += 1;
                }
                _ => return None,
            }
        }
    }

    /// The first string position a projection enters in
    /// a stored value's own form: the longest prefix the
    /// value's aggregate form exposes whose value is the
    /// abstract string form, with the mode's steps still
    /// ahead of it (the chain's two wrapper steps in chain
    /// mode, a field step in write mode). The wrapper
    /// steps stand still on the abstract form, so the
    /// walk never descends into a string: the first bare
    /// string the steps reach is the position.
    ///
    /// This is the form-keyed counterpart of
    /// `find_string_position`, for an allocation whose
    /// block carries no recorded type to walk: an element
    /// block's fiction is the interpreter's own
    /// denomination of the buffer's contents (a tuple of
    /// the elements' aggregate values), so a bare string
    /// inside it stands at a string position of the
    /// guest's data -- there is no generic frame and no
    /// modelled local whose state the keying could
    /// rewrite, the hazard that keeps the place-rooted
    /// preparations keyed on declared types.
    fn find_string_form_position(
        &self,
        root_value: &Value,
        projection: &[RefProj],
        chain: bool,
    ) -> Option<Vec<RefProj>> {
        let mut cur = root_value;
        let mut path: Vec<RefProj> = Vec::new();
        let mut step_idx = 0usize;
        loop {
            if matches!(cur, Value::Str(_)) {
                let rest = &projection[step_idx..];
                let hit = if chain {
                    rest.len() >= 2
                        && rest[0] == RefProj::Field(0)
                        && rest[1] == RefProj::Field(0)
                } else {
                    matches!(rest.first(), Some(RefProj::Field(_)))
                };
                if hit {
                    return Some(path);
                }
                // The wrapper steps stand still on the
                // abstract form: a step into the string
                // stays at the string, whose position was
                // judged above with more steps ahead of it
                // than any later judgement would have.
                return None;
            }
            match projection.get(step_idx) {
                Some(step @ (RefProj::Field(idx) | RefProj::Index(idx))) => {
                    let idx = *idx;
                    cur = match cur {
                        Value::Enum { fields, .. } => fields.get(idx)?,
                        Value::Tuple(items) => items.get(idx)?,
                        _ => return None,
                    };
                    path.push(step.clone());
                    step_idx += 1;
                }
                _ => return None,
            }
        }
    }

    /// The declared type a walk over allocation `id`'s
    /// whole value starts from: an element block's record
    /// denominates its elements, so the walk starts from
    /// the slice of the recorded element type (the
    /// denomination the write paths canonicalise to); any
    /// other block starts from its recorded root type.
    fn alloc_walk_root_ty(&self, id: u64) -> Option<Ty> {
        match self.alloc_ty(id) {
            Some(elem) if self.is_elem_block(id) => {
                Some(Ty::Slice(Box::new(elem)))
            }
            other => other,
        }
    }

    /// The allocation-rooted form of the string-position
    /// preparations (see `find_string_position`):
    /// materialise the `String`/`Vec` position
    /// `projection` enters in allocation `id`'s whole
    /// value, when the position holds the abstract string
    /// form (in write mode) or the abstract or modelled
    /// form (in chain mode). The whole value is the
    /// handle table's for a handle-held block and the
    /// loaded element sequence / aggregate otherwise; the
    /// materialised whole value is stored back into the
    /// handle table, the demote the projected write paths
    /// run for the same blocks (the block's byte-priced
    /// regions keep being served from its memory). A
    /// block with no whole value, or no string position,
    /// stands exactly as it is.
    fn materialise_alloc_string_position(
        &self,
        frames: &[Frame],
        id: u64,
        projection: &[RefProj],
        chain: bool,
    ) {
        if !self.program.mir_std {
            return;
        }
        let Some(mut root) = self.alloc_value(id) else {
            return;
        };
        let found = match self.alloc_walk_root_ty(id) {
            Some(root_ty) => self
                .find_string_position(&root_ty, &root, projection, chain)
                .map(|(prefix, name)| (prefix, name, chain)),
            None => self
                .find_string_form_position(&root, projection, chain)
                .map(|prefix| (prefix, "alloc::string::String".to_string(), true)),
        };
        let Some((prefix, name, full)) = found else {
            return;
        };
        let place_desc = format!("allocation #{id}");
        let Ok(slot) =
            navigate_mut(&mut root, &prefix, "<allocation>", &place_desc)
        else {
            return;
        };
        let changed = if full {
            self.materialise_chain_slot(slot, &name)
        } else if matches!(slot, Value::Str(_)) {
            self.materialise_str_slot_for_ty(slot, &name);
            true
        } else {
            false
        };
        if changed {
            let was_held = self.alloc_is_handle_held(id);
            self.alloc_handles.borrow_mut().insert(id, root);
            if !was_held {
                self.mark_alloc_demoted(id);
            }
        }
    }

    /// The value at a step prefix of `root` (the read
    /// side of the navigation the string-position walk
    /// rides on): field and index steps navigate the
    /// aggregate's fields and elements; a downcast step
    /// names a variant of the value already there and
    /// does not move. `None` when the stored form does
    /// not expose the position.
    fn project_position<'v>(
        &self,
        root: &'v Value,
        path: &[RefProj],
    ) -> Option<&'v Value> {
        let mut cur = root;
        for step in path {
            cur = match step {
                RefProj::Field(idx) | RefProj::Index(idx) => match cur {
                    Value::Enum { fields, .. } => fields.get(*idx)?,
                    Value::Tuple(items) => items.get(*idx)?,
                    _ => return None,
                },
                RefProj::Downcast(_) => cur,
                _ => return None,
            };
        }
        Some(cur)
    }

    /// Materialise, in the slot itself, the container a
    /// buffer-chain position of the named `String`/`Vec`
    /// type holds, when the slot holds the abstract string
    /// form or the modelled vector form, and report whether
    /// the slot changed. The two forms and why the chain
    /// needs the real aggregate:
    ///
    /// - The abstract string form (a modelled mutator
    ///   rewrote the text back as a plain string, or a
    ///   `format!` result was born abstract): the structural
    ///   chain read stands still on it, so a collected body
    ///   reading its buffer pointer out of the chain would
    ///   take the string value for the pointer, and the
    ///   capacity for the length. Materialising the slot
    ///   (see `materialise_string_slot`) gives the chain
    ///   the aggregate it addresses.
    /// - A root already in aggregate form whose vector is
    ///   still in its modelled form (the element list a
    ///   collection conversion or a literal formation
    ///   leaves in the vector position): the chain walk
    ///   takes the buffer pointer out of the vector fields,
    ///   and the modelled form has no buffer field to take
    ///   it from -- the walk stands still on the element
    ///   list, and the pointer it manufactures denotes the
    ///   value itself, which no write can mutate through
    ///   (the compaction copy of an executed `String::retain`
    ///   body over a string a conversion built from such a
    ///   vector is the canonical case). Convert the vector
    ///   to its real aggregate form in the slot -- the
    ///   conversion the codec store path applies to the
    ///   same forms (see `fat_shaped_value`) -- so the chain
    ///   read takes the fresh element block pointer.
    ///
    /// The model's own synthesised positions over the
    /// abstract form -- the whole value, its first field,
    /// its length slot -- are not buffer interior and keep
    /// their answers, as does any slot of another form.
    fn materialise_chain_slot(&self, slot: &mut Value, name: &str) -> bool {
        if matches!(slot, Value::Str(_)) {
            self.materialise_str_slot_for_ty(slot, name);
            return true;
        }
        match name {
            "std::vec::Vec" | "alloc::vec::Vec" => {
                match self.vec_modelled_to_real_form(slot) {
                    Some(real) => {
                        *slot = real;
                        true
                    }
                    None => false,
                }
            }
            "std::string::String" | "alloc::string::String" => {
                if let Value::Enum { fields, .. } = slot {
                    if fields.len() == 1 {
                        if let Some(real) =
                            self.vec_modelled_to_real_form(&fields[0])
                        {
                            fields[0] = real;
                            return true;
                        }
                    }
                }
                false
            }
            _ => false,
        }
    }

    pub(crate) fn materialise_string_slot(&self, slot: &mut Value) {
        if let Value::Str(text) = slot {
            let bytes: Vec<Value> = text
                .bytes()
                .map(|b| Value::Uint(u128::from(b)))
                .collect();
            let len = bytes.len();
            let id = self.alloc_insert(Value::Tuple(bytes));
            self.mark_elem_block(id);
            self.record_alloc_layout(id, len as u64, 1);
            let ptr = Value::Ref(RefTarget::Alloc {
                id,
                projection: Vec::new(),
            });
            *slot = Value::Enum {
                variant: 0,
                fields: vec![Value::Enum {
                    variant: 0,
                    fields: vec![
                        crate::builtins::raw_vec_value(ptr, len),
                        Value::Uint(len as u128),
                    ],
                }],
            };
        }
    }

    /// Materialise the storage a string's raw parts denote
    /// at the place a resolved target denotes, when the
    /// target holds the abstract string form, and report
    /// whether it did: the materialised wrapper (see
    /// `materialise_string_slot`) is built detached and
    /// written back through the ordinary resolved write, so
    /// the slot a raw-parts walk's entry then modifies (a
    /// `Vec::reserve` above all) already holds the aggregate
    /// form. The preparation cannot run inside that
    /// modification: when the string lives inside an
    /// allocation -- a vector element, a box pointee -- the
    /// modification lends the slot under the allocation
    /// store's own borrow, and materialising there would
    /// allocate the byte buffer inside the borrow, which
    /// the store refuses. A target whose form the plain
    /// read cannot judge (a projection crossing a union
    /// field, whose write composes with the held field's
    /// bytes) is left to the modification's own paths,
    /// exactly as it stands.
    pub(crate) fn materialise_resolved_string(
        &self,
        frames: &mut Vec<Frame>,
        target: &Resolved,
    ) -> InterpResult<bool> {
        if matches!(target, Resolved::Value(..)) {
            return Ok(false);
        }
        let projection: &[RefProj] = match target {
            Resolved::Place { projection, .. }
            | Resolved::Static { projection, .. }
            | Resolved::Alloc { projection, .. } => projection,
            Resolved::Value(..) => unreachable!("value targets return above"),
        };
        if projection
            .iter()
            .any(|step| matches!(step, RefProj::UnionField { .. }))
        {
            return Ok(false);
        }
        // A target whose projection crosses a stored pointer
        // denotes the pointee's storage past the pointer
        // (see `pointer_crossed_target`): judge the crossed
        // target, as the write and modify paths do.
        if let Some(crossed) = self.pointer_crossed_target(frames, target) {
            return self.materialise_resolved_string(frames, &crossed);
        }
        let Ok(value) = self.read_resolved(frames, target) else {
            return Ok(false);
        };
        if !matches!(value, Value::Str(_)) {
            return Ok(false);
        }
        let mut value = value;
        self.materialise_string_slot(&mut value);
        self.write_resolved(frames, target, value)?;
        Ok(true)
    }

    /// The vector slot a body-level raw-parts walk over a
    /// string operates on, given the slot its `Vec::reserve`
    /// resolved: a slot already holding the vector's real
    /// aggregate form stands as it is (the navigation
    /// descended the string's wrapper to the vector field);
    /// a slot holding the one-field string wrapper (the
    /// navigation lent the string's own slot) descends to
    /// the vector field inside it. A slot still holding the
    /// abstract string form -- the target's preparation
    /// ahead of the lend declined it (see
    /// `materialise_resolved_string`) -- is materialised
    /// in place first, the entry's original route.
    pub(crate) fn raw_parts_vec_slot<'x>(
        &self,
        slot: &'x mut Value,
    ) -> &'x mut Value {
        if crate::builtins::vec_real_aggregate_parts(slot).is_some() {
            return slot;
        }
        if matches!(slot, Value::Str(_)) {
            self.materialise_string_slot(slot);
        }
        // The string wrapper by shape: one field, holding
        // the vector's real aggregate form.
        let is_wrapper = matches!(
            &*slot,
            Value::Enum { fields, .. } if fields.len() == 1
                && crate::builtins::vec_real_aggregate_parts(&fields[0]).is_some()
        );
        if is_wrapper {
            let Value::Enum { fields, .. } = &mut *slot else {
                unreachable!("wrapper shape checked above")
            };
            &mut fields[0]
        } else {
            slot
        }
    }

    pub(crate) fn ptr_first_elem_value(
        &self,
        frames: &[Frame],
        body: &Body,
        value: Value,
        elem_string: Option<bool>,
        elem_ty: Option<&Ty>,
    ) -> InterpResult<Value> {
        // A target holding a scalar denotes the scalar's own
        // storage: its first element is the scalar itself, so
        // the first-element pointer is the pointer as it
        // stands. Appending the element index the arms below
        // add would denote a byte of the storage instead (the
        // reading `project_value` gives a bare index step on a
        // scalar), which is the shape a slice formed over a
        // scalar place (`slice::from_ref` / `slice::from_mut`)
        // takes through `as_ptr`. A constant value target is
        // not storage: its element position is the appended
        // index the arms below form, which the offset machinery
        // advances, so the shortcut is for storage targets only.
        if let Value::Ref(target) = &value {
            let storage_backed = matches!(
                target,
                RefTarget::Place { .. }
                    | RefTarget::Static { .. }
                    | RefTarget::Alloc { .. }
            );
            if storage_backed {
                if let Ok(resolved) = self.deref_value(frames, &value) {
                    if matches!(
                        self.read_resolved(frames, &resolved),
                        Ok(v) if scalar_storage_len(&v).is_some()
                    ) {
                        // A byte-width element of a different
                        // scalar kind than the storage's own (a
                        // `&[u8]` over a `bool`) does not denote
                        // the scalar itself: its first element is
                        // the storage's byte, the appended-index
                        // form the arms below produce (the same
                        // judgment `fat_denotes_scalar_element`
                        // makes for element positions).
                        if !self.scalar_storage_is_byte_view(
                            frames,
                            &resolved,
                            elem_ty,
                        ) {
                            return Ok(value);
                        }
                    }
                }
            }
        }
        // A place target whose projection ends in a field entry
        // directly behind an element index can already denote
        // the entered element itself: the position is the
        // element, entered through its wrapper, and a
        // first-element step appended behind the entry would
        // walk into the element's own first field instead.
        // This is the shape a pointer retargeted by an
        // element-entry cast (`PtrFirstElemField`) takes, where
        // the entry the first-element step would perform has
        // already happened. The shape alone does not decide
        // it: a field behind an element index can also be a
        // genuine field holding the very sequence this cast
        // ranges over (a vector field inside a sequence
        // element, whose first element the step must denote),
        // so the value at the target must also judge as the
        // single element the cast's element type names (see
        // `seq_target_denotes_single`).
        if let (Value::Ref(RefTarget::Place { projection, .. }), Some(elem)) =
            (&value, elem_ty)
        {
            let entered_shape = projection.len() >= 2
                && matches!(
                    projection.last(),
                    Some(RefProj::Field(_)) | Some(RefProj::Downcast(_))
                )
                && matches!(projection[projection.len() - 2], RefProj::Index(_));
            if entered_shape {
                if let Ok(resolved) = self.deref_value(frames, &value) {
                    if self.seq_target_denotes_single(frames, &resolved, elem) {
                        return Ok(value);
                    }
                }
            }
        }
        match value {
            Value::Ref(RefTarget::Place {
                frame,
                local,
                mut projection,
            }) => {
                projection.push(RefProj::Index(0));
                Ok(Value::Ref(RefTarget::Place {
                    frame,
                    local,
                    projection,
                }))
            }
            Value::Ref(RefTarget::Static {
                name,
                mut projection,
            }) => {
                projection.push(RefProj::Index(0));
                Ok(Value::Ref(RefTarget::Static { name, projection }))
            }
            Value::Ref(RefTarget::Alloc {
                id,
                mut projection,
            }) => {
                projection.push(RefProj::Index(0));
                Ok(Value::Ref(RefTarget::Alloc { id, projection }))
            }
            Value::Ref(RefTarget::Value(v, mut projection)) => {
                projection.push(RefProj::Index(0));
                Ok(Value::Ref(RefTarget::Value(v, projection)))
            }
            Value::Ref(RefTarget::Null) | Value::Ref(RefTarget::Address(_)) => Ok(value),
            Value::FatRef { base, len } => match *base {
                Value::Ref(_) => {
                    // A fat pointer whose base denotes no
                    // storage (a null pointer, an address no
                    // allocation owns): its first element is at
                    // the base address itself, so the
                    // first-element pointer is the base as it
                    // stands -- the same answer the thin
                    // address-only arm above gives.
                    let storage_less = match &*base {
                        Value::Ref(RefTarget::Null) => true,
                        Value::Ref(RefTarget::Address(addr)) => {
                            !self.address_has_storage(*addr)
                        }
                        _ => false,
                    };
                    if storage_less {
                        return Ok(*base);
                    }
                    let resolved = self.deref_value(frames, &base)?;
                    let ends_at_element = match &resolved {
                        Resolved::Place { projection, .. }
                        | Resolved::Static { projection, .. }
                        | Resolved::Alloc { projection, .. }
                        | Resolved::Value(_, projection) => {
                            projection_ends_at_element(projection)
                        }
                    };
                    if ends_at_element
                        && !self.deref_denotes_storage(frames, &resolved, len, elem_ty, elem_string)
                    {
                        Ok(*base)
                    } else {
                        self.ptr_first_elem_value(frames, body, *base, elem_string, elem_ty)
                    }
                }
                Value::Tuple(_) | Value::Bytes(_) | Value::Str(_) => Ok(Value::Ref(
                    RefTarget::Value(base, vec![RefProj::Index(0)]),
                )),
                ref other => Err(InterpError::type_mismatch(
                    "first-element pointer cast",
                    "fat pointer over a reference or an aggregate value",
                    other.kind_name(),
                )),
            },
            // A bare string or byte value is the data itself in
            // this model (see `deref_value`: a `&str` materialised
            // as bare string data dereferences to the data), so a
            // pointer formed from it -- a `Location` file string
            // reaching `CStr::as_ptr` through
            // `Location::file_as_c_str`, whose file field the
            // caller-location stamp denominates as the string
            // itself -- denotes its first element exactly as the
            // fat-pointer-over-string arm above denotes it: a
            // value target at index 0, which the offset machinery
            // advances through the bytes.
            Value::Str(_) | Value::Bytes(_) => Ok(Value::Ref(RefTarget::Value(
                Box::new(value),
                vec![RefProj::Index(0)],
            ))),
            other => Err(InterpError::type_mismatch(
                "first-element pointer cast",
                "pointer to an array, slice or string",
                other.kind_name(),
            )),
        }
    }

    /// The pointer an element-to-array cast produces (see
    /// [`Rvalue::PtrArrayBase`]): the operand pointer with a
    /// trailing index-0 projection removed, so it denotes the
    /// array as a whole again. Any other shape passes through
    /// unchanged: a pointer to an element past the first has no
    /// array-base representation in this model.
    /// The element values of an array value: a tuple of
    /// elements, or the bytes of a byte array (each byte is its
    /// own element value). Anything else is not an array value.
    fn array_elem_values(value: Value) -> InterpResult<Vec<Value>> {
        match value {
            Value::Tuple(elems) => Ok(elems),
            Value::Bytes(bytes) => Ok(bytes
                .into_iter()
                .map(|b| Value::Uint(b as u128))
                .collect()),
            other => Err(InterpError::type_mismatch(
                "array element wrapper transmute",
                "an array value",
                other.kind_name(),
            )),
        }
    }

    /// `[T; N]` -> `[MaybeUninit<T>; N]` (or the `UnsafeCell`
    /// twin): each element takes the wrapper's value
    /// representation, an ADT value holding the payload at
    /// field 0 -- the shape `MaybeUninit::new` constructions
    /// are normalized to.
    pub(crate) fn wrap_array_elems(value: Value) -> InterpResult<Value> {
        Ok(Value::Tuple(
            Self::array_elem_values(value)?
                .into_iter()
                .map(|elem| Value::Enum {
                    variant: 0,
                    fields: vec![elem],
                })
                .collect(),
        ))
    }

    /// The reverse cast: each element's wrapper representation
    /// is unwrapped to the payload it holds. The payload sits
    /// at field 0 in the normalized representation, or in the
    /// union's value field (index 1) in a raw aggregate that
    /// still carries the uninitialized field before it.
    pub(crate) fn unwrap_array_elems(value: Value) -> InterpResult<Value> {
        let elems = Self::array_elem_values(value)?
            .into_iter()
            .map(|elem| match elem {
                Value::Enum { fields, .. } if fields.len() == 1 => {
                    Ok(fields.into_iter().next().expect("one field"))
                }
                Value::Enum { fields, .. } if fields.len() == 2 => {
                    Ok(fields.into_iter().nth(1).expect("two fields"))
                }
                other => Err(InterpError::type_mismatch(
                    "array element wrapper transmute",
                    "a wrapper element value",
                    other.kind_name(),
                )),
            })
            .collect::<InterpResult<Vec<_>>>()?;
        Ok(Value::Tuple(elems))
    }

    pub(crate) fn ptr_array_base_value(&self, value: Value) -> InterpResult<Value> {
        match value {
            Value::Ref(RefTarget::Place {
                frame,
                local,
                mut projection,
            }) => {
                if projection.last() == Some(&RefProj::Index(0)) {
                    projection.pop();
                }
                Ok(Value::Ref(RefTarget::Place {
                    frame,
                    local,
                    projection,
                }))
            }
            Value::Ref(RefTarget::Static {
                name,
                mut projection,
            }) => {
                if projection.last() == Some(&RefProj::Index(0)) {
                    projection.pop();
                }
                Ok(Value::Ref(RefTarget::Static { name, projection }))
            }
            Value::Ref(RefTarget::Alloc {
                id,
                mut projection,
            }) => {
                if projection.last() == Some(&RefProj::Index(0)) {
                    projection.pop();
                }
                Ok(Value::Ref(RefTarget::Alloc { id, projection }))
            }
            Value::Ref(RefTarget::Value(v, mut projection)) => {
                if projection.last() == Some(&RefProj::Index(0)) {
                    projection.pop();
                }
                Ok(Value::Ref(RefTarget::Value(v, projection)))
            }
            other => Ok(other),
        }
    }

    /// The pointer a prefix-field exit cast produces (see
    /// [`Rvalue::PtrFieldBase`]): the operand pointer with the
    /// `depth` trailing field-0 projections a field-0 entry cast
    /// (see [`Rvalue::PtrField`]) left on it removed, so it
    /// denotes the enclosing aggregate again. A projection that
    /// does not end in that many field-0 steps does not carry
    /// the entry and passes through unchanged.
    pub(crate) fn ptr_field_base_value(
        &self,
        value: Value,
        depth: u32,
    ) -> InterpResult<Value> {
        fn exited(mut projection: Vec<RefProj>, depth: u32) -> Vec<RefProj> {
            let n = depth as usize;
            if projection.len() >= n
                && projection[projection.len() - n..]
                    .iter()
                    .all(|s| matches!(s, RefProj::Field(0)))
            {
                projection.truncate(projection.len() - n);
            }
            projection
        }
        match value {
            Value::Ref(RefTarget::Place {
                frame,
                local,
                projection,
            }) => Ok(Value::Ref(RefTarget::Place {
                frame,
                local,
                projection: exited(projection, depth),
            })),
            Value::Ref(RefTarget::Static { name, projection }) => {
                Ok(Value::Ref(RefTarget::Static {
                    name,
                    projection: exited(projection, depth),
                }))
            }
            Value::Ref(RefTarget::Alloc { id, projection }) => {
                Ok(Value::Ref(RefTarget::Alloc {
                    id,
                    projection: exited(projection, depth),
                }))
            }
            Value::Ref(RefTarget::Value(v, projection)) => Ok(Value::Ref(
                RefTarget::Value(v, exited(projection, depth)),
            )),
            other => Ok(other),
        }
    }

    /// The borrowing form of [`read_resolved`]: a place read lends
    /// the projected value out of the frame's storage instead of
    /// cloning it, for consumers that only inspect the value (or
    /// clone a small part of it). Reads out of the statics and
    /// allocation stores cannot lend (the stores sit behind
    /// `RefCell`s), and a detached `Resolved::Value` is itself a
    /// copy, so those arms yield an owned value — exactly what
    /// `read_resolved` returns. Errors are identical.
    /// The outcome of a resolved read that found nothing but
    /// the uninitialized marker: at a `MaybeUninit` place the
    /// marker IS the value -- the uninitialized union value,
    /// the payload being uninitialized being that type's
    /// ordinary content (a read of the payload itself still
    /// raises at its own point of use, exactly as the payload
    /// of a written `MaybeUninit::uninit()` value does). At a
    /// place whose declared type is a provably single-valued
    /// zero-sized type the marker likewise IS the value:
    /// conversion elides a zero-sized store (the value has no
    /// bytes to write), so the slot an element sequence or an
    /// allocation holds for such an element stays the marker,
    /// and the element denotes the type's one value -- the
    /// judgement the return-place read makes for an unwritten
    /// zero-sized `_0` and the slice machinery's elided-store
    /// rescue makes for a slice element. At any other place
    /// the read stays the `UninitializedRead` the untyped
    /// layer reports.
    fn uninit_read_value(
        &self,
        ty: Option<&Ty>,
        func: String,
        place: String,
    ) -> InterpResult<Value> {
        match ty {
            Some(t) if is_maybe_uninit_ty(t) => Ok(maybe_uninit_form(Value::Uninit)),
            Some(t) => match self.zst_single_value(t) {
                Some(value) => Ok(value),
                None => Err(InterpError::UninitializedRead { func, place }),
            },
            None => Err(InterpError::UninitializedRead { func, place }),
        }
    }

    pub(crate) fn read_resolved_ref<'x>(
        &self,
        frames: &'x [Frame],
        target: &Resolved,
    ) -> InterpResult<Cow<'x, Value>> {
        self.read_resolved_ref_typed(frames, target, None)
    }

    /// [`read_resolved`] for a caller that only inspects the
    /// value -- its form, its length, the shape of a field --
    /// and never consumes it: the borrowed read where it can
    /// judge the position, so an aggregate the caller only
    /// looks at is lent, not cloned; the owned read where the
    /// borrowed one declines, so the value seen is the owned
    /// read's in every case the borrowed read cannot judge.
    /// The judgment reads of place resolution (the storage /
    /// wrapper probes of the dereference walk), the fat-length
    /// fallback of borrow formation, the raw-parts base
    /// denomination, and the vector append form check read
    /// through this: a probe that cloned the whole buffer on
    /// every element access made every access cost the
    /// buffer's length.
    pub(crate) fn read_resolved_peek<'x>(
        &self,
        frames: &'x [Frame],
        target: &Resolved,
    ) -> InterpResult<Cow<'x, Value>> {
        match self.read_resolved_ref(frames, target) {
            Ok(value) => Ok(value),
            Err(_) => self.read_resolved(frames, target).map(Cow::Owned),
        }
    }

    /// [`read_resolved_ref`] with the declared type of the
    /// place being read (see [`read_resolved_typed`]).
    /// The borrowing read's share of the sub-slice
    /// window denomination (see the owned read's window
    /// branch in `read_resolved_typed_impl` and
    /// `view_window_project`): a value target whose
    /// projection holds a sub-slice run followed by a
    /// recorded view step -- the target a reference to a
    /// field of a cast header over a sliced byte buffer
    /// carries, which executed bodies read through (a
    /// `PartialEq` over the cast field above all). The
    /// structural projector this read otherwise applies
    /// keeps the flat byte reading for such a target, so
    /// the window is composed exactly as the owned read
    /// composes it and the view step prices the suffix.
    /// `None` when the target holds no sub-slice run, the
    /// suffix holds no view step, or the window does not
    /// compose -- the borrowed projection keeps those.
    fn subslice_window_view_read(
        &self,
        frames: &[Frame],
        target: &Resolved,
    ) -> Option<InterpResult<Value>> {
        let (prefix, offset, sub_len, suffix) =
            crate::interp::split_subslice_run(target)?;
        if !suffix
            .iter()
            .any(|s| matches!(s, RefProj::View(_)))
        {
            return None;
        }
        let prefix_value = self.read_resolved(frames, &prefix).ok()?;
        let window = self
            .header_buffer_window(frames, &prefix_value, offset, sub_len)
            .map(|read| read.map(Value::Tuple))
            .or_else(|| {
                let fields_fit = match &prefix_value {
                    Value::Enum { fields, .. } => {
                        crate::builtins::vec_real_aggregate_parts(
                            &prefix_value,
                        )
                        .is_none()
                            && offset + sub_len <= fields.len()
                    }
                    _ => true,
                };
                if !fields_fit {
                    return None;
                }
                project_value(
                    prefix_value,
                    &[RefProj::Subslice {
                        offset,
                        len: sub_len,
                    }],
                    "subslice window",
                    "subslice window",
                )
                .ok()
                .map(Ok)
            })?;
        let window = match window {
            Ok(window) => window,
            Err(e) => return Some(Err(e)),
        };
        if suffix.is_empty() {
            return Some(Ok(window));
        }
        self.view_window_project(&window, &suffix)
    }

    pub(crate) fn read_resolved_ref_typed<'x>(
        &self,
        frames: &'x [Frame],
        target: &Resolved,
        ty: Option<&Ty>,
    ) -> InterpResult<Cow<'x, Value>> {
        // The same preparation the owned read performs (see
        // `read_resolved_typed`): a buffer-chain read over a
        // string or vector root still in an abstract or
        // modelled form materialises the root first, so the
        // projection below walks the real aggregate. The
        // ordinary place read (`read_place`) reaches this
        // borrowing form, not the owned one: without the
        // preparation here, the chain reads an executed body
        // performs -- the buffer pointer an executed
        // `Vec::as_mut_ptr` takes out of the wrapper chain
        // above all -- stood still on the abstract form and
        // took the string value itself for the pointer.
        self.materialise_string_root_for_chain(frames, target);
        match target {
            Resolved::Value(base, projection) => {
                if let Some(read) =
                    self.subslice_window_view_read(frames, target)
                {
                    return read.map(Cow::Owned);
                }
                let value = match self.value_target_value(base, projection) {
                    Ok(value) => value,
                    Err(e) => {
                        // A place of a zero-sized type holds the
                        // type's single value, whatever shape the
                        // storage took (see `normalize_for_ty`):
                        // a slice over a storage-less base -- a
                        // `Vec` of zero-sized elements, whose data
                        // pointer is dangling by construction --
                        // has no element storage for the projector
                        // to index, so an index step over the
                        // base pointer is a type mismatch there,
                        // while the read's own verdict is the
                        // element type's one value. Only a type
                        // mismatch is rescued, and only for a type
                        // with a provably single value; every
                        // other outcome is the projector's.
                        if matches!(e, InterpError::TypeMismatch { .. }) {
                            if let Some(single) =
                                ty.and_then(|t| self.zst_single_value(t))
                            {
                                return Ok(Cow::Owned(single));
                            }
                        }
                        return Err(e);
                    }
                };
                if value == Value::Uninit {
                    return self
                        .uninit_read_value(
                            ty,
                            "<constant>".to_string(),
                            "constant aggregate".to_string(),
                        )
                        .map(Cow::Owned);
                }
                // A typed read at the base of an aggregate
                // the requested type does not fit denotes
                // the aggregate's first component (see
                // `value_base_component`).
                if let Some(t) = ty {
                    if let Some(component) = self.value_base_component(&value, t) {
                        return Ok(Cow::Owned(component));
                    }
                }
                Ok(Cow::Owned(value))
            }
            Resolved::Static { .. } | Resolved::Alloc { .. } => {
                Ok(Cow::Owned(self.read_resolved_typed(frames, target, ty)?))
            }
            Resolved::Place {
                frame_pos,
                local,
                projection,
            } => {
                // Union field reads need the typed projector and
                // the owned path's rescue rules; they take the
                // owned read unchanged (the pre-GK behaviour).
                if projection
                    .iter()
                    .any(|step| matches!(step, RefProj::UnionField { .. }))
                {
                    return Ok(Cow::Owned(self.read_resolved_typed(frames, target, ty)?));
                }
                // A windowed element read whose declared type
                // is wider than the window's byte denomination
                // (a reinterpreted slice's element taken
                // through an iterator's pointer, above all):
                // the borrowed projection below prices the
                // index step in the window's own element type
                // and answers with the single byte there,
                // where the owned read constructs the element
                // from the window's bytes at the declared
                // width (see `typed_window_element`). The
                // shape takes the owned read, as union field
                // reads do above.
                if projection
                    .iter()
                    .any(|step| matches!(step, RefProj::Subslice { .. }))
                {
                    if let Some(t) = ty {
                        if matches!(
                            t,
                            Ty::Adt(_) | Ty::Array(..) | Ty::Tuple(_)
                        ) && self
                            .ty_size_full(t)
                            .is_some_and(|size| size > 1)
                        {
                            return Ok(Cow::Owned(
                                self.read_resolved_typed(
                                    frames, target, ty,
                                )?,
                            ));
                        }
                    }
                }
                // A target carrying a recorded denomination
                // (see `RefProj::View`): the byte view prices
                // its steps through the recorded view where it
                // can judge them (see `Interpreter::view_read`);
                // a declined or uninitialised view keeps the
                // borrowed projection below, as in
                // `read_resolved_typed`.
                if let Some(view) = self.view_read(frames, target) {
                    match view {
                        Ok(value) if value != Value::Uninit => {
                            return Ok(Cow::Owned(value));
                        }
                        Ok(_) => {}
                        Err(InterpError::UninitializedRead { .. }) => {}
                        Err(e) => return Err(e),
                    }
                }
                // A sub-slice window target carrying a
                // recorded view step (see
                // `subslice_window_view_read`): the byte
                // view above does not price the window
                // step, and the borrowed projection below
                // would keep the flat byte reading.
                if let Some(read) =
                    self.subslice_window_view_read(frames, target)
                {
                    return read.map(Cow::Owned);
                }
                let frame = &frames[*frame_pos];
                // A handle-held dense byte vector root is
                // projected over a borrow of the stored
                // value (see
                // `read_place_bytevec_projected_ref`): the
                // walk's result is materialised below either
                // way, so the root itself is never cloned.
                if let Some(value) = self
                    .read_place_bytevec_projected_ref(
                        frames, *frame_pos, *local, projection, ty,
                    )
                {
                    return value;
                }
                let base = self.load_local(frame, *local)?;
                let place_desc = if projection.is_empty() {
                    String::new()
                } else {
                    describe_resolved(*local, projection)
                };
                if base == Value::Uninit {
                    if let Some(zst) = self.zst_local_value(frame, *local) {
                        let value = project_value(zst, projection, &frame.func, &place_desc)?;
                        if value == Value::Uninit {
                            return self
                                .uninit_read_value(
                                    ty,
                                    frame.func.clone(),
                                    if projection.is_empty() {
                                        describe_resolved(*local, projection)
                                    } else {
                                        place_desc
                                    },
                                )
                                .map(Cow::Owned);
                        }
                        return Ok(Cow::Owned(value));
                    }
                }
                // The projection's type walk is rooted at the
                // local's declared type, exactly as the owned
                // read's is (see `read_resolved_typed`): the
                // caller's `ty` is the place's *result* type and
                // judges only the uninitialized outcome below.
                // Rooting the walk there instead would judge the
                // wrapper descent against the result type -- for
                // an elided field read, the field's own type --
                // and let the descent take a sibling's contents
                // for the field's value.
                let root_ty = self
                    .program()
                    .get(&frame.func)
                    .and_then(|body| {
                        body.local_ty(Local(*local)).map(|ty| {
                            self.byte_view_place_base_ty(body, *local, ty.clone())
                        })
                    });
                let value = match project_value_ref_ev(
                    Some(self.program()),
                    root_ty,
                    &base,
                    projection,
                    &frame.func,
                    &place_desc,
                ) {
                    Ok(v) if *v != Value::Uninit => v,
                    Ok(_) | Err(InterpError::UninitializedRead { .. }) => {
                        // Mirror the owned read: a single-valued
                        // field denotes its value when nothing was
                        // ever written there.
                        match self.zst_field_value(frame, *local, projection) {
                            Some(v) => return Ok(Cow::Owned(v)),
                            None => {
                                return self
                                    .uninit_read_value(
                                        ty,
                                        frame.func.clone(),
                                        if projection.is_empty() {
                                            describe_resolved(*local, projection)
                                        } else {
                                            place_desc
                                        },
                                    )
                                    .map(Cow::Owned);
                            }
                        }
                    }
                    Err(e) => return Err(e),
                };
                Ok(Cow::Owned(value.into_owned()))
            }
        }
    }
}

impl<'a> Interpreter<'a> {
    /// The projected read over an allocation's root value:
    /// the value walk the read path runs for a handle-held
    /// allocation, and for a memory-backed allocation over
    /// the value its bytes load. An element block's stored
    /// form is a prefix of its extent (it grows on write;
    /// see the allocation arm of `write_resolved`): a read
    /// whose first index step lands past the written prefix
    /// addresses a slot that was never written, and an index
    /// step the projector bounds against the prefix measures
    /// the prefix, not the allocation — both are
    /// uninitialised reads, never guest bounds violations
    /// (a guest panic is control flow, not a read result).
    /// The value of a dynamically sized allocation's
    /// tail field that no write ever materialised, when
    /// the allocation's own extent proves the tail is
    /// empty: the type on record names a DST aggregate
    /// whose recorded descriptor names the read's field
    /// as its unsized tail, and the allocation's size
    /// ends exactly at the tail's offset, so the tail
    /// holds zero elements and reads as the empty
    /// sequence -- the form the tail's own element
    /// writes would have built for it, a tuple of no
    /// elements, for a string tail and a slice tail
    /// alike. A counted handle over an empty string is
    /// the standing shape: the constructor writes the
    /// counts and no data bytes, the fresh allocation's
    /// value holds the counts alone, and every later
    /// read of the data field (the deref that forms the
    /// handle's slice, the raw constructor's own
    /// re-read) meets the field the value never grew.
    /// A tail with bytes in the allocation is not
    /// judged here: its elements live in the byte form,
    /// whose readers answer for it, and a field the
    /// descriptors do not name as the tail keeps the
    /// uninitialised read it was. `None` when the
    /// projection does not end at the tail field
    /// through the root's own entry steps, the type on
    /// record names no DST aggregate, the recorded
    /// instances disagree on which field is the tail,
    /// or the tail is not a sequence kind.
    fn unwritten_dst_tail_value(
        &self,
        id: u64,
        projection: &[RefProj],
    ) -> Option<Value> {
        let (last, head) = projection.split_last()?;
        let RefProj::Field(idx) = last else {
            return None;
        };
        let idx = *idx;
        // The field must be the root aggregate's own:
        // the steps ahead of it are the root's entry
        // steps (the block's slot step, a wrapper's
        // field-0 step, a variant downcast).
        if !head.iter().all(|step| {
            matches!(
                step,
                RefProj::Index(0) | RefProj::Field(0) | RefProj::Downcast(_)
            )
        }) {
            return None;
        }
        let Some(Ty::Adt(name)) = self.alloc_ty(id) else {
            return None;
        };
        let program = self.program();
        let mut judged = false;
        for (key, desc) in program.adt_dst_layouts.iter() {
            if key != &name
                && key.split('<').next().unwrap_or(key.as_str()) != name
            {
                continue;
            }
            if desc.union || desc.tail_field as usize != idx {
                return None;
            }
            // Only a sequence tail has an empty form
            // this judgement can name: a string, or a
            // slice (an array tag is a sized tail, whose
            // field is an ordinary field).
            let tail = desc.tail_ty.trim();
            let is_slice = tail.starts_with('[')
                && tail.ends_with(']')
                && !tail[1..tail.len() - 1].contains(';');
            if tail != "str" && !is_slice {
                return None;
            }
            judged = true;
        }
        if !judged {
            return None;
        }
        // The extent is the length evidence: the
        // allocation ends exactly where the tail
        // begins.
        let offset = self.dst_field_offset(&name, 0, idx)?;
        if u128::from(self.alloc_entry(id)?.size) != u128::from(offset) {
            return None;
        }
        Some(Value::Tuple(Vec::new()))
    }

    fn alloc_projected_read(
        &self,
        base: &Value,
        id: u64,
        projection: &[RefProj],
        ty: Option<&Ty>,
        func: String,
        place_desc: String,
    ) -> InterpResult<Value> {
        let past_unwritten = self.is_elem_block(id)
            && match (base, projection.first()) {
                (Value::Tuple(items), Some(RefProj::Index(i))) => {
                    *i >= items.len()
                }
                _ => false,
            };
        let root_ty = self.alloc_ty(id);

        // An element block's held value can be the flat
        // element tuple: the block's elements are the
        // tuple's fields. A projection formed in the block's
        // byte denomination carries the slot step in front
        // of the element step (a buffer pointer is the
        // block's slot, an element position appends its
        // index), and over the flat tuple the pair
        // double-descends -- the slot step takes element 0
        // and the element step then walks into that element.
        // The pair collapses to the element step alone: a
        // descent into an element's own sequence always
        // carries a further step behind the element step,
        // never this two-step shape. A sub-slice step after
        // the slot step is the same pair in its window form
        // (a slice pattern's `rest @ ..` over a grown
        // vector's buffer, whose pointer is spelled at
        // element 0): the window ranges over the block's
        // elements, not over element 0, so it collapses the
        // same way, judged by the same denomination.
        //
        // The collapse is judged, not assumed: it applies
        // when the block's denomination names the flat
        // element sequence. A type on record for an element
        // block denominates one element (see the demote in
        // `write_resolved`), so a non-sequence record is
        // that judgement; a sequence record denominates the
        // block as one nested value, whose steps the walk
        // below prices through the record. With no record,
        // the held value's own shape judges: a tuple of
        // tuples is a nested array's value (its fields are
        // the outer array's rows, and two index steps walk
        // two genuine levels), while a flat tuple of
        // non-tuples over an element block is an element
        // sequence.
        let flat_element_tuple = match &root_ty {
            Some(t) => {
                !matches!(t, Ty::Array(..) | Ty::Slice(..))
            }
            None => !matches!(
                base,
                Value::Tuple(items) if items
                    .iter()
                    .all(|item| matches!(item, Value::Tuple(_)))
            ),
        };
        let collapsed;
        let projection = if self.is_elem_block(id)
            && matches!(base, Value::Tuple(_))
            && flat_element_tuple
            && matches!(
                projection,
                [RefProj::Index(0), RefProj::Index(_) | RefProj::Subslice { .. }, ..]
            )
        {
            collapsed = projection[1..].to_vec();
            &collapsed
        } else {
            projection
        };
        let value = match self.project_value_ref_t(
            base,
            projection,
            &func,
            &place_desc,
            root_ty,
        ) {
            Ok(v) => v,
            Err(e) => {
                if matches!(e, InterpError::UninitializedRead { .. }) {
                    if let Some(empty) =
                        self.unwritten_dst_tail_value(id, projection)
                    {
                        return Ok(empty);
                    }
                }
                let prefix_bounds = is_index_oob_error(&e);
                if past_unwritten || prefix_bounds {
                    return self.uninit_read_value(ty, func, place_desc);
                }
                return Err(e);
            }
        };
        if value == Value::Uninit {
            if let Some(empty) = self.unwritten_dst_tail_value(id, projection) {
                return Ok(empty);
            }
            return self.uninit_read_value(ty, func, place_desc);
        }
        Ok(value)
    }

    /// The byte-priced reads of a memory-backed allocation
    /// (see the allocation arm of `read_resolved_typed`): a
    /// byte-displaced position reads the value the caller's
    /// type names at the displaced address; a position the
    /// mirror pricing denominates loads through the codec at
    /// its address; an element position of a raw block loads
    /// the element through the codec at its byte address,
    /// priced by the caller's element type or — for an
    /// untyped bulk access — by the block's recorded element
    /// width, whose bytes construct the unsigned word the
    /// bulk paths carry. `None` when no byte pricing judges
    /// the position: the whole-value walk then runs over the
    /// value the allocation's bytes load.
    fn alloc_memory_read(
        &self,
        frames: &[Frame],
        target: &Resolved,
        projection: &[RefProj],
        ty: Option<&Ty>,
        func: &str,
        place_desc: &str,
    ) -> Option<InterpResult<Value>> {
        let Resolved::Alloc {
            id,
            projection: original,
        } = target
        else {
            return None;
        };
        let id = *id;
        let addr = self.alloc_addrs.borrow().get(&id).copied()?;
        let codec = &self.codec_lenient;
        // A byte-displaced position (the target's own first
        // step, before the element-block translation): the
        // displacement denominates in bytes over the block's
        // storage.
        if let Some(RefProj::ByteOffset(d)) = original.first() {
            if *d < 0 {
                return None;
            }
            let at = addr.checked_add(*d as u64)?;
            // With steps remaining, the position's value is
            // the aggregate the steps walk into: the element
            // type on record for the block denominates it
            // when the displacement is a whole number of
            // elements (a bucket field read through a
            // byte-displaced pointer is the canonical case).
            // A lone byte-displaced read with no type
            // evidence keeps the byte denomination.
            let recorded = if original.len() > 1
                && matches!(
                    original.get(1),
                    Some(RefProj::Field(_)) | Some(RefProj::Downcast(_))
                )
            {
                self.alloc_ty(id).and_then(|t| {
                    let size = self.ty_size_full(&t)?;
                    if size == 0 || (*d as u64) % size != 0 {
                        return None;
                    }
                    let value =
                        codec.load(&self.memory.borrow(), at, &t).ok()?;
                    // The recorded denomination stands
                    // only when the element it loads can
                    // take the remaining steps: a record
                    // naming a narrower type than the
                    // element (a byte type a control-region
                    // copy left on a table block) loads a
                    // scalar the steps cannot enter, and
                    // the caller's own denomination must
                    // judge the read instead.
                    match self.project_value_ref_t(
                        &value,
                        &original[1..],
                        func,
                        place_desc,
                        Some(t.clone()),
                    ) {
                        Ok(_) => Some((t, value)),
                        Err(_) => None,
                    }
                })
            } else {
                None
            };
            let (value, value_ty) = match (ty, recorded) {
                (_, Some((t, value))) => (value, Some(t)),
                (Some(t), None) => (
                    match codec.load(&self.memory.borrow(), at, t) {
                        Ok(v) => v,
                        Err(e) => {
                            return None;
                        }
                    },
                    Some(t.clone()),
                ),
                (None, Some((t, value))) => (value, Some(t)),
                (None, None) => {
                    let mut buf = [0u8; 1];
                    let value = match self.memory.borrow().read_span(at, &mut buf) {
                        Ok(Some(crate::interp::guestmem::InitSpan::AllInit)) => {
                            Value::Uint(u128::from(buf[0]))
                        }
                        Ok(_) => {
                            Value::Uninit
                        }
                        Err(_) => return None,
                    };
                    (value, None)
                }
            };
            if original.len() > 1 {
                let projected = self.project_value_ref_t(
                    &value,
                    &original[1..],
                    func,
                    place_desc,
                    value_ty,
                );
                return Some(projected.and_then(|v| {
                    if v == Value::Uninit {
                        self.uninit_read_value(
                            ty,
                            func.to_string(),
                            place_desc.to_string(),
                        )
                    } else {
                        Ok(v)
                    }
                }));
            }
            return Some(if value == Value::Uninit {
                self.uninit_read_value(ty, func.to_string(), place_desc.to_string())
            } else {
                Ok(value)
            });
        }
        // A position the mirror pricing denominates in bytes
        // (a typed root's own positions). Element blocks
        // decline the mirror pricing: the type on record for
        // a block denominates its elements, not a root value
        // the projection walks into -- pricing an element
        // position as a walk into the recorded type reads the
        // element's own first field where the element itself
        // is meant (a box's array, read back for its length
        // metadata, is the canonical case). The element
        // paths below price a block's positions.
        if !self.is_elem_block(id) {
            if let Some((at, leaf_ty)) = self.mirror_position(frames, target) {
            if let Ok(value) = codec.load(&self.memory.borrow(), at, &leaf_ty) {
                    return Some(if value == Value::Uninit {
                        self.uninit_read_value(
                            ty,
                            func.to_string(),
                            place_desc.to_string(),
                        )
                    } else {
                        Ok(value)
                    });
                }
            }
        }
        if !self.is_elem_block(id) {
            return None;
        }
        match projection.first() {
            Some(RefProj::Index(i)) => {
                let i = *i;
                // A position inside the element through a
                // union field: the field's value decodes from
                // its byte image at the element's position,
                // priced at the union's stride (see
                // `alloc_union_field_read`).
                if let Some(RefProj::UnionField { idx, table }) =
                    projection.get(1)
                {
                    return self.alloc_union_field_read(
                        id, addr, i, *idx, *table, &projection[2..],
                        func, place_desc,
                    );
                }
                // Two index steps in a row: the first names
                // a position in the block's flat sequence
                // (a slice base formed at the block's first
                // element) and the second continues from it,
                // unless the value stored at the first
                // position is itself an aggregate the second
                // index ranges over (a nested array value in
                // the block) -- the reading
                // `seq_element_target` gives sequence
                // targets, mirrored for reads. Without it
                // the pair resolves through the block's
                // handle-held value, whose element sequence
                // ends where the value was first built,
                // while the block's bytes run on (a grown
                // vector buffer read back by index).
                if let Some(RefProj::Index(j)) = projection.get(1) {
                    let j = *j;
                    let head_target = Resolved::Alloc {
                        id,
                        projection: vec![RefProj::Index(i)],
                    };
                    if let Some(Ok(head_value)) = self
                        .alloc_memory_read(
                            frames,
                            &head_target,
                            &[RefProj::Index(i)],
                            None,
                            func,
                            place_desc,
                        )
                    {
                        // The shape judgement alone cannot
                        // tell a nested sequence from a
                        // composite element: a tuple element
                        // has enough items to absorb the
                        // second index into its own fields.
                        // The block's recorded denomination
                        // judges: an element type that is not
                        // a sequence names elements the
                        // second index does not range over,
                        // and the pair flattens as for any
                        // other head value.
                        let type_absorbs = match self.alloc_ty(id) {
                            Some(Ty::Array(..) | Ty::Slice(..)) => true,
                            Some(_) => false,
                            None => true,
                        };
                        let absorbs = type_absorbs
                            && match &head_value {
                                Value::Tuple(items) => j < items.len(),
                                Value::Bytes(bytes) => j < bytes.len(),
                                _ => false,
                            };
                        if !absorbs {
                            let mut flat =
                                vec![RefProj::Index(i + j)];
                            flat.extend_from_slice(&projection[2..]);
                            let flat_target = Resolved::Alloc {
                                id,
                                projection: flat.clone(),
                            };
                            return self.alloc_memory_read(
                                frames,
                                &flat_target,
                                &flat,
                                ty,
                                func,
                                place_desc,
                            );
                        }
                    }
                }
                // An index step followed by a window step:
                // the index names a position in the block's
                // flat sequence (a slice base formed at one
                // of the block's elements -- a grown vector's
                // buffer pointer is spelled at element 0) and
                // the window ranges from that position, unless
                // the value stored at the position is itself
                // a sequence the window ranges over (a nested
                // array value in the block) -- the reading the
                // two-index case above gives sequence targets,
                // mirrored for windows. Without it the pair
                // resolves through the element at the
                // position, and the window is checked against
                // that element's own length (a scalar element
                // reports length 1, and the window past it is
                // a spurious out-of-range panic).
                if let Some(RefProj::Subslice { offset, len }) =
                    projection.get(1)
                {
                    let (offset, len) = (*offset, *len);
                    let head_target = Resolved::Alloc {
                        id,
                        projection: vec![RefProj::Index(i)],
                    };
                    if let Some(Ok(head_value)) = self.alloc_memory_read(
                        frames,
                        &head_target,
                        &[RefProj::Index(i)],
                        None,
                        func,
                        place_desc,
                    ) {
                        let type_absorbs = match self.alloc_ty(id) {
                            Some(Ty::Array(..) | Ty::Slice(..)) => true,
                            Some(_) => false,
                            None => true,
                        };
                        let absorbs = type_absorbs
                            && match &head_value {
                                Value::Tuple(items) => {
                                    offset + len <= items.len()
                                }
                                Value::Bytes(bytes) => {
                                    offset + len <= bytes.len()
                                }
                                _ => false,
                            };
                        if !absorbs {
                            if let Some(head) = i.checked_add(offset) {
                                let mut flat = vec![RefProj::Subslice {
                                    offset: head,
                                    len,
                                }];
                                flat.extend_from_slice(&projection[2..]);
                                let flat_target = Resolved::Alloc {
                                    id,
                                    projection: flat.clone(),
                                };
                                return self.alloc_memory_read(
                                    frames,
                                    &flat_target,
                                    &flat,
                                    ty,
                                    func,
                                    place_desc,
                                );
                            }
                        }
                    }
                }
                // An index step followed by a byte
                // displacement: pointer arithmetic on an
                // element position appends its displacement
                // in bytes at the projection's tail (an
                // iterator advancing from a slice base formed
                // inside the block is the canonical case).
                // When the block's recorded element
                // denomination prices the displacement as a
                // whole number of elements, the pair names
                // the element that far along the block's flat
                // sequence, and the read continues there;
                // any other displacement is a position
                // inside the element itself and falls to the
                // element-value projection below.
                if let Some(RefProj::ByteOffset(d)) = projection.get(1) {
                    let d = *d;
                    if d >= 0 {
                        let mut elem_size: Option<u64> = None;
                        if let Some(t) = self.alloc_ty(id) {
                            elem_size = match &t {
                                Ty::Array(elem, _)
                                | Ty::Slice(elem) => {
                                    self.ty_size_full(elem)
                                }
                                _ => self.ty_size_full(&t),
                            };
                        }
                        if elem_size.is_none() {
                            elem_size = self.elem_block_width(id);
                        }
                        if let Some(size) = elem_size {
                            if size > 0 && (d as u64) % size == 0 {
                                if let Some(flat_i) =
                                    i.checked_add((d as u64 / size) as usize)
                                {
                                    let mut flat =
                                        vec![RefProj::Index(flat_i)];
                                    flat.extend_from_slice(
                                        &projection[2..],
                                    );
                                    let flat_target =
                                        Resolved::Alloc {
                                            id,
                                            projection: flat.clone(),
                                        };
                                    return self.alloc_memory_read(
                                        frames,
                                        &flat_target,
                                        &flat,
                                        ty,
                                        func,
                                        place_desc,
                                    );
                                }
                            }
                        }
                    }
                }
                // The denominations an element position can
                // carry, in the order they are trusted: the
                // caller's own type, the element type on
                // record for the block, the element width on
                // record, and the byte denomination. A raw
                // block mixes denominations (a table's buckets
                // under one type, its control bytes as bytes),
                // so a denomination is only taken when the
                // position it names lands inside the block's
                // extent and loads there; the first one that
                // does stands.
                let extent = self
                    .alloc_entry(id)
                    .map(|info| info.size)
                    .unwrap_or(0);
                let mut denominations: Vec<(Option<Ty>, u64)> = Vec::new();
                if let Some(t) = ty {
                    if let Some(size) = self.ty_size_full(t) {
                        denominations.push((Some(t.clone()), size));
                    }
                }
                if ty.is_none() || projection.len() > 1 {
                    if let Some(t) = self.alloc_ty(id) {
                        if let Some(size) = self.ty_size_full(&t) {
                            // A recorded sequence type that
                            // spans the whole block is the
                            // block's root, not an element
                            // denomination: an index over it
                            // names one of the sequence's
                            // elements (a boxed array read
                            // back through a slice). A
                            // sequence type smaller than the
                            // block denominates its elements,
                            // as recorded.
                            if size == extent {
                                if let Ty::Array(elem, _)
                                | Ty::Slice(elem) = &t
                                {
                                    if let Some(esize) =
                                        self.ty_size_full(elem)
                                    {
                                        denominations.push((
                                            Some((**elem).clone()),
                                            esize,
                                        ));
                                    }
                                }
                            }
                            denominations.push((Some(t), size));
                        }
                    }
                    if let Some(width) = self.elem_block_width(id) {
                        denominations.push((None, width));
                    }
                }
                denominations.push((None, 1));
                let mut found: Option<(Ty, Value)> = None;
                let mut found_untyped: Option<Value> = None;
                let mut found_untyped_width: u64 = 0;
                for (elem_ty, elem_size) in denominations {
                    if elem_size == 0 {
                        continue;
                    }
                    let Some(at) = (i as u64)
                        .checked_mul(elem_size)
                        .and_then(|off| addr.checked_add(off))
                    else {
                        continue;
                    };
                    if at + elem_size > addr + extent {
                        continue;
                    }
                    match &elem_ty {
                        Some(t) => {
                            if let Ok(v) =
                                codec.load(&self.memory.borrow(), at, t)
                            {
                                // With steps remaining, the
                                // denomination only stands when
                                // the element it loads can take
                                // them: the caller's leaf type
                                // denominates a lone index, not
                                // the outer step of a walk into
                                // an aggregate element.
                                if projection.len() > 1 {
                                    // An index step over a
                                    // scalar element is the
                                    // projector's byte-storage
                                    // reading, not this walk's
                                    // next element: the
                                    // denomination that loaded
                                    // a scalar cannot take an
                                    // index step.
                                    if matches!(
                                        projection.get(1),
                                        Some(RefProj::Index(_))
                                            | Some(RefProj::Field(_))
                                            | Some(RefProj::Downcast(_))
                                    ) && matches!(
                                        v,
                                        Value::Bool(_)
                                            | Value::Int(_)
                                            | Value::Uint(_)
                                            | Value::Float(_)
                                            | Value::Float128(_)
                                            | Value::Unit
                                    ) {
                                        continue;
                                    }
                                    if let Ok(projected) = self
                                        .project_value_ref_t(
                                            &v,
                                            &projection[1..],
                                            func,
                                            place_desc,
                                            Some(t.clone()),
                                        )
                                    {
                                        return Some(
                                            if projected
                                                == Value::Uninit
                                            {
                                                self.uninit_read_value(
                                                    ty,
                                                    func.to_string(),
                                                    place_desc
                                                        .to_string(),
                                                )
                                            } else {
                                                Ok(projected)
                                            },
                                        );
                                    }
                                    continue;
                                }
                                found = Some((t.clone(), v));
                                break;
                            }
                        }
                        None => {
                            if elem_size > 16 {
                                continue;
                            }
                            let mut buf = [0u8; 16];
                            let span = self
                                .memory
                                .borrow()
                                .read_span(at, &mut buf[..elem_size as usize]);
                            let element = match span {
                                Ok(Some(
                                    crate::interp::guestmem::InitSpan::AllInit,
                                )) => {
                                    let mut bits: u128 = 0;
                                    for (k, b) in buf[..elem_size as usize]
                                        .iter()
                                        .enumerate()
                                    {
                                        bits |= u128::from(*b) << (8 * k);
                                    }
                                    Value::Uint(bits)
                                }
                                Ok(Some(
                                    crate::interp::guestmem::InitSpan::AllUninit,
                                )) => Value::Uninit,
                                _ => continue,
                            };
                            found_untyped = Some(element);
                            found_untyped_width = elem_size;
                            break;
                        }
                    }
                }
                // A position no denomination above priced:
                // the index can still name a byte offset into
                // the block (the element-block translation
                // of a byte-displaced pointer keeps the byte
                // number as the index), with the element
                // type on record denominating the aggregate
                // the remaining steps walk into. The steps
                // must enter a field past the first -- a
                // one-field step over a byte-sized record is
                // a wrapper's, which the byte denomination
                // below serves -- and the offset must be a
                // whole number of elements landing inside
                // the extent. A field-0 step takes this
                // pricing as well when the position was
                // denominated by a displaced pointer (the
                // target carries a byte-offset step): the
                // step then enters the element's own wrapper
                // chain (a string field's pointer leaf is
                // the canonical shape), which the byte
                // denomination cannot serve -- it would hand
                // back the element's first byte as the
                // field's value. A plain index walk carries
                // no such denomination: its positions are
                // byte composition (the hash tables' control
                // bytes are the canonical shape), and the
                // byte denomination below serves them.
                if found.is_none() && projection.len() > 1 {
                    if let Some(RefProj::Field(k)) = projection.get(1) {
                        if let Some(t) = self.alloc_ty(id) {
                            if let Some(size) = self.ty_size_full(&t) {
                                if (*k >= 1
                                    || (size > 1
                                        && original.iter().any(|step| matches!(
                                            step,
                                            RefProj::ByteOffset(_)
                                        ))))
                                    && size > 0
                                    && (i as u64) % size == 0
                                    && (i as u64) + size <= extent
                                {
                                        let at = addr + i as u64;
                                        if let Ok(element) = codec.load(
                                            &self.memory.borrow(),
                                            at,
                                            &t,
                                        ) {
                                            let projected = self
                                                .project_value_ref_t(
                                                    &element,
                                                    &projection[1..],
                                                    func,
                                                    place_desc,
                                                    Some(t),
                                                );
                                            return Some(projected
                                                .and_then(|v| {
                                                    if v == Value::Uninit {
                                                        self.uninit_read_value(
                                                            ty,
                                                            func.to_string(),
                                                            place_desc
                                                                .to_string(),
                                                        )
                                                    } else {
                                                        Ok(v)
                                                    }
                                                }));
                                        }
                                }
                            }
                        }
                    }
                }
                let (elem_ty, element) = match (found, found_untyped) {
                    (Some((t, v)), _) => (Some(t), v),
                    (None, Some(v)) => (None, v),
                    (None, None) => return None,
                };
                if projection.len() > 1 {
                    // A byte-denomination element whose
                    // remaining steps walk into one-field
                    // wrappers (a control byte's `MaybeUninit`
                    // shell is the canonical shape): the byte
                    // was stored under those wrappers -- the
                    // fill writes carry them -- so the element
                    // takes the wrapper form back for the
                    // projection to walk into, one layer per
                    // leading field step.
                    let element = if elem_ty.is_none()
                        && found_untyped_width == 1
                        && matches!(element, Value::Uint(_))
                    {
                        let mut wrapped = element;
                        for step in &projection[1..] {
                            if matches!(step, RefProj::Field(0)) {
                                wrapped = Value::Enum {
                                    variant: 0,
                                    fields: vec![wrapped],
                                };
                            } else {
                                break;
                            }
                        }
                        wrapped
                    } else {
                        element
                    };
                    let projected = self.project_value_ref_t(
                        &element,
                        &projection[1..],
                        func,
                        place_desc,
                        elem_ty,
                    );
                    return Some(projected.and_then(|v| {
                        if v == Value::Uninit {
                            self.uninit_read_value(
                                ty,
                                func.to_string(),
                                place_desc.to_string(),
                            )
                        } else {
                            Ok(v)
                        }
                    }));
                }
                Some(if element == Value::Uninit {
                    self.uninit_read_value(
                        ty,
                        func.to_string(),
                        place_desc.to_string(),
                    )
                } else {
                    Ok(element)
                })
            }
            Some(RefProj::Subslice { offset, len }) => {
                // A window followed by an index step names
                // one of the window's elements: the pair is
                // the flat index `offset + j` over the block,
                // with the steps after the index walking into
                // that element, and the index arm's
                // denominations (the caller's leaf type above
                // all) judge the read -- the window arm's own
                // denominations cannot: they need a slice
                // type or an element record, and a read
                // through a dereferenced array (a boxed array
                // indexed through its slice view) carries
                // neither, only the element type it reads.
                if let Some(RefProj::Index(j)) = projection.get(1) {
                    if let Some(head) = offset.checked_add(*j) {
                        let mut flat = vec![RefProj::Index(head)];
                        flat.extend_from_slice(&projection[2..]);
                        let flat_target = Resolved::Alloc {
                            id,
                            projection: flat.clone(),
                        };
                        return self.alloc_memory_read(
                            frames,
                            &flat_target,
                            &flat,
                            ty,
                            func,
                            place_desc,
                        );
                    }
                }
                // A window followed by a window step: the
                // pair is the inner window ranged from the
                // outer window's start (a slice of a slice --
                // a split's remainder indexed again is the
                // canonical case), composed here like the
                // index pair above; without it the arm below
                // would load the outer window and drop the
                // remaining steps on the floor.
                if let Some(RefProj::Subslice {
                    offset: inner_offset,
                    len: inner_len,
                }) = projection.get(1)
                {
                    let (inner_offset, inner_len) =
                        (*inner_offset, *inner_len);
                    if inner_offset + inner_len <= *len {
                        if let Some(head) =
                            offset.checked_add(inner_offset)
                        {
                            let mut flat = vec![RefProj::Subslice {
                                offset: head,
                                len: inner_len,
                            }];
                            flat.extend_from_slice(&projection[2..]);
                            let flat_target = Resolved::Alloc {
                                id,
                                projection: flat.clone(),
                            };
                            return self.alloc_memory_read(
                                frames,
                                &flat_target,
                                &flat,
                                ty,
                                func,
                                place_desc,
                            );
                        }
                    }
                }
                // The window's element denomination: the
                // slice type the caller names, or -- when it
                // names none -- the block's own element
                // record (this arm serves element blocks,
                // whose recorded type is their element type):
                // a window formed over a buffer block (a
                // writer's remaining-bytes view) carries no
                // slice type at its read sites, and pricing
                // it by anything else loses the window.
                let (elem_ty, elem_size) = match ty {
                    Some(Ty::Slice(elem)) => {
                        let elem = elem.as_ref().clone();
                        let size = self.ty_size(&elem)?;
                        (elem, size)
                    }
                    _ => {
                        let elem = self.alloc_ty(id)?;
                        let size = self.ty_size(&elem)?;
                        (elem, size)
                    }
                };
                if elem_size == 0 {
                    return None;
                }
                let mut items = Vec::with_capacity(*len);
                for k in 0..*len {
                    let at = addr.checked_add(
                        (*offset as u64 + k as u64).checked_mul(elem_size)?,
                    )?;
                    items.push(codec.load(&self.memory.borrow(), at, &elem_ty).ok()?);
                }
                Some(Ok(Value::Tuple(items)))
            }
            _ => None,
        }
    }

    pub(crate) fn read_resolved(
        &self,
        frames: &[Frame],
        target: &Resolved,
    ) -> InterpResult<Value> {
        self.read_resolved_typed(frames, target, None)
    }

    /// The flat-storage read (see the offer in
    /// [`Self::read_resolved_typed`]): a read through a
    /// pointer displaced into the byte storage an allocation
    /// or static root holds as [`Value::Bytes`] or as a
    /// dense byte vector. The storage
    /// is its own denomination -- its bytes are the value --
    /// so no recorded type or layout is needed to price the
    /// read (the byte view above declines a root with no type
    /// on record, which is how the fabricated storages -- a
    /// signal frame, a process argument string -- arrive
    /// here, and the structural projector has no byte-level
    /// view of a whole value's storage to reinterpret): the
    /// projection's steps are byte steps (a byte offset, or
    /// an index into the flat storage, the only element
    /// denomination it has), at least one of them a positive
    /// displacement -- the undisplaced shapes (a whole-value
    /// read, an indexed element read) are the ordinary path's
    /// own cases and keep its answers. A handle-held storage
    /// also serves an undisplaced byte-width read: the
    /// storage value is the buffer itself, so the ordinary
    /// path's indexed answer is the byte at the position,
    /// and serving it here only skips the whole-value clone
    /// the structural read would project out of. The read's width is
    /// the declared width of the scalar the caller's evidence
    /// names, else the one byte a byte read carries (the
    /// width rule of the write side's
    /// `bytes_storage_splice`). The read applies only when
    /// the whole width lands inside the storage; anything
    /// else declines and the ordinary paths judge the read,
    /// so an out-of-range displaced read keeps the projection
    /// error it has today. Element blocks decline: their base
    /// pointer denotes element 0 of the element tuple, a
    /// denomination the allocation arm below already applies.
    /// Whether the target's root holds a flat byte value
    /// in a handle store (a byte string or a dense byte
    /// vector in an allocation handle or a static handle):
    /// the storages `bytes_storage_read` serves out of the
    /// handle, as opposed to guest-memory flat blocks.
    fn target_handle_flat(&self, target: &Resolved) -> bool {
        match target {
            Resolved::Alloc { id, .. } => {
                matches!(
                    self.alloc_handles.borrow().get(id),
                    Some(
                        Value::Bytes(_)
                            | Value::ByteVec { .. }
                    )
                )
            }
            Resolved::Static { name, .. } => {
                self.static_is_handle_held(name)
                    && matches!(
                        self.static_handles.borrow().get(name),
                        Some(
                            Value::Bytes(_)
                                | Value::ByteVec { .. }
                        )
                    )
            }
            _ => false,
        }
    }

    fn bytes_storage_read(
        &self,
        target: &Resolved,
        ty: Option<&Ty>,
    ) -> Option<InterpResult<Value>> {
        let projection: &[RefProj] = match target {
            Resolved::Alloc { id, projection } => {
                if self.is_elem_block(*id) {
                    return None;
                }
                projection
            }
            Resolved::Static { projection, .. } => projection,
            _ => return None,
        };
        if projection.is_empty() {
            return None;
        }
        // The projection's byte position: every step over a
        // flat storage is a byte step, and the read is the
        // displaced shape only when some step displaces.
        let mut pos: usize = 0;
        let mut displaced = false;
        for step in projection {
            match step {
                RefProj::ByteOffset(d) if *d >= 0 => {
                    if *d > 0 {
                        displaced = true;
                    }
                    pos = pos.checked_add(*d as usize)?;
                }
                RefProj::Index(i) => {
                    pos = pos.checked_add(*i)?;
                }
                _ => return None,
            }
        }
        // The read's width and shape: the declared scalar
        // width when the caller's evidence names a scalar,
        // else the single byte a byte read carries.
        let shape = ty.and_then(scalar_shape_of_ty);
        let width = match &shape {
            Some(shape) if shape.bits() % 8 == 0 => {
                let width = (shape.bits() / 8) as usize;
                if width == 0 || width > 16 {
                    return None;
                }
                width
            }
            _ => 1,
        };
        let end = pos.checked_add(width)?;
        let mut handle_flat = false;
        let bytes: Vec<u8> = match target {
            Resolved::Alloc { id, .. } => {
                // A flat byte block's bytes live in its guest
                // memory (see `alloc_insert`); a handle-held
                // byte value (a byte string stored into a
                // typed allocation) answers from the handle.
                if let Some(value) = self.alloc_handles.borrow().get(id) {
                    match value {
                        Value::Bytes(bytes) if end <= bytes.len() => {
                            handle_flat = true;
                            bytes[pos..end].to_vec()
                        }
                        // A dense byte vector's stored
                        // prefix is the same flat storage:
                        // its bytes are the value's bytes,
                        // and a position in the unstored
                        // tail is uninitialised, not a byte
                        // of the storage.
                        Value::ByteVec { bytes, len, .. }
                            if end
                                <= (*len as usize)
                                    .min(bytes.len()) =>
                        {
                            handle_flat = true;
                            bytes[pos..end].to_vec()
                        }
                        _ => return None,
                    }
                } else {
                    let info = self.alloc_entry(*id)?;
                    if !info.flat_bytes {
                        return None;
                    }
                    let len =
                        info.layout.map(|(size, _)| size).unwrap_or(0) as usize;
                    if end > len {
                        return None;
                    }
                    let addr = self.alloc_addrs.borrow().get(id).copied()?;
                    let mut buf = vec![0u8; width];
                    self.memory
                        .borrow()
                        .read_bytes(addr + pos as u64, &mut buf)
                        .ok()?;
                    buf
                }
            }
            Resolved::Static { name, .. } => {
                if self.static_is_handle_held(name) {
                    let store = self.static_handles.borrow();
                    match store.get(name) {
                        Some(Value::Bytes(bytes)) if end <= bytes.len() => {
                            handle_flat = true;
                            bytes[pos..end].to_vec()
                        }
                        Some(Value::ByteVec { bytes, len, .. })
                            if end
                                <= (*len as usize)
                                    .min(bytes.len()) =>
                        {
                            handle_flat = true;
                            bytes[pos..end].to_vec()
                        }
                        _ => return None,
                    }
                } else {
                    // A flat byte static's content is its
                    // statics-region bytes (see `static_value`).
                    let addr = self.static_address(name);
                    let mem = self.memory.borrow();
                    match mem.allocation_info(addr) {
                        Some(info) if info.flat_bytes => {
                            let len =
                                info.layout.map(|(size, _)| size).unwrap_or(0) as usize;
                            if end > len {
                                return None;
                            }
                            let mut buf = vec![0u8; end - pos];
                            match mem.read_bytes(addr + pos as u64, &mut buf) {
                                Ok(()) => buf,
                                Err(_) => return None,
                            }
                        }
                        _ => return None,
                    }
                }
            }
            _ => unreachable!("the target kinds were matched above"),
        };
        if !displaced && !(handle_flat && width == 1) {
            return None;
        }
        Some(match &shape {
            Some(shape) => {
                let mut bits: u128 = 0;
                for (k, byte) in bytes.iter().enumerate() {
                    bits |= u128::from(*byte) << (8 * k);
                }
                self.construct_scalar(bits, shape)
            }
            None => Ok(Value::Uint(u128::from(bytes[0]))),
        })
    }

    /// [`read_resolved`] with the declared type of the place
    /// being read, when the caller knows it (a MIR place read
    /// passes its place's type; a bulk copy passes its element
    /// type). The type judges only the uninitialized outcome:
    /// a read that finds nothing but the uninitialized marker
    /// at a `MaybeUninit` place yields that type's value (see
    /// [`Self::uninit_read_value`]); every other outcome --
    /// values and errors alike -- is the untyped read's.
    /// The component a typed read at the base of an
    /// aggregate value denotes: the component the storage
    /// begins with -- the first element (a tuple's element
    /// 0, an ADT value's field 0), descended through while
    /// the component at hand does not fit the requested
    /// type, until a component that fits is reached. A raw
    /// address at an aggregate's base -- the address an
    /// element pointer formed over an interned constant
    /// carries once it has been flattened to an address,
    /// above all -- denotes the storage the aggregate
    /// occupies, and a typed load there loads the component
    /// the storage begins with, exactly as a dereference of
    /// an element block's base pointer denotes its first
    /// element (see the `Deref` arm of place resolution).
    /// The descent matters where the storage's first
    /// component is itself an aggregate: the element
    /// pointer into a collect-built buffer of one-field
    /// structs, flattened to the buffer's interned address,
    /// denotes the first element's field, two descents down
    /// (the element tuple, then the struct's field 0), and
    /// a one-descent judgement hands the load the whole
    /// buffer value instead. The components are judged in
    /// the value model's own order, the order the addresses
    /// were priced in. `None` for a base that is not an
    /// aggregate, an aggregate with no first component, or
    /// a descent that reaches no component the requested
    /// type fits -- the stored form stands for those, as
    /// before.
    fn value_base_component(&self, value: &Value, ty: &Ty) -> Option<Value> {
        if value_fits_ty(value, ty) {
            return None;
        }
        let mut cur = value.clone();
        loop {
            let first = match &cur {
                Value::Tuple(items) => items.first()?.clone(),
                Value::Enum { fields, .. } => fields.first()?.clone(),
                // A vector value in its sparse form begins
                // with its first stored element, and a
                // repeated array with the element its first
                // slot holds: the same first component, in
                // the sequence forms the value model keeps.
                Value::SparseVec { elems, .. } => elems.first()?.clone(),
                Value::Repeated { .. } => cur.repeated_at(0)?,
                _ => return None,
            };
            if value_fits_ty(&first, ty) {
                return Some(first);
            }
            cur = first;
        }
    }

    pub(crate) fn read_resolved_typed(
        &self,
        frames: &[Frame],
        target: &Resolved,
        ty: Option<&Ty>,
    ) -> InterpResult<Value> {
        self.materialise_string_root_for_chain(frames, target);
        let r = self.read_resolved_typed_impl(frames, target, ty);
        // A scalar-typed read over storage holding a fieldless
        // enum value: the storage's bytes ARE the discriminant
        // (an element of a `#[repr(u8)]` enum array read
        // through the `*const u8` the guest cast from the enum
        // slice, above all -- std's escape formatting hands
        // exactly such a slice to its sinks), so the read
        // answers with the discriminant in the declared scalar
        // type, exactly as the same position loads through the
        // codec when the storage lives in guest memory. The
        // conversion is judged from the storage position's own
        // declared type (the enum the projection ends at),
        // which keys the tag table; any shape that evidence
        // does not cover keeps the stored form, as before.
        if let (Ok(v), Some(t)) = (&r, ty) {
            if let Value::Enum { variant, fields } = v {
                if fields.is_empty()
                    && matches!(t, Ty::Uint(_) | Ty::Int(_) | Ty::Bool)
                {
                    if let Some(converted) =
                        self.fieldless_enum_scalar(frames, target, *variant, t)
                    {
                        return Ok(converted);
                    }
                }
            }
        }
        r
    }

    /// The scalar a fieldless enum value stored at `target`
    /// denotes under the declared scalar type `ty`: the
    /// variant's discriminant, wrapped to the scalar's width.
    /// The discriminant table comes from the storage
    /// position's own evidence: a projection ending inside a
    /// union field walks the field's recorded scalar shape
    /// (whose `FieldlessEnum` leaf carries the discriminants),
    /// and a projection over ordinary storage walks the
    /// declared types to the enum ADT, whose recorded tag
    /// table carries them (as the tag scalar's bit pattern,
    /// already sign-extended for a signed tag). `None` when
    /// neither evidence covers the position -- a second union
    /// step, a shape the walk cannot step, a niche-encoded or
    /// single-variant enum (which stores no tag of its own):
    /// the stored form stands, as before.
    fn fieldless_enum_scalar(
        &self,
        frames: &[Frame],
        target: &Resolved,
        variant: u32,
        ty: &Ty,
    ) -> Option<Value> {
        let (root_ty, projection): (Option<Ty>, &[RefProj]) = match target {
            Resolved::Place {
                frame_pos,
                local,
                projection,
            } => {
                let frame = frames.get(*frame_pos)?;
                let root = self
                    .program()
                    .get(&frame.func)
                    .and_then(|body| body.local_ty(Local(*local)))
                    .cloned();
                (root, projection)
            }
            Resolved::Static { name, projection } => {
                (self.static_ty(name), projection)
            }
            Resolved::Alloc { id, projection } => (self.alloc_ty(*id), projection),
            Resolved::Value(..) => return None,
        };
        let bits: i128 = match projection
            .iter()
            .position(|s| matches!(s, RefProj::UnionField { .. }))
        {
            Some(pos) => {
                let RefProj::UnionField { idx, table } = projection[pos] else {
                    unreachable!("the position names a union field step");
                };
                let mut shape = self
                    .program()
                    .union_tables
                    .get(table)?
                    .get(idx)?
                    .clone()?;
                for step in &projection[pos + 1..] {
                    shape = Self::shape_step(&shape, step)?;
                }
                let crate::ir::ScalarShape::FieldlessEnum {
                    discriminants, ..
                } = &shape
                else {
                    return None;
                };
                *discriminants.get(variant as usize)?
            }
            None => {
                // A trailing denomination step (see
                // `RefProj::View`) names the reading of the
                // position, not its storage -- the value
                // projection's own reading of the step is that
                // it does not move the position -- so the
                // storage's declared type is the type the walk
                // reaches before it.
                let mut walked = projection;
                while let Some((RefProj::View(_), head)) = walked.split_last()
                {
                    walked = head;
                }
                let storage_ty = self.storage_ty_across(root_ty, walked)?;
                let Ty::Adt(name) = &storage_ty else {
                    return None;
                };
                let tag = self.tag_layout_for(name)?;
                *tag.discriminants.get(variant as usize)? as i128
            }
        };
        Some(match ty {
            Ty::Uint(ut) => Value::Uint(wrap_unsigned(bits as u128, ut.bits())),
            Ty::Int(it) => Value::Int(wrap_signed(bits, it.bits())),
            Ty::Bool => Value::Bool(bits != 0),
            _ => return None,
        })
    }

    /// The declared type a projection denotes from a root
    /// type, for the storage-evidence judgement in
    /// [`Self::fieldless_enum_scalar`]: the shared type walk
    /// (`step_ty_across`) declines at a sub-slice step, but a
    /// windowed position's storage type is judged here, so
    /// this walk crosses each sub-slice step itself -- the
    /// type after a window step is the slice of the windowed
    /// sequence's element type -- and delegates the segments
    /// between window steps to the shared walk. (The shared
    /// walk keeps its decline: its other consumers price
    /// positions through it and rely on the answers they get
    /// today.)
    fn storage_ty_across(
        &self,
        root_ty: Option<Ty>,
        projection: &[RefProj],
    ) -> Option<Ty> {
        let mut ty = root_ty;
        let mut rest = projection;
        loop {
            match rest
                .iter()
                .position(|s| matches!(s, RefProj::Subslice { .. }))
            {
                None => {
                    return step_ty_across(Some(self.program()), ty, rest)
                }
                Some(pos) => {
                    ty = match step_ty_across(
                        Some(self.program()),
                        ty,
                        &rest[..pos],
                    ) {
                        Some(Ty::Array(elem, _)) => {
                            Some(Ty::Slice(elem))
                        }
                        Some(t @ Ty::Slice(_)) => Some(t),
                        _ => return None,
                    };
                    rest = &rest[pos + 1..];
                }
            }
        }
    }

    /// The byte a fieldless enum element of the sequence
    /// `fat` denotes at position `index` (see
    /// [`Self::fieldless_enum_scalar`]): the byte-slice
    /// reading the builtin boundary performs (a `Write`
    /// sink's buffer) over storage whose elements are
    /// fieldless enum values -- the escape-formatting slice
    /// handed to a `Vec<u8>` sink is the canonical shape.
    /// `None` when the position's storage evidence does not
    /// cover it; the caller keeps its stored-form reading.
    pub(crate) fn slice_enum_element_byte(
        &self,
        frames: &[Frame],
        fat: &Value,
        index: usize,
        variant: u32,
    ) -> Option<u8> {
        let followed;
        let base = match fat {
            Value::FatRef { base, .. } => base,
            Value::Ref(_) => {
                let target = self.deref_value(frames, fat).ok()?;
                followed = match self.read_resolved(frames, &target).ok()? {
                    f @ Value::FatRef { .. } => f,
                    _ => return None,
                };
                let Value::FatRef { base, .. } = &followed else {
                    unreachable!("matched a fat reference above")
                };
                base
            }
            _ => return None,
        };
        let target = self.deref_value(frames, base).ok()?;
        self.resolved_enum_element_byte(frames, &target, index, variant)
    }

    /// The byte a fieldless enum element at position
    /// `index` of the sequence `target` denotes (see
    /// [`Self::fieldless_enum_scalar`]): the position-based
    /// form of the judgement in
    /// [`Self::slice_enum_element_byte`], for the funnels
    /// that hold the sequence's resolved target rather than
    /// its fat value (the byte-range and C-string scans).
    /// `None` when the position's evidence does not cover
    /// the element; the caller keeps its stored-form
    /// reading.
    pub(crate) fn resolved_enum_element_byte(
        &self,
        frames: &[Frame],
        target: &Resolved,
        index: usize,
        variant: u32,
    ) -> Option<u8> {
        let elem = Ty::Uint(crate::ir::UintTy::U8);
        let elem_target =
            self.seq_element_target(frames, target, index, Some(&elem)).ok()??;
        match self.fieldless_enum_scalar(frames, &elem_target, variant, &elem) {
            Some(Value::Uint(b)) => u8::try_from(b).ok(),
            _ => None,
        }
    }

    /// The byte a stored-form element of the sequence `fat`
    /// contributes to a byte-denominated reading of the
    /// sequence at position `index`, when the element is a
    /// fieldless enum value: the byte its discriminant
    /// denotes at that storage position (see
    /// [`Self::slice_enum_element_byte`]). This is the one
    /// judgement every byte-denominated funnel over a slice
    /// applies to an element in its stored form -- a plain
    /// byte element needs no evidence and is read by the
    /// funnels themselves; only the enum form is answered
    /// here. `None` when the element is not a fieldless enum
    /// value, or the position's evidence does not cover it;
    /// the caller keeps its stored-form reading then.
    pub(crate) fn enum_slice_element_byte(
        &self,
        frames: &[Frame],
        fat: &Value,
        index: usize,
        item: &Value,
    ) -> Option<u8> {
        if let Value::Enum { variant, fields } = item {
            if fields.is_empty() {
                return self.slice_enum_element_byte(frames, fat, index, *variant);
            }
        }
        None
    }

    /// One step of a projection inside a union field's scalar
    /// shape (see [`Self::fieldless_enum_scalar`]): an array
    /// index descends to the element shape, a field step to
    /// the field's shape in the ADT shapes, and a denomination
    /// step does not move the position. Anything else (a
    /// second union step above all) declines.
    fn shape_step(
        shape: &crate::ir::ScalarShape,
        step: &RefProj,
    ) -> Option<crate::ir::ScalarShape> {
        use crate::ir::ScalarShape;
        Some(match (shape, step) {
            (ScalarShape::Array(elem, _), RefProj::Index(_)) => (**elem).clone(),
            // A sub-slice step windows the array without
            // leaving it: the window's shape is the array's
            // own shape, and the steps that follow judge
            // within it (the body-served slice productions
            // carry the step the modelled ones folded into
            // the index step itself).
            (ScalarShape::Array(elem, count), RefProj::Subslice { .. }) => {
                ScalarShape::Array(elem.clone(), *count)
            }
            (
                ScalarShape::AdtField { index, inner, .. },
                RefProj::Field(k),
            ) if *k as u32 == *index => (**inner).clone(),
            (ScalarShape::AdtFields { fields, .. }, RefProj::Field(k)) => fields
                .iter()
                .find(|(index, _, _)| *index as usize == *k)?
                .2
                .clone(),
            (ScalarShape::Fields { fields, .. }, RefProj::Field(k)) => {
                fields.get(*k)?.1.clone()
            }
            (shape, RefProj::View(_)) => shape.clone(),
            _ => return None,
        })
    }

    /// The recorded direct-tag layout of the ADT `name`: the
    /// entry under the name itself, or the single entry whose
    /// generic-instance key renders from it. More than one
    /// candidate is ambiguous evidence and answers `None`.
    fn tag_layout_for(&self, name: &str) -> Option<sparagmos_mir::EnumTag> {
        let layouts = &self.program().adt_tag_layouts;
        if let Some(tag) = layouts.get(name) {
            return Some(tag.clone());
        }
        let mut found: Option<&sparagmos_mir::EnumTag> = None;
        for (key, tag) in layouts.iter() {
            if key.split('<').next().unwrap_or(key.as_str()) == name {
                if found.is_some() {
                    return None;
                }
                found = Some(tag);
            }
        }
        found.cloned()
    }

    /// The array value an array-typed read over an
    /// element-entry target denotes (see the call in
    /// `read_resolved_typed_impl`): the array's elements of
    /// the sequence the projection's prefix denotes, starting
    /// at the entry index, as the array's tuple form. The
    /// projection may carry the read's own view steps over
    /// the entry (the denomination the array cast and deref
    /// record); they are stripped for the judgement. `None`
    /// when the target does not have that shape -- its
    /// projection does not end (past any such view steps) in
    /// a bare index step, the prefix denotes no sequence
    /// value, the span runs past the sequence's end, or the
    /// spanned elements are not homogeneous (a typed pun
    /// over unlike elements is not this reading) -- and the
    /// ordinary paths judge it.
    fn array_span_over_entry(
        &self,
        frames: &[Frame],
        target: &Resolved,
        array_ty: &Ty,
    ) -> Option<InterpResult<Value>> {
        let Ty::Array(_, count) = array_ty else {
            return None;
        };
        let count = *count;
        let projection = match target {
            Resolved::Place { projection, .. }
            | Resolved::Static { projection, .. }
            | Resolved::Alloc { projection, .. }
            | Resolved::Value(_, projection) => projection,
        };
        // The read's own denomination steps trail the entry:
        // the cast that formed the array pointer and the
        // deref that reads through it each record the array
        // as a view step over the entry. They name this very
        // read's type, so they are stripped for the shape
        // judgement; a view step naming another type is a
        // different reinterpretation and declines.
        let mut end = projection.len();
        while end > 0 {
            match &projection[end - 1] {
                RefProj::View(view_ty) if view_ty == array_ty => end -= 1,
                _ => break,
            }
        }
        let projection = &projection[..end];
        let Some(RefProj::Index(first)) = projection.last() else {
            return None;
        };
        let first = *first;
        let prefix = &projection[..projection.len() - 1];
        let prefix_target = match target {
            Resolved::Place {
                frame_pos, local, ..
            } => Resolved::Place {
                frame_pos: *frame_pos,
                local: *local,
                projection: prefix.to_vec(),
            },
            Resolved::Static { name, .. } => Resolved::Static {
                name: name.clone(),
                projection: prefix.to_vec(),
            },
            Resolved::Alloc { id, .. } => Resolved::Alloc {
                id: *id,
                projection: prefix.to_vec(),
            },
            Resolved::Value(value, _) => {
                Resolved::Value(value.clone(), prefix.to_vec())
            }
        };
        // The span reading is for an entry into a sequence
        // whose elements the array spans. When the entered
        // value's own type is the array type itself -- the
        // index entered a container whose element is the
        // array (a `Vec<[i32; 2]>` indexed at 0) -- the read
        // is that element, and the span would serve the
        // whole container's elements in its place. The
        // entered type is the target's root type stepped
        // across the entry's projection; without that
        // evidence the historical reading stands.
        let root: Option<Ty> = match target {
            Resolved::Place {
                frame_pos, local, ..
            } => {
                let frame = frames.get(*frame_pos)?;
                self.program()
                    .get(&frame.func)
                    .and_then(|body| {
                        body.local_ty(crate::ir::Local(*local))
                    })
                    .cloned()
            }
            Resolved::Static { name, .. } => self.static_ty(name),
            Resolved::Alloc { id, .. } => self.alloc_ty(*id),
            Resolved::Value(..) => None,
        };
        let entered_ty = crate::interp::step_ty_across(
            Some(self.program()),
            root,
            projection,
        );
        if let Some(entered) = &entered_ty {
            if entered == array_ty {
                return None;
            }
        }
        let container = match self.read_resolved(frames, &prefix_target) {
            Ok(v) => v,
            Err(_) => return None,
        };
        let elements: Vec<Value> = match &container {
            Value::Tuple(items) => items.clone(),
            Value::Enum { fields, .. } => fields.clone(),
            Value::Bytes(b) => {
                b.iter().map(|byte| Value::Uint(*byte as u128)).collect()
            }
            Value::Str(s) => s
                .as_bytes()
                .iter()
                .map(|byte| Value::Uint(*byte as u128))
                .collect(),
            Value::SparseVec { elems, len, .. } => {
                let len = usize::try_from(*len).unwrap_or(usize::MAX);
                if len > elems.len() {
                    return None;
                }
                elems[..len].to_vec()
            }
            _ => return None,
        };
        let count = usize::try_from(count).ok()?;
        // Without type evidence (a value-rooted target),
        // the element's own shape is the only witness: an
        // element that is itself a sequence of the array's
        // length is the array the read names, not a span of
        // it, and the element reading below owns it.
        if entered_ty.is_none() {
            if let Some(elem) = elements.get(first) {
                let elem_is_the_array = matches!(
                    elem,
                    Value::Tuple(_)
                        | Value::Enum { .. }
                        | Value::SparseVec { .. }
                        | Value::Repeated { .. }
                ) && elem.len() == Some(count as u128);
                if elem_is_the_array {
                    return None;
                }
            }
        }
        let end = first.checked_add(count)?;
        let span = elements.get(first..end)?;
        if let Some((head, rest)) = span.split_first() {
            let kind = head.kind_name();
            if rest.iter().any(|elem| elem.kind_name() != kind) {
                return None;
            }
        }
        Some(Ok(Value::Tuple(span.to_vec())))
    }

    /// An element read over a window of flat byte storage
    /// whose declared type is wider than the window's byte
    /// denomination (see the sub-slice run in
    /// `read_resolved_typed_impl`): the index step over the
    /// window is an element position in the read's own
    /// type, not a byte position, so the element is the
    /// span of the type's size at the index's multiple,
    /// constructed from the window's bytes (see
    /// `construct_from_bytes`), and any steps after the
    /// index project the constructed element. The shape is
    /// the reinterpreted slice a byte buffer's consumers
    /// cast to (a `&[U32]` read out of an archive's bytes,
    /// above all): the plain projection over the window
    /// answers with the single byte at the index instead,
    /// and the store of that byte into the element's place
    /// is the type mismatch the guest hits. `None` when
    /// the window's source is not flat byte storage, the
    /// type is a single byte (the plain paths price it),
    /// the suffix does not start with an index step, the
    /// span leaves the window, a window slot is not a
    /// byte, or the construction declines -- the paths
    /// below keep those shapes.
    fn typed_window_element(
        &self,
        byte_window: bool,
        window: &Value,
        suffix: &[RefProj],
        ty: Option<&Ty>,
    ) -> Option<Value> {
        if !byte_window {
            return None;
        }
        let ty = ty?;
        let size = usize::try_from(self.ty_size_full(ty)?).ok()?;
        if size == 0 {
            return None;
        }
        if size == 1
            && matches!(
                ty,
                Ty::Bool | Ty::Int(_) | Ty::Uint(_) | Ty::Float(_)
            )
        {
            return None;
        }
        let (first, rest) = suffix.split_first()?;
        let RefProj::Index(k) = first else {
            return None;
        };
        let start = usize::try_from(*k).ok()?.checked_mul(size)?;
        let bytes: Vec<Option<u8>> = match window {
            Value::Bytes(b) => b.iter().map(|b| Some(*b)).collect(),
            Value::Str(text) => {
                text.as_bytes().iter().map(|b| Some(*b)).collect()
            }
            Value::ByteVec { bytes, len, .. } => {
                let len = usize::try_from(*len).ok()?;
                (0..len).map(|i| bytes.get(i).copied()).collect()
            }
            Value::Tuple(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    match item {
                        Value::Uint(v) if *v <= 0xFF => {
                            out.push(Some(*v as u8))
                        }
                        Value::Uninit => out.push(None),
                        _ => {
                            return None;
                        }
                    }
                }
                out
            }
            _ => return None,
        };
        let span = bytes.get(start..start + size)?;
        // The layout tables are keyed by the recorded
        // instance name, where the read's declared type
        // carries the bare name (the IR types drop generic
        // arguments): the construction resolves the one
        // instance the name denotes in this program, as
        // the size walk does. The constructed value's form
        // carries no name, so it stores into the bare-named
        // place unchanged.
        let construct_ty = match ty {
            Ty::Adt(name) => self
                .adt_instance_key(name)
                .map(Ty::Adt)
                .unwrap_or_else(|| ty.clone()),
            _ => ty.clone(),
        };
        let mut value = self.construct_from_bytes(&construct_ty, span)?;
        if !rest.is_empty() {
            value = project_value(
                value,
                rest,
                "window element step",
                "window element step",
            )
            .ok()?;
        }
        Some(value)
    }

    /// The place arm of [`Self::read_resolved_typed_impl`]
    /// for a root held as a dense byte vector in the handle
    /// table: the same projection walk and the same
    /// uninitialized-read rescue as the general path, over a
    /// borrow of the stored value instead of a clone of the
    /// whole buffer. `None` when the local is not
    /// handle-held or its value is not a dense byte vector;
    /// the general path owns those shapes (a reference root's
    /// follow step and an unwritten local's canonical value
    /// among them -- neither can arise for a byte vector).
    fn read_place_bytevec_projected(
        &self,
        frames: &[Frame],
        frame_pos: usize,
        local: usize,
        projection: &[RefProj],
        ty: Option<&Ty>,
    ) -> Option<InterpResult<Value>> {
        let frame = &frames[frame_pos];
        let root_ty = self.program().get(&frame.func).and_then(|body| {
            body.local_ty(Local(local)).map(|ty| {
                self.byte_view_place_base_ty(body, local, ty.clone())
            })
        });
        let place_desc = describe_resolved(local, projection);
        let projected = {
            let handles = self.local_handles.borrow();
            let value = handles.get(&(frame.id, local))?;
            if !matches!(value, Value::ByteVec { .. }) {
                return None;
            }
            self.project_value_ref_t(
                value,
                projection,
                &frame.func,
                &place_desc,
                root_ty,
            )
        };
        Some(match projected {
            Ok(v) if v != Value::Uninit => Ok(v),
            Ok(_) | Err(InterpError::UninitializedRead { .. }) => {
                match self.zst_field_value(frame, local, projection) {
                    Some(v) => Ok(v),
                    None => self.uninit_read_value(
                        ty,
                        frame.func.clone(),
                        place_desc,
                    ),
                }
            }
            Err(e) => Err(e),
        })
    }

    /// The place arm of `read_resolved_ref_typed` for a
    /// root held as a dense byte vector in the handle
    /// table: the same projection walk and the same
    /// uninitialized-read rescue as the general path, over
    /// a borrow of the stored value instead of a clone of
    /// the whole buffer. `None` when the local is not
    /// handle-held or its value is not a dense byte
    /// vector; the general path owns those shapes (an
    /// unwritten local's canonical value among them --
    /// it cannot arise for a byte vector).
    fn read_place_bytevec_projected_ref<'x>(
        &self,
        frames: &[Frame],
        frame_pos: usize,
        local: usize,
        projection: &[RefProj],
        ty: Option<&Ty>,
    ) -> Option<InterpResult<Cow<'x, Value>>> {
        let frame = &frames[frame_pos];
        let root_ty = self.program().get(&frame.func).and_then(|body| {
            body.local_ty(Local(local)).map(|ty| {
                self.byte_view_place_base_ty(body, local, ty.clone())
            })
        });
        let place_desc = if projection.is_empty() {
            String::new()
        } else {
            describe_resolved(local, projection)
        };
        let projected = {
            let handles = self.local_handles.borrow();
            let value = handles.get(&(frame.id, local))?;
            if !matches!(value, Value::ByteVec { .. }) {
                return None;
            }
            project_value_ref_ev(
                Some(self.program()),
                root_ty,
                value,
                projection,
                &frame.func,
                &place_desc,
            )
            .map(|cow| cow.into_owned())
        };
        Some(match projected {
            Ok(v) if v != Value::Uninit => Ok(Cow::Owned(v)),
            Ok(_) | Err(InterpError::UninitializedRead { .. }) => {
                match self.zst_field_value(frame, local, projection) {
                    Some(v) => Ok(Cow::Owned(v)),
                    None => self
                        .uninit_read_value(
                            ty,
                            frame.func.clone(),
                            if projection.is_empty() {
                                describe_resolved(local, projection)
                            } else {
                                place_desc
                            },
                        )
                        .map(Cow::Owned),
                }
            }
            Err(e) => Err(e),
        })
    }

    fn read_resolved_typed_impl(
        &self,
        frames: &[Frame],
        target: &Resolved,
        ty: Option<&Ty>,
    ) -> InterpResult<Value> {
        // A byte-step read over a handle-held flat byte
        // storage with no recorded denomination step in its
        // projection (a dense byte vector's buffer above
        // all) is the storage's own byte (see
        // `bytes_storage_read`), and it is served before
        // the view pricing below: the view prices recorded
        // denominations, a projection with no view step is
        // not one, and the pricing attempts read the stored
        // value whole on their way to declining -- for a
        // large dense buffer, a whole-buffer clone per
        // attempt. The flat read's own gates decline every
        // shape that is not this one, unchanged.
        if !matches!(target, Resolved::Value(..)) {
            let projection: &[RefProj] = match target {
                Resolved::Place { projection, .. }
                | Resolved::Static { projection, .. }
                | Resolved::Alloc { projection, .. }
                | Resolved::Value(_, projection) => projection,
            };
            if !projection
                .iter()
                .any(|step| matches!(step, RefProj::View(_)))
                && self.target_handle_flat(target)
            {
                if let Some(read) =
                    self.bytes_storage_read(target, ty)
                {
                    return read;
                }
            }
        }
        // A target carrying a recorded denomination (see
        // `RefProj::View`): the byte view prices its steps
        // through the recorded view where it can judge them
        // (see `Interpreter::view_read`). A declined view, a
        // judged span whose value is the uninitialised marker,
        // and a judged uninitialised span all keep the
        // ordinary path's outcome handling below.
        if !matches!(target, Resolved::Value(..)) {

            if let Some(view) = self.view_read(frames, target) {
                match view {
                    Ok(value) if value != Value::Uninit => {
                        return Ok(value);
                    }
                    Ok(_) => {}
                    Err(InterpError::UninitializedRead { .. }) => {}
                    Err(e) => return Err(e),
                }
            }
        }
        // A read through a pointer displaced into the flat
        // byte storage a target root holds as `Value::Bytes`
        // is served out of the storage at the projection's
        // byte position (see `bytes_storage_read`); the read
        // declines the shapes that are not that, which the
        // paths below judge unchanged.
        if let Some(read) = self.bytes_storage_read(target, ty) {
            return read;
        }
        // A target whose projection ends in a bare element
        // entry (an index step with nothing after it: the
        // denomination a fat pointer's data pointer takes
        // after raw-pointer arithmetic into a sequence, as the
        // converted `chunks_exact` constructor leaves its
        // stored slices) denotes the elements from that entry
        // on, not the entered element alone. An array-typed
        // read over it -- the `ptr.read()` of a `[T; N]` a
        // `chunk.try_into()` performs over a `chunks_exact`
        // item -- reads the entry's span of the array's
        // length out of the value the projection's prefix
        // denotes. Any other shape keeps the paths below.
        if let Some(array_ty @ Ty::Array(..)) = ty {
            if let Some(read) = self.array_span_over_entry(frames, target, array_ty) {
                return read;
            }
        }
        // A target whose projection holds a run of
        // sub-slice steps over a buffer header's place
        // (the spelling range windows over a place-held
        // vector leave their results in, the chunk family
        // steps' remaining slices above all: each window
        // appends its step to the base the previous one
        // left) denotes the composed window of the
        // header's buffer, with the steps after the run
        // applied to that window. The structural
        // projection below applies the steps to the
        // header's aggregate value, whose fields are the
        // header's own parts (its buffer header and
        // length), not the buffer's elements, so the
        // window is read through the value the run's
        // prefix denotes: through the buffer when that
        // value is a header (see `header_buffer_window`),
        // and through the plain projection when it is
        // already the sequence the window cuts (a
        // materialised element value, a modelled
        // aggregate). A run that does not compose, a
        // prefix the readings decline, and a following
        // step the window value cannot serve all keep
        // the paths below.
        // An allocation target whose projection cuts a
        // byte window and enters an element of it (the
        // spelling a reinterpreted slice over a buffer
        // materialised in an allocation leaves): the
        // sub-slice run composition below prices place
        // targets only, so the window is composed here
        // from the allocation's flat bytes and the element
        // read goes through the typed window construction.
        if let (Some(t), Resolved::Alloc { .. }) = (ty, target) {
            if let Some((rest, idx)) =
                crate::interp::split_trailing_index(target)
            {
                if let Some((root, off, wlen)) =
                    crate::interp::composed_trailing_subslice(&rest)
                {
                    if matches!(root, Resolved::Alloc { .. }) {
                        if let Ok(root_value) =
                            self.read_resolved(frames, &root)
                        {
                            if let Some(bytes) =
                                crate::interp::flat_value_bytes(
                                    &root_value,
                                )
                            {
                                if let Some(window) =
                                    bytes.get(off..off + wlen)
                                {
                                    let window_value =
                                        Value::Bytes(window.to_vec());
                                    let suffix =
                                        [RefProj::Index(idx)];
                                    if let Some(v) = self
                                        .typed_window_element(
                                            true,
                                            &window_value,
                                            &suffix,
                                            Some(t),
                                        )
                                    {
                                        return Ok(v);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Some((prefix, offset, sub_len, suffix)) =
            crate::interp::split_subslice_run(target)
        {
            if let Ok(prefix_value) = self.read_resolved(frames, &prefix) {
                let byte_window = matches!(
                    prefix_value,
                    Value::ByteVec { .. }
                        | Value::Bytes(_)
                        | Value::Str(_)
                ) || self.place_root_elem_size(frames, &prefix)
                    == Some(1);
                let window = self
                    .header_buffer_window(
                        frames,
                        &prefix_value,
                        offset,
                        sub_len,
                    )
                    .map(|read| read.map(Value::Tuple))
                    .or_else(|| {
                        // The plain projection over an
                        // aggregate prefix windows its
                        // fields, which for a header are
                        // not its elements (and the window
                        // arithmetic panics outside them);
                        // only a prefix whose fields are
                        // its elements, or no aggregate at
                        // all, may take it.
                        let fields_fit = match &prefix_value {
                            Value::Enum { fields, .. } => {
                                crate::builtins::vec_real_aggregate_parts(
                                    &prefix_value,
                                )
                                .is_none()
                                    && offset + sub_len <= fields.len()
                            }
                            _ => true,
                        };
                        if !fields_fit {
                            return None;
                        }
                        project_value(
                            prefix_value,
                            &[RefProj::Subslice {
                                offset,
                                len: sub_len,
                            }],
                            "subslice window",
                            "subslice window",
                        )
                        .ok()
                        .map(Ok)
                    });
                if let Some(read) = window {
                    let window = read?;
                    if suffix.is_empty() {
                        return Ok(window);
                    }
                    if let Some(value) = byte_displaced_window_element(
                        &window,
                        &suffix,
                        ty.and_then(ty_scalar_size),
                    ) {
                        return Ok(value);
                    }
                    if let Some(value) = self.typed_window_element(
                        byte_window,
                        &window,
                        &suffix,
                        ty,
                    ) {
                        return Ok(value);
                    }
                    if let Some(value) =
                        self.view_window_project(&window, &suffix)
                    {
                        return value;
                    }
                    if let Ok(value) = project_value(
                        window,
                        &suffix,
                        "subslice window step",
                        "subslice window step",
                    ) {
                        return Ok(value);
                    }
                }
            }
        }
        match target {
            Resolved::Value(base, projection) => {
                // The zero-sized rescue of the borrowing read
                // (see `read_resolved_ref_typed`): a place of a
                // zero-sized type holds the type's single value
                // even when the storage-less base gives the
                // projector nothing to index.
                let value = match self.value_target_value(base, projection) {
                    Ok(value) => value,
                    Err(e) => {
                        if matches!(e, InterpError::TypeMismatch { .. }) {
                            if let Some(single) =
                                ty.and_then(|t| self.zst_single_value(t))
                            {
                                return Ok(single);
                            }
                        }
                        return Err(e);
                    }
                };
                if value == Value::Uninit {
                    return self.uninit_read_value(
                        ty,
                        "<constant>".to_string(),
                        "constant aggregate".to_string(),
                    );
                }
                // A typed read at the base of an aggregate
                // the requested type does not fit denotes
                // the aggregate's first component (see
                // `value_base_component`).
                if let Some(t) = ty {
                    if let Some(component) = self.value_base_component(&value, t) {
                        return Ok(component);
                    }
                }
                Ok(value)
            }
            Resolved::Static { name, projection } => {
                let base = self.static_value(name)?;
                let func = frames
                    .last()
                    .map(|f| f.func.clone())
                    .unwrap_or_else(|| "<static>".to_string());
                let place_desc = format!("static {name}");
                let root_ty = self.program().static_tys.get(name).cloned();
                let value =
                    self.project_value_ref_t(&base, projection, &func, &place_desc, root_ty)?;
                if value == Value::Uninit {
                    return self.uninit_read_value(ty, func, place_desc);
                }
                Ok(value)
            }
            Resolved::Alloc { id, projection } => {
                let projection = &self.elem_block_projection(*id, projection);
                let func = frames
                    .last()
                    .map(|f| f.func.clone())
                    .unwrap_or_else(|| "<allocation>".to_string());
                let place_desc = format!("allocation #{id}");
                if self.alloc_is_handle_held(*id) {
                    let held = {
                        let store = self.alloc_handles.borrow();
                        let base = store
                            .get(id)
                            .ok_or_else(|| self.missing_alloc(*id))?;
                        self.alloc_projected_read(
                            base,
                            *id,
                            projection,
                            ty,
                            func.clone(),
                            place_desc.clone(),
                        )
                    };
                    match held {
                        Ok(value) if value != Value::Uninit => {
                            return Ok(value);
                        }
                        held => {
                            // The bytes answer only with a
                            // value: an uninitialised span's
                            // error must not override the
                            // handle's own uninitialised
                            // outcome, whose typed reading the
                            // caller judges.
                            if let Some(Ok(value)) =
                                self.alloc_memory_read(
                                    frames,
                                    target,
                                    projection,
                                    ty,
                                    &func,
                                    &place_desc,
                                )
                            {
                                return Ok(value);
                            }
                            return held;
                        }
                    }
                }
                if !self.alloc_addrs.borrow().contains_key(id) {
                    return Err(self.missing_alloc(*id));
                }
                // The allocation's content is its guest-memory
                // bytes: a byte-priced position reads through
                // the codec at its address (see
                // `alloc_memory_read`).
                if let Some(read) = self.alloc_memory_read(
                    frames, target, projection, ty, &func, &place_desc,
                ) {
                    return read;
                }
                let base = match self.alloc_value(*id) {
                    Some(value) => value,
                    None => {
                        // A whole-value read of an element
                        // block whose bytes are only partly
                        // written: the block's byte image is
                        // its whole value for the byte
                        // consumers that read it whole (a
                        // vector load, a bulk copy source),
                        // with unwritten bytes read as zero --
                        // the value model's element tuple held
                        // the same positions as uninitialised
                        // elements, which the byte flattening
                        // of such a consumer reads the same
                        // way. Position reads keep judging
                        // each span's init state above; only
                        // the undisplaced whole read lands
                        // here.
                        if projection.is_empty()
                            && self.is_elem_block(*id)
                        {
                            let info = self
                                .alloc_entry(*id)
                                .ok_or_else(|| self.missing_alloc(*id))?;
                            let addr = self
                                .alloc_addrs
                                .borrow()
                                .get(id)
                                .copied()
                                .ok_or_else(|| self.missing_alloc(*id))?;
                            let bytes: Vec<u8> = self
                                .memory
                                .borrow()
                                .read_bytes_maybe(addr, info.size)
                                .map(|image| {
                                    image
                                        .into_iter()
                                        .map(|byte| byte.unwrap_or(0))
                                        .collect()
                                })
                                .unwrap_or_else(|_| {
                                    vec![0u8; info.size as usize]
                                });
                            return Ok(Value::Bytes(bytes));
                        }
                        return Err(self.missing_alloc(*id));
                    }
                };
                self.alloc_projected_read(
                    &base, *id, projection, ty, func, place_desc,
                )
            }
            Resolved::Place {
                frame_pos,
                local,
                projection,
            } => {
                let frame = &frames[*frame_pos];
                // A handle-held dense byte vector root is
                // projected over a borrow of the stored
                // value (see `read_place_bytevec_projected`):
                // the general path below clones the root
                // through `load_local`, a whole-buffer copy
                // for every element read of a bulk consumer.
                if !projection.is_empty() {
                    if let Some(result) = self
                        .read_place_bytevec_projected(
                            frames, *frame_pos, *local, projection, ty,
                        )
                    {
                        return result;
                    }
                }
                let stored = self.load_local(frame, *local)?;
                // A zero-sized local's place may never be written
                // by rustc MIR at all (a unit struct constructor's
                // body is a bare `return`): an unwritten read of
                // such a local denotes the type's single value.
                let base: Value = if stored == Value::Uninit {
                    match self.zst_local_value(frame, *local) {
                        Some(v) => v,
                        None => stored,
                    }
                } else {
                    stored
                };
                // The description is only read inside projection
                // steps and by the error below, so with an empty
                // projection it is built only if that error fires.
                let place_desc = if projection.is_empty() {
                    String::new()
                } else {
                    describe_resolved(*local, projection)
                };
                // A field whose type has a single value denotes
                // that value when nothing was ever written there:
                // the store of a zero-sized field is elided like a
                // ZST local's (the closure slot of a `catch_unwind`
                // Data union is read back by `do_call` without any
                // body having stored it). The stored value wins
                // whenever the read succeeds — a union's storage
                // slot can be shared with a field of a different
                // type — so the precomputed value (conversion's
                // `Body::zst_fields` table) only rescues a read
                // that otherwise fails as uninitialized.
                let root_ty = self
                    .program()
                    .get(&frame.func)
                    .and_then(|body| {
                        body.local_ty(Local(*local)).map(|ty| {
                            self.byte_view_place_base_ty(body, *local, ty.clone())
                        })
                    });
                // A reference-typed local holding a reference
                // value, addressed by a structural step (a field
                // or downcast step): the step addresses the
                // pointee, not the reference value itself. This
                // shape arises when a reference value is stored
                // as data and a receiver is later formed from
                // the storing place -- the `fmt::Arguments`
                // value slot holds the `&T` itself, so a method
                // call on the argument resolves to the slot
                // local, one reference level short of the
                // pointee the step addresses. Follow the stored
                // reference and read its target with the same
                // projection. A wrapper-typed local (a `Box` /
                // `Unique` / `NonNull` ADT, whose stored form is
                // also a reference value) is not this shape: its
                // declared type is the ADT, and its field steps
                // address the wrapper's own fields, which the
                // projector below judges.
                if let Value::Ref(_) = base {
                    let structural = matches!(
                        projection.first(),
                        Some(RefProj::Field(_)) | Some(RefProj::Downcast(_))
                    );
                    if structural && matches!(root_ty, Some(Ty::Ref(_))) {
                        if let Ok(followed) = self.deref_value(frames, &base) {
                            let progresses = match &followed {
                                Resolved::Place {
                                    frame_pos: fp,
                                    local: l,
                                    projection: p,
                                } => !(*fp == *frame_pos && *l == *local && p.is_empty()),
                                _ => true,
                            };
                            if progresses {
                                let combined = match followed {
                                    Resolved::Place {
                                        frame_pos: fp,
                                        local: l,
                                        projection: mut p,
                                    } => {
                                        p.extend_from_slice(projection);
                                        Resolved::Place {
                                            frame_pos: fp,
                                            local: l,
                                            projection: p,
                                        }
                                    }
                                    Resolved::Static {
                                        name,
                                        projection: mut p,
                                    } => {
                                        p.extend_from_slice(projection);
                                        Resolved::Static {
                                            name,
                                            projection: p,
                                        }
                                    }
                                    Resolved::Alloc {
                                        id,
                                        projection: mut p,
                                    } => {
                                        p.extend_from_slice(projection);
                                        Resolved::Alloc {
                                            id,
                                            projection: p,
                                        }
                                    }
                                    Resolved::Value(v, mut p) => {
                                        p.extend_from_slice(projection);
                                        Resolved::Value(v, p)
                                    }
                                };
                                return self
                                    .read_resolved_typed(frames, &combined, ty);
                            }
                        }
                    }
                }
                let value = match self.project_value_ref_t(
                    &base,
                    projection,
                    &frame.func,
                    &place_desc,
                    root_ty,
                ) {
                    Ok(v) if v != Value::Uninit => v,
                    Ok(_) | Err(InterpError::UninitializedRead { .. }) => {
                        match self.zst_field_value(frame, *local, projection) {
                            Some(v) => v,
                            None => {
                                return self.uninit_read_value(
                                    ty,
                                    frame.func.clone(),
                                    if projection.is_empty() {
                                        describe_resolved(*local, projection)
                                    } else {
                                        place_desc
                                    },
                                );
                            }
                        }
                    }
                    Err(e) => return Err(e),
                };
                Ok(value)
            }
        }
    }

    /// The value of a never-written zero-sized local in `frame`
    /// (see the note in `read_resolved`); `None` for any other
    /// local. Conversion records the canonical value of every
    /// provably zero-sized local in the body (`Body::zst_locals`,
    /// computed from the driver's ADT shape tables); for
    /// hand-built bodies the shapes derivable from the IR type
    /// alone are synthesized by [`zst_value_of_ty`].
    pub(crate) fn zst_local_value(&self, frame: &Frame, local: usize) -> Option<Value> {
        let body = self.program.get(&frame.func)?;
        if let Some(Some(v)) = body.zst_locals.get(local) {
            return Some(v.clone());
        }
        zst_value_of_ty(self, body.local_ty(Local(local))?)
    }

    /// The value of a `MaybeUninit` local holding the bare
    /// uninitialized marker: the uninitialized union value (see
    /// `normalize_for_ty`); `None` for any other local.
    pub(crate) fn maybe_uninit_local_value(&self, frame: &Frame, local: usize) -> Option<Value> {
        let body = self.program.get(&frame.func)?;
        if is_maybe_uninit_ty(body.local_ty(Local(local))?) {
            Some(Value::Enum {
                variant: 0,
                fields: vec![Value::Uninit],
            })
        } else {
            None
        }
    }

    /// The canonical value of a single-valued projection path
    /// of a local (see the note in `read_resolved`); `None` when
    /// the projection is not a pure field/downcast/index path or
    /// conversion recorded no single-valued value for it.
    pub(crate) fn zst_field_value(
        &self,
        frame: &Frame,
        local: usize,
        projection: &[RefProj],
    ) -> Option<Value> {
        if projection.is_empty() {
            return None;
        }
        let path = Self::zst_path_of(projection)?;
        let body = self.program.get(&frame.func)?;
        body.zst_fields.get(local)?.get(&path).cloned()
    }

    /// A projection path as the canonical-value path the
    /// conversion-side walk records (see `Body::zst_fields`);
    /// `None` when the projection is not a pure
    /// field/index/downcast path.
    fn zst_path_of(projection: &[RefProj]) -> Option<Vec<ZstPathStep>> {
        let mut path = Vec::with_capacity(projection.len());
        for step in projection {
            match step {
                RefProj::Field(idx) => path.push(ZstPathStep::Field(*idx)),
                // Union fields sit in the same per-parent index
                // space the conversion-side walk records.
                RefProj::UnionField { idx, .. } => {
                    path.push(ZstPathStep::Field(*idx))
                }
                // A downcast step selects the variant whose
                // fields the following steps address; the walk
                // records each variant's fields under its
                // downcast (see `collect_zst_fields`).
                RefProj::Downcast(variant) => {
                    path.push(ZstPathStep::Downcast(*variant as usize))
                }
                // An index step into a sequence: the recorded
                // value is the element type's single value, which
                // does not depend on the index read.
                RefProj::Index(_) => path.push(ZstPathStep::Index),
                _ => return None,
            }
        }
        Some(path)
    }

    /// The kinds of step conversion recorded beneath a
    /// projection path of a local: whether any recorded
    /// canonical-value path continues from `projection` with a
    /// field step, and whether any continues with a downcast
    /// step. The snapshot rescue (see `builtins`) descends into
    /// a detached aggregate value's fields only along the steps
    /// the recorded paths actually take from the value's path:
    /// the value alone does not say whether its field list is a
    /// sequence's elements, a struct's fields or an enum
    /// variant's fields, but the recorded paths do.
    pub(crate) fn zst_recorded_branches(
        &self,
        frame: &Frame,
        local: usize,
        projection: &[RefProj],
    ) -> (bool, bool) {
        let Some(path) = Self::zst_path_of(projection) else {
            return (false, false);
        };
        let Some(body) = self.program.get(&frame.func) else {
            return (false, false);
        };
        let Some(fields) = body.zst_fields.get(local) else {
            return (false, false);
        };
        let mut field = false;
        let mut downcast = false;
        for key in fields.keys() {
            if key.len() > path.len() && key[..path.len()] == path[..] {
                match key[path.len()] {
                    ZstPathStep::Field(_) => field = true,
                    ZstPathStep::Downcast(_) => downcast = true,
                    ZstPathStep::Index => {}
                }
                if field && downcast {
                    break;
                }
            }
        }
        (field, downcast)
    }

    /// The value of a never-written local of an evidently
    /// zero-sized type, for drop glue only (see the note in
    /// `read_at`); `None` for any other local. `read_resolved`
    /// deliberately does not do this: a genuine read of a
    /// never-written place is an uninitialized read, but drop glue
    /// must still run the destructor of a ZST place whose write
    /// optimized MIR elided.
    pub(crate) fn zst_glue_value(&self, frame: &Frame, local: usize) -> Option<Value> {
        let body = self.program.get(&frame.func)?;
        let ty = body.local_ty(Local(local))?;
        self.zst_value_of(ty)
    }

    /// The unique value of an evidently zero-sized type, when the
    /// type alone determines one. ADT values are fabricated as
    /// variant 0 with no fields: exact for unit-like and fieldless
    /// structs; for payload-carrying types the fabrication is only
    /// a drop-glue gate — field glue beneath it reads as
    /// never-written and is skipped.
    fn zst_value_of(&self, ty: &Ty) -> Option<Value> {
        match ty {
            Ty::Unit => Some(Value::Unit),
            Ty::Tuple(tys) => tys
                .iter()
                .map(|t| self.zst_value_of(t))
                .collect::<Option<Vec<_>>>()
                .map(Value::Tuple),
            Ty::Array(elem, n) => {
                if *n > 1_000_000 {
                    return None;
                }
                let elem = self.zst_value_of(elem)?;
                Some(Value::Tuple(vec![elem; *n as usize]))
            }
            Ty::Closure(def, 0) => Some(Value::Closure {
                def: def.clone(),
                env: Vec::new(),
            }),
            Ty::FnDef(name) => Some(Value::FnPtr(self.fn_address(name))),
            Ty::Adt(_) => Some(Value::Enum {
                variant: 0,
                fields: Vec::new(),
            }),
            _ => None,
        }
    }

    /// A cloned snapshot of an allocation's stored value, with
    /// the store's borrow released before the caller continues
    /// (a borrow taken in an `if let` scrutinee would otherwise
    /// outlive the branch and block the caller's next write).
    pub(crate) fn alloc_value_snapshot(&self, id: &u64) -> Option<Value> {
        self.alloc_value(*id)
    }

    /// The target a stored-pointer crossing denotes, when a
    /// write target's projection denominates an allocation's
    /// contents under their birth place: the resolved place of
    /// `(*box_ptr).field` walks the box wrapper chain in the
    /// owning local and crosses the wrapper's stored allocation
    /// pointer at an `Index` step (the allocation-element
    /// marker the denomination appends), so the steps past
    /// that step address the pointee, not the pointer slot.
    /// The value-tree navigation the write paths perform has
    /// no access to the allocation store, so a write through
    /// such a projection would land in the pointer slot itself
    /// and replace the pointer with the pointee's field value.
    /// Returns the crossed pointer's own target with the steps
    /// after the crossing step appended, or `None` when the
    /// projection crosses no stored pointer — the walk is then
    /// the ordinary path's business, its errors included: a
    /// walk that fails declines, an `Index` step into a
    /// sequence value is the sequence's own indexing, and a
    /// projection that merely ends at a pointer field names
    /// that field's slot.
    pub(crate) fn pointer_crossed_target(
        &self,
        frames: &[Frame],
        target: &Resolved,
    ) -> Option<Resolved> {
        // The effective projection: an allocation target's
        // projection is canonicalised exactly as the write
        // path canonicalises it, so the steps walked are the
        // steps the store will navigate.
        let effective;
        let projection: &[RefProj] = match target {
            Resolved::Alloc { id, projection } => {
                effective = self.elem_block_projection(*id, projection);
                &effective
            }
            Resolved::Place { projection, .. } => projection,
            Resolved::Static { projection, .. } => projection,
            Resolved::Value(..) => return None,
        };
        if projection.is_empty() {
            return None;
        }
        // The root value the walk starts from, borrowed from
        // its store rather than read owned: this probe runs on
        // every projected write, and an owned read of the root
        // clones the whole aggregate or allocation each time --
        // a sequence of single-element writes into a large
        // buffer (a hash table's bucket array, copied bucket by
        // bucket) then pays the buffer's whole size per element
        // written, which is the superlinear per-step cost the
        // long-running hash-table programs met (issue #399).
        // The borrowed walk sees exactly the value the owned
        // read produced: a root holding the uninitialised
        // marker is the one case the owned read does not hand
        // back -- it fails, or substitutes a place local's
        // zero-sized value -- so both are reproduced here.
        let alloc_store;
        let static_store;
        let zst_root;
        let place_root;
        let root_value: &Value = match target {
            Resolved::Place {
                frame_pos, local, ..
            } => {
                let frame = frames.get(*frame_pos)?;
                let stored = self.local_value_opt(frame, *local)?;
                if stored == Value::Uninit {
                    zst_root = self.zst_local_value(frame, *local)?;
                    &zst_root
                } else {
                    place_root = stored;
                    &place_root
                }
            }
            Resolved::Static { name, .. } => {
                if self.static_is_handle_held(name) {
                    static_store = self.static_handles.borrow();
                    let stored = static_store.get(name)?;
                    if *stored == Value::Uninit {
                        return None;
                    }
                    stored
                } else {
                    let stored = self.static_value(name).ok()?;
                    if stored == Value::Uninit {
                        return None;
                    }
                    place_root = stored;
                    &place_root
                }
            }
            Resolved::Alloc { id, .. } => {
                if self.alloc_is_handle_held(*id) {
                    alloc_store = self.alloc_handles.borrow();
                    let stored = alloc_store.get(id)?;
                    if *stored == Value::Uninit {
                        return None;
                    }
                    stored
                } else {
                    // A memory-backed allocation's root value
                    // is the value its bytes load (a raw block
                    // with no recorded type has no whole value
                    // and crosses no stored pointer this walk
                    // can see).
                    let stored = self.alloc_value(*id)?;
                    if stored == Value::Uninit {
                        return None;
                    }
                    place_root = stored;
                    &place_root
                }
            }
            Resolved::Value(..) => unreachable!(),
        };
        // The walk, staged exactly as `project_value_ref_t`
        // stages it: a step that materialises a value (a
        // sub-slice, a union field) stages it in `stage`, and
        // the walk continues into the staged value.
        let mut stage: Option<Value> = None;
        let mut cur: &Value = root_value;
        for (i, step) in projection.iter().enumerate() {
            if matches!(step, RefProj::Index(_)) {
                // The pointer this step crosses, when its input
                // is pointer-shaped: the pointer value itself
                // (a flattened wrapper local), or the one-field
                // wrapper holding it (a `Unique` around the
                // allocation pointer is the canonical shape).
                let pointer = match cur {
                    Value::Ref(target) => Some(target),
                    Value::Enum { fields, .. } if fields.len() == 1 => {
                        match &fields[0] {
                            Value::Ref(target) => Some(target),
                            _ => None,
                        }
                    }
                    _ => None,
                };
                if let Some(pointer) = pointer {
                    let rest = &projection[i + 1..];
                    match pointer {
                        RefTarget::Alloc { id, projection } => {
                            let mut projection = projection.clone();
                            projection.extend_from_slice(rest);
                            return Some(Resolved::Alloc {
                                id: *id,
                                projection,
                            });
                        }
                        RefTarget::Static { name, projection } => {
                            let mut projection = projection.clone();
                            projection.extend_from_slice(rest);
                            return Some(Resolved::Static {
                                name: name.clone(),
                                projection,
                            });
                        }
                        RefTarget::Place {
                            frame,
                            local,
                            projection,
                        } => {
                            let frame_pos =
                                frames.iter().position(|f| f.id == *frame)?;
                            let mut projection = projection.clone();
                            projection.extend_from_slice(rest);
                            return Some(Resolved::Place {
                                frame_pos,
                                local: *local,
                                projection,
                            });
                        }
                        _ => {}
                    }
                }
            }
            match crate::interp::project::project_value_ref(
                cur,
                std::slice::from_ref(step),
                "<pointer crossing>",
                "<pointer crossing>",
            )
            .ok()?
            {
                std::borrow::Cow::Borrowed(v) => cur = v,
                std::borrow::Cow::Owned(v) => {
                    stage = Some(v);
                    cur = stage.as_ref().expect("staged walk value");
                }
            }
        }
        None
    }

    /// The projected write over an allocation's root value:
    /// the value walk the write path runs for a handle-held
    /// allocation, and for a memory-backed allocation that
    /// demotes — over the value its bytes load.
    fn alloc_projected_write(
        &self,
        slot: &mut Value,
        id: u64,
        projection: &[RefProj],
        value: Value,
        root_ty: Option<&Ty>,
    ) -> InterpResult<()> {
        if projection.is_empty() {
            // A raw block's base pointer denotes its first
            // element: writing a non-tuple value through it
            // writes element 0, not the block as a whole. A
            // tuple value is the block's own array value and
            // replaces it -- unless the write's own type
            // evidence denominates one element: a caller's
            // pointee that is not a sequence type and matches
            // the block's recorded denomination names the
            // element the base pointer denotes, and a tuple
            // value under it is that element (a composite
            // element's own value is a tuple), not the block's
            // array value.
            let tuple_is_element = match root_ty {
                Some(t) => {
                    !matches!(t, Ty::Array(..) | Ty::Slice(..))
                        && self.alloc_ty(id).map_or(true, |record| record == *t)
                }
                None => false,
            };
            if self.is_elem_block(id)
                && matches!(&*slot, Value::Tuple(_))
                && (!matches!(value, Value::Tuple(_)) || tuple_is_element)
            {
                let place_desc = format!("allocation #{id}");
                if let Value::Tuple(items) = &mut *slot {
                    if items.is_empty() {
                        items.push(Value::Uninit);
                    }
                }
                let slot = navigate_mut(
                    slot,
                    &[RefProj::Index(0)],
                    "<allocation>",
                    &place_desc,
                )?;
                *slot = value;
                return Ok(());
            }
            *slot = value;
            return Ok(());
        }
        // A leading index step followed by a step that
        // continues from that position in the block's flat
        // sequence -- a second index, a window, or a byte
        // displacement priced by pointer arithmetic: the
        // pair names a position in the sequence, not a
        // position inside the element stored at the first
        // index, unless that element is itself a sequence
        // the second step ranges over (a nested array value
        // in the block). The reading `alloc_memory_read`
        // gives the same pairs, mirrored for writes:
        // compose the pair against the block's flat
        // sequence first, then let the navigation below
        // walk the composed projection.
        if self.is_elem_block(id) {
            if let Some(RefProj::Index(i)) = projection.first() {
                let i = *i;
                let head: Option<Value> = match &*slot {
                    Value::Tuple(items) => items.get(i).cloned(),
                    Value::SparseVec { elems, .. } => {
                        elems.get(i).cloned()
                    }
                    _ => None,
                };
                let type_absorbs = match self.alloc_ty(id) {
                    Some(Ty::Array(..) | Ty::Slice(..)) => true,
                    Some(_) => false,
                    None => true,
                };
                let composed: Option<Vec<RefProj>> =
                    match projection.get(1) {
                        Some(RefProj::Index(j)) => {
                            let j = *j;
                            let absorbs = type_absorbs
                                && match &head {
                                    Some(Value::Tuple(items)) => {
                                        j < items.len()
                                    }
                                    Some(Value::Bytes(bytes)) => {
                                        j < bytes.len()
                                    }
                                    _ => false,
                                };
                            if absorbs {
                                None
                            } else {
                                i.checked_add(j).map(|flat_i| {
                                    let mut flat =
                                        vec![RefProj::Index(flat_i)];
                                    flat.extend_from_slice(
                                        &projection[2..],
                                    );
                                    flat
                                })
                            }
                        }
                        Some(RefProj::Subslice { offset, len }) => {
                            let (offset, len) = (*offset, *len);
                            let absorbs = type_absorbs
                                && match &head {
                                    Some(Value::Tuple(items)) => {
                                        offset + len <= items.len()
                                    }
                                    Some(Value::Bytes(bytes)) => {
                                        offset + len <= bytes.len()
                                    }
                                    _ => false,
                                };
                            if absorbs {
                                None
                            } else {
                                i.checked_add(offset).map(|head| {
                                    let mut flat =
                                        vec![RefProj::Subslice {
                                            offset: head,
                                            len,
                                        }];
                                    flat.extend_from_slice(
                                        &projection[2..],
                                    );
                                    flat
                                })
                            }
                        }
                        Some(RefProj::ByteOffset(d)) => {
                            let d = *d;
                            let mut elem_size: Option<u64> = None;
                            if d >= 0 {
                                if let Some(t) = self.alloc_ty(id) {
                                    elem_size = match &t {
                                        Ty::Array(elem, _)
                                        | Ty::Slice(elem) => {
                                            self.ty_size_full(elem)
                                        }
                                        _ => self.ty_size_full(&t),
                                    };
                                }
                                if elem_size.is_none() {
                                    elem_size =
                                        self.elem_block_width(id);
                                }
                            }
                            match elem_size {
                                Some(size)
                                    if size > 0
                                        && d >= 0
                                        && (d as u64) % size == 0 =>
                                {
                                    i.checked_add(
                                        (d as u64 / size) as usize,
                                    )
                                    .map(|flat_i| {
                                        let mut flat = vec![
                                            RefProj::Index(flat_i),
                                        ];
                                        flat.extend_from_slice(
                                            &projection[2..],
                                        );
                                        flat
                                    })
                                }
                                _ => None,
                            }
                        }
                        _ => None,
                    };
                if let Some(flat) = composed {
                    return self.alloc_projected_write(
                        slot, id, &flat, value, root_ty,
                    );
                }
            }
        }
        // A raw block's element tuple grows to the written
        // index: the allocation's byte size is not a
        // value-level element count, so unwritten elements
        // materialize as uninitialized slots (reading one
        // stays an uninitialized-read error, never a
        // fabricated value).
        if self.is_elem_block(id) {
            if let Some(RefProj::Index(i)) = projection.first() {
                let i = *i;
                // The same materialisation bound as the tuple
                // growth: an index at or past it is the
                // navigation's error to produce, not storage
                // to allocate (at the extreme index the size
                // computation itself overflows).
                if i < crate::builtins::MAX_VEC_SET_LEN_ELEMENTS {
                    if *slot == Value::Uninit {
                        *slot = Value::Tuple(vec![Value::Uninit; i + 1]);
                    }
                    if let Value::Tuple(items) = &mut *slot {
                        if i >= items.len() {
                            items.resize(i + 1, Value::Uninit);
                        }
                    }
                }
            }
        }
        let place_desc = format!("allocation #{id}");
        // The navigation's root type: the projection is
        // rooted at the allocation, so the type walked
        // alongside it is the allocation's own declared
        // type — the record its creation point made, which
        // retargeting a pointer at the same storage does not
        // move (see `record_alloc_ty`). The caller's evidence
        // names the type at the *pointer's* target, which for
        // a pointer to a field inside the allocation is that
        // field's type, not the root's: walking the
        // root-relative projection from it misaligns the type
        // walk and the descent can land in a sibling. The
        // caller's type remains the fallback for an
        // allocation with no type on record, where it names
        // the root in the flows that supply it: a plain
        // allocation's root is the pointee value itself; an
        // element block's root is its element type, seen as
        // the element sequence the block's stored tuple is
        // (an element-block projection starts by indexing
        // into it).
        let alloc_root = self.alloc_ty(id).or_else(|| root_ty.cloned());
        let alloc_root = match alloc_root {
            Some(element_ty) if self.is_elem_block(id) => {
                Some(Ty::Slice(Box::new(element_ty)))
            }
            other => other,
        };
        grow_tuples_along(slot, projection, Some(self.program()), alloc_root.clone());
        assign_projected(
            slot,
            projection,
            value,
            "<allocation>",
            &place_desc,
            true,
            Some(self.program()),
            alloc_root,
        )
    }

    /// The byte-priced write of a memory-backed allocation:
    /// a position the mirror pricing denominates stores the
    /// value through the codec at its address. `None` when
    /// the pricing does not judge the position or the value
    /// has no byte image there (the caller's other paths
    /// then judge the write).
    fn alloc_mirror_write(
        &self,
        frames: &[Frame],
        target: &Resolved,
        value: &Value,
    ) -> Option<InterpResult<()>> {
        // Element blocks decline the mirror pricing, as on
        // the read side (see `alloc_memory_read`): their
        // recorded type denominates their elements.
        if let Resolved::Alloc { id, .. } = target {
            if self.is_elem_block(*id) {
                return None;
            }
        }
        let (at, leaf_ty) = self.mirror_position(frames, target)?;
        let denominated = self.denominate_value(frames, value, None)?;
        let codec = &self.codec;
        if !codec.encodable(&leaf_ty, &denominated) {
            return None;
        }
        let mut mem = self.memory.borrow_mut();
        Some(codec.store(&mut mem, at, &leaf_ty, &denominated))
    }

    /// The byte a value denotes when it is a byte-sized
    /// scalar under any number of one-field wrappers (a
    /// `MaybeUninit<u8>` control byte is the canonical
    /// shape): `None` for anything wider or aggregate.
    fn byte_sized_scalar(value: &Value) -> Option<u8> {
        match value {
            Value::Uint(v) if *v <= 0xFF => Some(*v as u8),
            Value::Int(v) if (-128..=255).contains(v) => Some(*v as u8),
            Value::Bool(b) => Some(u8::from(*b)),
            Value::Enum { fields, .. } if fields.len() == 1 => {
                Self::byte_sized_scalar(&fields[0])
            }
            Value::Tuple(items) if items.len() == 1 => {
                Self::byte_sized_scalar(&items[0])
            }
            _ => None,
        }
    }

    /// The scalar type a value's own shape names at a byte
    /// width (the pricing an untyped bulk write of a scalar
    /// element uses): the value's kind fixes the shape's
    /// family, the width its size.
    fn scalar_ty_for_width(value: &Value, width: u64) -> Option<Ty> {
        use crate::ir::ScalarShape;
        let bits = u32::try_from(width.checked_mul(8)?).ok()?;
        let shape = match value {
            Value::Uint(_) => ScalarShape::Int {
                bits,
                signed: false,
            },
            Value::Int(_) => ScalarShape::Int {
                bits,
                signed: true,
            },
            Value::Float(_) => ScalarShape::Float { bits },
            Value::Bool(_) => ScalarShape::Bool,
            Value::Ref(_) | Value::FatRef { .. } => ScalarShape::Ptr,
            _ => return None,
        };
        scalar_shape_to_ty(&shape)
    }

    /// The element write of a memory-backed raw element
    /// block (see the read side, `alloc_memory_read`): a
    /// byte-displaced position stores at the displaced
    /// address under the caller's type; an element position
    /// stores the element through the codec at its byte
    /// address — a single-step projection stores the value
    /// directly, priced by the caller's element type or by
    /// the block's recorded element width for an untyped
    /// bulk write; a position inside the element loads the
    /// element, assigns into it, and stores it back. `None`
    /// when no pricing judges the position.
    /// The type a scalar shape names, where the shape has a
    /// type counterpart: the denomination a union field's
    /// write records for its block's elements. Shapes with
    /// no single type (a niche encoding, a multi-field
    /// pattern, a bare pointer) record nothing.
    fn ty_of_scalar_shape(shape: &crate::ir::ScalarShape) -> Option<Ty> {
        use crate::ir::ScalarShape;
        match shape {
            ScalarShape::Int { bits, signed } => match (bits, signed) {
                (8, true) => Some(Ty::Int(crate::ir::IntTy::I8)),
                (16, true) => Some(Ty::Int(crate::ir::IntTy::I16)),
                (32, true) => Some(Ty::Int(crate::ir::IntTy::I32)),
                (64, true) => Some(Ty::Int(crate::ir::IntTy::I64)),
                (128, true) => Some(Ty::Int(crate::ir::IntTy::I128)),
                (8, false) => Some(Ty::Uint(crate::ir::UintTy::U8)),
                (16, false) => Some(Ty::Uint(crate::ir::UintTy::U16)),
                (32, false) => Some(Ty::Uint(crate::ir::UintTy::U32)),
                (64, false) => Some(Ty::Uint(crate::ir::UintTy::U64)),
                (128, false) => Some(Ty::Uint(crate::ir::UintTy::U128)),
                _ => None,
            },
            ScalarShape::Float { bits } => match bits {
                16 => Some(Ty::Float(crate::ir::FloatTy::F16)),
                32 => Some(Ty::Float(crate::ir::FloatTy::F32)),
                64 => Some(Ty::Float(crate::ir::FloatTy::F64)),
                128 => Some(Ty::Float(crate::ir::FloatTy::F128)),
                _ => None,
            },
            ScalarShape::Bool => Some(Ty::Bool),
            // A char travels in this model as a 32-bit
            // unsigned word (its values are `Value::Uint`),
            // so the denomination it records is the word
            // type of the same width.
            ScalarShape::Char => {
                Some(Ty::Uint(crate::ir::UintTy::U32))
            }
            ScalarShape::Array(elem, n) => Some(Ty::Array(
                Box::new(Self::ty_of_scalar_shape(elem)?),
                *n,
            )),
            ScalarShape::AdtField { inner, .. } => {
                Self::ty_of_scalar_shape(inner)
            }
            // An aggregate shape denominates as the tuple of
            // its fields' denominations, the same conversion
            // the projection machinery applies to the shape
            // (`scalar_shape_to_ty` in `project.rs`): a boxed
            // array of tuples recorded nothing before, so its
            // buffer's reads fell back to the byte
            // denomination and handed out the elements' first
            // bytes as elements. A field whose shape does not
            // denominate (a pointer leaf above all) declines
            // the whole conversion, as before.
            ScalarShape::Fields { fields, .. } => {
                let mut tys = Vec::with_capacity(fields.len());
                for (_, field) in fields {
                    tys.push(Self::ty_of_scalar_shape(field)?);
                }
                Some(Ty::Tuple(tys))
            }
            ScalarShape::AdtFields {
                count, fields, ..
            } => {
                let mut tys = vec![Ty::Unit; *count];
                for (index, _, field) in fields {
                    let ty = Self::ty_of_scalar_shape(field)?;
                    *tys.get_mut(*index as usize)? = ty;
                }
                Some(Ty::Tuple(tys))
            }
            _ => None,
        }
    }

    /// The word denomination of a value's shape (see the
    /// last resort of the element write hierarchy): integer
    /// leaves take the platform word type, a tuple takes
    /// the tuple of its leaves' denominations. Anything
    /// else denominates nothing.
    fn word_ty_of_value(value: &Value) -> Option<Ty> {
        match value {
            Value::Uint(_) => Some(Ty::Uint(crate::ir::UintTy::Usize)),
            Value::Int(_) => Some(Ty::Int(crate::ir::IntTy::Isize)),
            Value::Bool(_) => Some(Ty::Bool),
            Value::Float(_) => Some(Ty::Float(crate::ir::FloatTy::F64)),
            Value::Tuple(items) => {
                let mut tys = Vec::with_capacity(items.len());
                for item in items {
                    tys.push(Self::word_ty_of_value(item)?);
                }
                Some(Ty::Tuple(tys))
            }
            _ => None,
        }
    }

    /// The union stride and field shape a union step names:
    /// the widest field shape in the table is the stride an
    /// element position denominates in, and the step's own
    /// field shape composes and decodes the field's image.
    fn union_stride_and_shape(
        &self,
        idx: usize,
        table: usize,
    ) -> Option<(usize, crate::ir::ScalarShape)> {
        let program = self.program();
        let shapes = program.union_tables.get(table)?;
        let shape = shapes.get(idx)?.as_ref()?.clone();
        let mut stride = 0usize;
        for field in shapes.iter().flatten() {
            let bits = field.bits();
            if bits == 0 || bits % 8 != 0 {
                return None;
            }
            stride = stride.max((bits / 8) as usize);
        }
        if stride == 0 {
            return None;
        }
        Some((stride, shape))
    }

    /// The byte-priced write of a position inside an element
    /// through a union field (a `MaybeUninit` slot of a raw
    /// buffer is the canonical case): the field's byte image,
    /// composed from the union table's shape for the field
    /// (the composition a value-level crossing performs),
    /// lands at the element's position at the union's
    /// stride. The steps inside the field must be field
    /// steps only -- wrappers over the field's value -- and
    /// the written value is the field's value seen through
    /// them, so its image is composed from the value itself
    /// or from the value wrapped back into the one-field
    /// aggregates the steps name. Anything else declines.
    fn alloc_union_field_write(
        &self,
        id: u64,
        addr: u64,
        i: usize,
        idx: usize,
        table: usize,
        rest: &[RefProj],
        value: &Value,
    ) -> Option<InterpResult<()>> {
        if !rest
            .iter()
            .all(|step| matches!(step, RefProj::Field(_)))
        {
            return None;
        }
        let (stride, shape) = self.union_stride_and_shape(idx, table)?;
        let candidates = [
            value.clone(),
            Value::Enum {
                variant: 0,
                fields: vec![value.clone()],
            },
            Value::Tuple(vec![value.clone()]),
        ];
        let mut image = None;
        for candidate in &candidates {
            if let Some(bytes) = self.union_field_bytes(candidate, &shape) {
                image = Some(bytes);
                break;
            }
        }
        let image = image?;
        // The write denominates the block's elements: the
        // field's type is the element type of a buffer of
        // such slots (a `MaybeUninit<T>` buffer's elements
        // are `T`), and consumers that derive a slice's
        // length from the pointee value in the store read
        // the element back under it. First writer wins, as
        // with the byte-offset writes.
        if self.alloc_ty(id).is_none() {
            if let Some(ty) = Self::ty_of_scalar_shape(&shape) {
                self.record_alloc_ty(id, ty);
            }
        }
        let at = addr.checked_add((i as u64).checked_mul(stride as u64)?)?;
        let extent = self.alloc_entry(id)?.size;
        if (at - addr) + image.len() as u64 > extent {
            return None;
        }
        let mut mem = self.memory.borrow_mut();
        Some(mem.write_bytes_maybe(at, &image))
    }

    /// The byte-priced read matching
    /// [`Self::alloc_union_field_write`]: the field's value
    /// decodes from its byte image at the element's
    /// position, and the steps inside the field project
    /// from it.
    fn alloc_union_field_read(
        &self,
        id: u64,
        addr: u64,
        i: usize,
        idx: usize,
        table: usize,
        rest: &[RefProj],
        func: &str,
        place_desc: &str,
    ) -> Option<InterpResult<Value>> {
        let (stride, shape) = self.union_stride_and_shape(idx, table)?;
        let at = addr.checked_add((i as u64).checked_mul(stride as u64)?)?;
        let extent = self.alloc_entry(id)?.size;
        if (at - addr) + stride as u64 > extent {
            return None;
        }
        let bytes = self
            .memory
            .borrow()
            .read_bytes_maybe(at, stride as u64)
            .ok()?;
        let field = self.union_bytes_decode(&bytes, &shape, func, place_desc);
        Some(field.and_then(|value| {
            if rest.is_empty() {
                Ok(value)
            } else {
                self.project_value_ref_t(&value, rest, func, place_desc, None)
            }
        }))
    }

    /// Shape a value's fat-value leaves into the fat-pointer
    /// form the codec stores: a bare string under a
    /// string-reference type becomes a fat reference to the
    /// string's own storage with its byte length, and a byte
    /// string or element tuple under a slice-reference type
    /// becomes a fat reference with its element count -- the
    /// forms a borrow of the value produces, which an
    /// aggregate construction's leaves do not carry. Other
    /// shapes pass through unchanged.
    /// The hole value of a type: the uninitialised value,
    /// recursed into a tuple's fields so a projected write
    /// over the hole patches the field it names (a lenient
    /// load of never-written bytes produces the same shape
    /// where it can run at all).
    fn type_hole(ty: &Ty) -> Value {
        match ty {
            Ty::Tuple(ts) => {
                Value::Tuple(ts.iter().map(Self::type_hole).collect())
            }
            _ => Value::Uninit,
        }
    }

    /// The value with its spelled allocation-root
    /// pointer leaves rewritten to the address form: a
    /// stored aggregate's pointers are addresses (the
    /// denomination rule for aggregate leaves, see
    /// `denominate_at`), and shaping mints fresh
    /// allocations -- a string's or a vector's buffer --
    /// named by allocation. Every allocation carries an
    /// address from birth, so the rewrite is exact; a
    /// leaf with no address on record, or a projected
    /// leaf, is left spelled, and the codec declines the
    /// value as it does any spelled aggregate.
    fn address_spelled_alloc_refs(&self, value: &Value) -> Value {
        match value {
            Value::Ref(RefTarget::Alloc { id, projection })
                if projection.is_empty() =>
            {
                match self.alloc_addrs.borrow().get(id) {
                    Some(addr) => {
                        Value::Ref(RefTarget::Address(*addr))
                    }
                    None => value.clone(),
                }
            }
            Value::Enum { variant, fields } => Value::Enum {
                variant: *variant,
                fields: fields
                    .iter()
                    .map(|f| self.address_spelled_alloc_refs(f))
                    .collect(),
            },
            Value::Tuple(items) => Value::Tuple(
                items
                    .iter()
                    .map(|f| self.address_spelled_alloc_refs(f))
                    .collect(),
            ),
            _ => value.clone(),
        }
    }

    /// A vector in its modelled form (its elements as the
    /// aggregate's fields, or the sparse form) rebuilt as
    /// the real aggregate (a buffer pointer and capacity in
    /// the `RawVec`, the length beside it) over a fresh
    /// element block holding the elements -- the
    /// construction the collection conversions use when they
    /// materialise a modelled vector (see
    /// `vec_deque_from_value`). `None` when the value
    /// already stands in the real aggregate form, and for a
    /// sparse form whose declared length outruns its stored
    /// elements: that form's tail is unmaterialised by
    /// design, and no real aggregate can denote it.
    pub(crate) fn vec_modelled_to_real_form(&self, value: &Value) -> Option<Value> {
        if crate::builtins::vec_real_aggregate_parts(value).is_some() {
            return None;
        }
        // The modelled form's element list: the
        // element-fields aggregate's fields, or the sparse
        // form's stored elements up to its declared length
        // (the same extraction `value_elements` performs
        // for these forms in the builtins).
        let elements = match value {
            Value::Enum { fields, .. } => {
                // An aggregate-prefixed form is not the
                // element list: a value whose first fields
                // are the vector's own bookkeeping (the
                // `RawVec` record, then the length) with the
                // elements trailing behind them is a form
                // the builtin writers maintain and read
                // themselves, and flattening its fields into
                // a fresh buffer would hand the bookkeeping
                // out as elements. The aggregate shape is the
                // one `vec_real_aggregate_parts` walks: the
                // storage field is a two-field record whose
                // first field is a three-field record.
                let aggregate_prefixed = fields.len() >= 2
                    && matches!(&fields[1], Value::Uint(_))
                    && matches!(
                        &fields[0],
                        Value::Enum {
                            fields: buf_fields,
                            ..
                        } if buf_fields.len() == 2
                            && matches!(
                                &buf_fields[0],
                                Value::Enum {
                                    fields: inner_fields,
                                    ..
                                } if inner_fields.len() == 3
                            )
                    );
                if aggregate_prefixed {
                    return None;
                }
                let n = fields.len();
                Some((fields.clone(), n))
            }
            Value::Tuple(items) => {
                let n = items.len();
                Some((items.clone(), n))
            }
            // A string value in a vector place is the
            // byte vector `String::into_bytes`' real body
            // leaves: it moves the string's own storage into
            // the vector without rebuilding it, so the
            // storage arrives in the abstract string form.
            // Its elements are its bytes.
            Value::Str(text) => {
                let items: Vec<Value> = text
                    .bytes()
                    .map(|b| Value::Uint(b as u128))
                    .collect();
                let n = items.len();
                Some((items, n))
            }
            Value::SparseVec { elems, len, cap } => {
                let len = usize::try_from(*len).unwrap_or(usize::MAX);
                if len <= elems.len() {
                    Some((elems[..len].to_vec(), (*cap) as usize))
                } else {
                    None
                }
            }
            _ => None,
        }?;
        let (elements, cap) = elements;
        // An element the producing body wrote through a
        // `MaybeUninit` slot -- the spare-capacity writes
        // of a body-built vector (`clone_to_uninit`, the
        // extend family) -- stands in the modelled form
        // in its storage spelling, the one-field
        // aggregate wrapping the element's own value,
        // where the same slot in the body's own buffer
        // is denominated by the payload type and every
        // typed reader enters the wrapper. The
        // fabricated buffer is a value medium: its slots
        // are read back as element values, so an element
        // whose spelling is the wrapper around a tuple
        // payload is installed as the payload itself,
        // the spelling the aggregate-built elements of
        // the same vector already carry.
        let elements: Vec<Value> = elements
            .into_iter()
            .map(|elem| match elem {
                Value::Enum {
                    variant: 0,
                    fields,
                } if fields.len() == 1
                    && matches!(fields[0], Value::Tuple(_)) =>
                {
                    fields.into_iter().next().unwrap()
                }
                other => other,
            })
            .collect();
        let len = elements.len();
        // The fabricated buffer carries the modelled
        // capacity, not just the live elements: a body that
        // grows the converted vector writes into the spare
        // capacity before it reallocates, and a buffer sized
        // to the length alone refuses those writes as
        // outside its storage.
        let mut slots = elements;
        slots.resize(cap.max(len), Value::Uninit);
        let id = self.alloc_insert(Value::Tuple(slots));
        self.mark_elem_block(id);
        let buf = crate::builtins::raw_vec_value(
            Value::Ref(RefTarget::Alloc {
                id,
                projection: Vec::new(),
            }),
            cap.max(len),
        );
        // The aggregate keeps its allocation spelling: the
        // consumers that take the value from a handle (a
        // local store, the return crossing) navigate by
        // allocation, and the allocator boundary recognises
        // a block base only in that spelling. The byte
        // stores that need the address spelling apply it
        // themselves (see the `fat_shaped_value` arm that
        // wraps this construction).
        Some(Value::Enum {
            variant: 0,
            fields: vec![buf, Value::Uint(len as u128)],
        })
    }

    fn fat_shaped_value(
        &self,
        frames: &[Frame],
        ty: &Ty,
        value: &Value,
    ) -> Value {
        match (ty, value) {
            (Ty::Ref(pointee), Value::Str(text))
                if matches!(&**pointee, Ty::Str) =>
            {
                match self.pointer_address(frames, value, None) {
                    Some(addr) => Value::FatRef {
                        base: Box::new(Value::Ref(
                            RefTarget::Address(addr),
                        )),
                        len: text.len() as u128,
                    },
                    None => value.clone(),
                }
            }
            (Ty::Ref(pointee), Value::Bytes(bytes))
                if matches!(&**pointee, Ty::Slice(_)) =>
            {
                match self.pointer_address(frames, value, None) {
                    Some(addr) => Value::FatRef {
                        base: Box::new(Value::Ref(
                            RefTarget::Address(addr),
                        )),
                        len: bytes.len() as u128,
                    },
                    None => value.clone(),
                }
            }
            (Ty::Tuple(ts), Value::Tuple(items))
                if ts.len() == items.len() =>
            {
                Value::Tuple(
                    ts.iter()
                        .zip(items.iter())
                        .map(|(t, item)| self.fat_shaped_value(frames, t, item))
                        .collect(),
                )
            }
            // A string in its abstract form under a
            // `String` position: the codec stores the
            // aggregate form (a buffer of the bytes and
            // the length beside it), so materialise the
            // storage the abstract form denotes, exactly
            // as the raw-parts walks' entry does (see
            // `materialise_string_slot`).
            (Ty::Adt(name), Value::Str(text))
                if matches!(
                    name.as_str(),
                    "std::string::String" | "alloc::string::String"
                ) =>
            {
                // The aggregate `materialise_string_slot`
                // builds, over a buffer that is resident in
                // guest memory from birth (the flat byte
                // block `alloc_insert` makes of a byte
                // string): the stored aggregate's pointer
                // is the buffer's address, so the bytes the
                // pointer names must be the memory's bytes,
                // not a handle the address cannot see.
                let len = text.len();
                let id = self
                    .alloc_insert(Value::Bytes(text.as_bytes().to_vec()));
                self.mark_elem_block(id);
                self.record_alloc_layout(id, len as u64, 1);
                let ptr = match self.alloc_addrs.borrow().get(&id) {
                    Some(addr) => {
                        Value::Ref(RefTarget::Address(*addr))
                    }
                    None => Value::Ref(RefTarget::Alloc {
                        id,
                        projection: Vec::new(),
                    }),
                };
                Value::Enum {
                    variant: 0,
                    fields: vec![Value::Enum {
                        variant: 0,
                        fields: vec![
                            crate::builtins::raw_vec_value(ptr, len),
                            Value::Uint(len as u128),
                        ],
                    }],
                }
            }
            // A vector in its modelled form (its elements
            // as the aggregate's fields, or the sparse
            // form) under a `Vec` position: the codec
            // stores the real aggregate (a buffer pointer
            // and capacity in the `RawVec`, the length
            // beside it), so build that aggregate over a
            // fresh element block holding the elements --
            // the construction the collection conversions
            // use when they materialise a modelled vector
            // (see `vec_deque_from_value`). A value already
            // in the real aggregate form stands as it is.
            (Ty::Adt(name), _)
                if matches!(
                    name.as_str(),
                    "std::vec::Vec" | "alloc::vec::Vec"
                ) =>
            {
                match self.vec_modelled_to_real_form(value) {
                    Some(real) => self.address_spelled_alloc_refs(&real),
                    None => value.clone(),
                }
            }
            _ => value.clone(),
        }
    }

    /// Whether `steps` walk into `ty`: every field step
    /// lands on a field of the aggregate the walk has
    /// reached. A caller-supplied root type is an element
    /// block's element type only when the projection
    /// remaining after the position step walks into it;
    /// when it does not, the root type is the projected
    /// leaf's own type (a field write through a pointer
    /// the caller formed at the leaf -- `&mut pair.1`
    /// reaching the block as a byte offset, a field step
    /// and an `i32` root type) and the block's recorded
    /// element type denominates the element instead.
    fn projection_walks_ty(&self, ty: &Ty, steps: &[RefProj]) -> bool {
        let mut cur = ty.clone();
        let mut variant = 0usize;
        for step in steps {
            match step {
                RefProj::Downcast(v) => variant = *v as usize,
                RefProj::Field(k) => {
                    match self.adt_field_ty(&cur, variant, *k) {
                        Some(next) => {
                            cur = next;
                            variant = 0;
                        }
                        None => return false,
                    }
                }
                _ => return false,
            }
        }
        true
    }

    fn alloc_element_write(
        &self,
        frames: &[Frame],
        id: u64,
        original: &[RefProj],
        projection: &[RefProj],
        value: Value,
        root_ty: Option<&Ty>,
    ) -> Option<InterpResult<()>> {
        if !self.is_elem_block(id) {
            return None;
        }
        let addr = self.alloc_addrs.borrow().get(&id).copied()?;
        let codec = &self.codec;
        // A byte-displaced position (the target's own first
        // step, before the element-block translation).
        if let Some(RefProj::ByteOffset(d)) = original.first() {
            if *d < 0 {
                return None;
            }
            let at = addr.checked_add(*d as u64)?;
            if original.len() > 1 {
                // A position inside the element at the byte
                // offset (a field of a table bucket the raw
                // pointer names by displacement): load the
                // element the recorded or caller-supplied
                // type denominates, assign into it, store it
                // back -- the index arm's inside-element
                // path, priced by bytes. The offset must be
                // a whole number of elements.
                let t = match root_ty {
                    Some(t)
                        if self
                            .projection_walks_ty(t, &original[1..]) =>
                    {
                        t.clone()
                    }
                    _ => self.alloc_ty(id)?,
                };
                let size = self.ty_size_full(&t)?;
                if size == 0 || (*d as u64) % size != 0 {
                    return None;
                }
                let extent = self
                    .alloc_entry(id)
                    .map(|info| info.size)
                    .unwrap_or(0);
                if *d as u64 + size > extent {
                    return None;
                }
                let mut element =
                    self.codec_lenient
                        .load(&self.memory.borrow(), at, &t)
                        .ok()?;
                let place_desc = format!("allocation #{id}");
                if let Err(e) = assign_projected(
                    &mut element,
                    &original[1..],
                    value,
                    "<allocation>",
                    &place_desc,
                    true,
                    Some(self.program()),
                    Some(t.clone()),
                ) {
                    return Some(Err(e));
                }
                let denominated =
                    self.denominate_value(frames, &element, None)?;
                let denominated = if codec.encodable(&t, &denominated) {
                    denominated
                } else {
                    let shaped =
                        self.fat_shaped_value(frames, &t, &denominated);
                    if codec.encodable(&t, &shaped) {
                        shaped
                    } else {
                        return None;
                    }
                };
                let mut mem = self.memory.borrow_mut();
                return Some(codec.store(&mut mem, at, &t, &denominated));
            }
            // The whole element at the byte offset: the
            // caller's type denominates it when present; a
            // caller naming none writes through the type on
            // record for the block (the inside-element path
            // above already trusts the record the same way),
            // priced by bytes -- the offset must be a whole
            // number of elements and the element must land
            // inside the block.
            let t = match root_ty {
                Some(t) => t.clone(),
                None => self.alloc_ty(id)?,
            };
            let size = self.ty_size_full(&t)?;
            if size == 0 || (*d as u64) % size != 0 {
                return None;
            }
            let extent = self
                .alloc_entry(id)
                .map(|info| info.size)
                .unwrap_or(0);
            if *d as u64 + size > extent {
                return None;
            }
            // A one-byte element denominates nothing its
            // width does not already say, and letting it
            // claim the block is what breaks mixed blocks:
            // a raw table's control-byte store would
            // otherwise denominate the whole table in bytes
            // ahead of its bucket accesses (the same
            // discipline `alloc_offset_absorb` keeps for
            // pointer offsets).
            if size > 1 && self.alloc_ty(id).is_none() {
                self.record_alloc_ty(id, t.clone());
            }
            let denominated = self.denominate_value(frames, &value, None)?;
            let denominated = if codec.encodable(&t, &denominated) {
                denominated
            } else {
                let shaped = self.fat_shaped_value(frames, &t, &denominated);
                if codec.encodable(&t, &shaped) {
                    shaped
                } else {
                    return None;
                }
            };
            let mut mem = self.memory.borrow_mut();
            let stored = codec.store(&mut mem, at, &t, &denominated);
            return Some(stored);
        }
        // A window step at the head: the steps after it
        // address the window's elements from the block's
        // flat sequence (a slice formed inside the block --
        // a split's remainder written back through is the
        // canonical case), so compose the window with the
        // step that follows it and let the element paths
        // below judge the composed position. Without it
        // the write declines to the handle fiction, whose
        // uninitialised seed then shadows a memory-resident
        // block behind holes its later writes misprice.
        if let Some(RefProj::Subslice { offset, len }) =
            projection.first()
        {
            let (offset, len) = (*offset, *len);
            // A whole-value write at a window position with
            // no following step: the window is the pointer's
            // provenance (a spare-capacity slice the store's
            // destination was indexed out of), and the value
            // -- denominated by the caller's type as one
            // element -- occupies the window's first element.
            // Composing has no step to compose with, and the
            // demote below would price the window in the
            // block's units and splice the value's fields
            // across them; the element position at the
            // window's head is the position the store
            // denotes.
            if projection.len() == 1 && root_ty.is_some() {
                return self.alloc_element_write(
                    frames,
                    id,
                    original,
                    &[RefProj::Index(offset)],
                    value,
                    root_ty,
                );
            }
            let composed: Option<Vec<RefProj>> =
                match projection.get(1) {
                    Some(RefProj::Index(j)) => {
                        let j = *j;
                        if j < len {
                            offset.checked_add(j).map(|flat_i| {
                                let mut flat =
                                    vec![RefProj::Index(flat_i)];
                                flat.extend_from_slice(&projection[2..]);
                                flat
                            })
                        } else {
                            None
                        }
                    }
                    Some(RefProj::Subslice {
                        offset: inner_offset,
                        len: inner_len,
                    }) => {
                        let (inner_offset, inner_len) =
                            (*inner_offset, *inner_len);
                        if inner_offset + inner_len <= len {
                            offset.checked_add(inner_offset).map(
                                |head| {
                                    let mut flat =
                                        vec![RefProj::Subslice {
                                            offset: head,
                                            len: inner_len,
                                        }];
                                    flat.extend_from_slice(
                                        &projection[2..],
                                    );
                                    flat
                                },
                            )
                        } else {
                            None
                        }
                    }
                    Some(RefProj::ByteOffset(d)) => {
                        let d = *d;
                        let mut elem_size: Option<u64> = None;
                        if d >= 0 {
                            if let Some(t) = self.alloc_ty(id) {
                                elem_size = match &t {
                                    Ty::Array(elem, _)
                                    | Ty::Slice(elem) => {
                                        self.ty_size_full(elem)
                                    }
                                    _ => self.ty_size_full(&t),
                                };
                            }
                            if elem_size.is_none() {
                                elem_size = self.elem_block_width(id);
                            }
                        }
                        match elem_size {
                            Some(size)
                                if size > 0
                                    && d >= 0
                                    && (d as u64) % size == 0 =>
                            {
                                offset
                                    .checked_add(
                                        (d as u64 / size) as usize,
                                    )
                                    .map(|flat_i| {
                                        let mut flat = vec![
                                            RefProj::Index(flat_i),
                                        ];
                                        flat.extend_from_slice(
                                            &projection[2..],
                                        );
                                        flat
                                    })
                            }
                            _ => None,
                        }
                    }
                    _ => None,
                };
            if let Some(flat) = composed {
                return self.alloc_element_write(
                    frames, id, original, &flat, value, root_ty,
                );
            }
            return None;
        }
        let Some(RefProj::Index(i)) = projection.first() else {
            return None;
        };
        let i = *i;
        // A position inside the element through a union
        // field: the write is the field's byte image at the
        // element's position, priced in bytes at the union's
        // stride (see `alloc_union_field_write`).
        if let Some(RefProj::UnionField { idx, table }) = projection.get(1) {
            return self.alloc_union_field_write(
                id, addr, i, *idx, *table, &projection[2..], &value,
            );
        }
        // A step continuing from the element position in
        // the block's flat sequence -- a second index, a
        // window, or a byte displacement priced by pointer
        // arithmetic -- rather than a position inside the
        // element stored there: compose the pair against
        // the sequence first (the reading `alloc_memory_read`
        // gives the same pairs, mirrored for writes), unless
        // the element is itself a sequence the step ranges
        // over (a nested array value in the block). Without
        // it the write descends into the element and the
        // window or index is judged against the element's
        // own shape (a scalar element rejects a window over
        // it outright).
        {
            let head_target = Resolved::Alloc {
                id,
                projection: vec![RefProj::Index(i)],
            };
            let head = self.alloc_memory_read(
                frames,
                &head_target,
                &[RefProj::Index(i)],
                None,
                "<allocation>",
                "allocation",
            );
            if let Some(Ok(head_value)) = head {
                let type_absorbs = match self.alloc_ty(id) {
                    Some(Ty::Array(..) | Ty::Slice(..)) => true,
                    Some(_) => false,
                    None => true,
                };
                let composed: Option<Vec<RefProj>> =
                    match projection.get(1) {
                        Some(RefProj::Index(j)) => {
                            let j = *j;
                            let absorbs = type_absorbs
                                && match &head_value {
                                    Value::Tuple(items) => {
                                        j < items.len()
                                    }
                                    Value::Bytes(bytes) => {
                                        j < bytes.len()
                                    }
                                    _ => false,
                                };
                            if absorbs {
                                None
                            } else {
                                i.checked_add(j).map(|flat_i| {
                                    let mut flat =
                                        vec![RefProj::Index(flat_i)];
                                    flat.extend_from_slice(
                                        &projection[2..],
                                    );
                                    flat
                                })
                            }
                        }
                        Some(RefProj::Subslice { offset, len }) => {
                            let (offset, len) = (*offset, *len);
                            let absorbs = type_absorbs
                                && match &head_value {
                                    Value::Tuple(items) => {
                                        offset + len <= items.len()
                                    }
                                    Value::Bytes(bytes) => {
                                        offset + len <= bytes.len()
                                    }
                                    _ => false,
                                };
                            if absorbs {
                                None
                            } else {
                                i.checked_add(offset).map(|head| {
                                    let mut flat =
                                        vec![RefProj::Subslice {
                                            offset: head,
                                            len,
                                        }];
                                    flat.extend_from_slice(
                                        &projection[2..],
                                    );
                                    flat
                                })
                            }
                        }
                        Some(RefProj::ByteOffset(d)) => {
                            let d = *d;
                            let mut elem_size: Option<u64> = None;
                            if d >= 0 {
                                if let Some(t) = self.alloc_ty(id) {
                                    elem_size = match &t {
                                        Ty::Array(elem, _)
                                        | Ty::Slice(elem) => {
                                            self.ty_size_full(elem)
                                        }
                                        _ => self.ty_size_full(&t),
                                    };
                                }
                                if elem_size.is_none() {
                                    elem_size =
                                        self.elem_block_width(id);
                                }
                            }
                            match elem_size {
                                Some(size)
                                    if size > 0
                                        && d >= 0
                                        && (d as u64) % size == 0 =>
                                {
                                    i.checked_add(
                                        (d as u64 / size) as usize,
                                    )
                                    .map(|flat_i| {
                                        let mut flat = vec![
                                            RefProj::Index(flat_i),
                                        ];
                                        flat.extend_from_slice(
                                            &projection[2..],
                                        );
                                        flat
                                    })
                                }
                                _ => None,
                            }
                        }
                        _ => None,
                    };
                if let Some(flat) = composed {
                    return self.alloc_element_write(
                        frames, id, original, &flat, value, root_ty,
                    );
                }
            }
        }
        let (elem_ty, elem_size) = match root_ty {
            Some(t)
                if projection.len() <= 1
                    || self.projection_walks_ty(t, &projection[1..]) =>
            {
                (Some(t.clone()), Some(self.ty_size_full(t)?))
            }
            _ => match self.alloc_ty(id) {
                Some(t) => {
                    let size = self.ty_size_full(&t);
                    (Some(t), size)
                }
                None => (None, self.elem_block_width(id)),
            },
        };
        if elem_ty.is_none() && elem_size.is_none() {
            // No denomination on record for this block's
            // elements: a single-element write of a byte-sized
            // scalar (through any one-field wrappers) is a
            // byte write at the position -- the shape the
            // bulk fill operations take over a raw table
            // whose control bytes no typed access has named
            // yet. Anything wider or deeper declines, as
            // before.
            if projection.len() != 1 {
                return None;
            }
            let byte = Self::byte_sized_scalar(&value)?;
            let at = addr.checked_add(i as u64)?;
            let mut mem = self.memory.borrow_mut();
            return Some(mem.write_bytes(at, &[byte]));
        }
        if projection.len() == 1 && root_ty.is_none() {
            // The denominations an element position can
            // carry, in the order they are trusted (the read
            // side's hierarchy, mirrored): the element type
            // on record for the block, the element width on
            // record, and the byte denomination. A raw block
            // mixes denominations (a table's buckets under
            // one type, its control bytes as bytes), so a
            // denomination only stands when the position it
            // names lands inside the block's extent and the
            // value encodes under it; the first one that does
            // stands. (With a caller-supplied type the
            // caller's evidence is authoritative and the
            // single path below judges the write, as before.)
            let extent = self
                .alloc_entry(id)
                .map(|info| info.size)
                .unwrap_or(0);
            if let Some(t) = self.alloc_ty(id) {
                // A sequence type on record is the block's
                // root type: an index step into the block
                // names one of its elements, so the
                // denomination an element position carries
                // is the sequence's element type (the read
                // side's root rule, mirrored).
                let t = match &t {
                    Ty::Array(elem, _) | Ty::Slice(elem) => {
                        (**elem).clone()
                    }
                    _ => t,
                };
                if let Some(size) = self.ty_size_full(&t) {
                    if size > 0 {
                        if let Some(at) = (i as u64)
                            .checked_mul(size)
                            .and_then(|off| addr.checked_add(off))
                        {
                            if at + size <= addr + extent {
                                if let Some(denominated) = self
                                    .denominate_value(frames, &value, None)
                                {
                                    // Shaping (see the
                                    // byte-offset arm) rescues
                                    // a value whose abstract
                                    // leaves the codec cannot
                                    // encode.
                                    let denominated =
                                        if codec.encodable(&t, &denominated) {
                                            Some(denominated)
                                        } else {
                                            let shaped = self
                                                .fat_shaped_value(
                                                    frames,
                                                    &t,
                                                    &denominated,
                                                );
                                            if codec.encodable(&t, &shaped) {
                                                Some(shaped)
                                            } else {
                                                None
                                            }
                                        };
                                    if let Some(denominated) = denominated {
                                        let mut mem =
                                            self.memory.borrow_mut();
                                        return Some(codec.store(
                                            &mut mem,
                                            at,
                                            &t,
                                            &denominated,
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if let Some(width) = self.elem_block_width(id) {
                if width > 0 && width <= 16 {
                    if let Some(at) = (i as u64)
                        .checked_mul(width)
                        .and_then(|off| addr.checked_add(off))
                    {
                        if at + width <= addr + extent {
                            if let Some(t) =
                                Self::scalar_ty_for_width(&value, width)
                            {
                                // The width on record came
                                // from a typed bulk access; the
                                // value's own scalar type at
                                // that width is the block's
                                // element denomination, and
                                // recording it (first writer
                                // wins, as the lone-scalar arm
                                // below records its word type)
                                // lets the block's whole loads
                                // decode its elements at the
                                // type they were written with
                                // instead of refusing for want
                                // of a type on record. Only a
                                // write at the block's first
                                // element denominates the
                                // block: a byte-shaped sequence
                                // write over a later region (a
                                // raw table's control bytes,
                                // stored as a byte group) names
                                // that region's type, not the
                                // block's elements'.
                                if i == 0 && self.alloc_ty(id).is_none() {
                                    self.record_alloc_ty(id, t.clone());
                                }
                                if let Some(denominated) = self
                                    .denominate_value(frames, &value, None)
                                {
                                    // Shaping (see the
                                    // byte-offset arm) rescues
                                    // a value whose abstract
                                    // leaves the codec cannot
                                    // encode.
                                    let denominated =
                                        if codec.encodable(&t, &denominated) {
                                            Some(denominated)
                                        } else {
                                            let shaped = self
                                                .fat_shaped_value(
                                                    frames,
                                                    &t,
                                                    &denominated,
                                                );
                                            if codec.encodable(&t, &shaped) {
                                                Some(shaped)
                                            } else {
                                                None
                                            }
                                        };
                                    if let Some(denominated) = denominated {
                                        let mut mem =
                                            self.memory.borrow_mut();
                                        return Some(codec.store(
                                            &mut mem,
                                            at,
                                            &t,
                                            &denominated,
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if let Some(byte) = Self::byte_sized_scalar(&value) {
                if (i as u64) < extent {
                    let at = addr.checked_add(i as u64)?;
                    let mut mem = self.memory.borrow_mut();
                    return Some(mem.write_bytes(at, &[byte]));
                }
            }
            // No denomination on record anywhere: the value
            // itself is the only evidence of the element's
            // shape. A lone scalar denominates at its word
            // type -- the platform word is the width a scalar
            // value in this model carries -- and the write
            // records it, first writer wins, so the block's
            // later accesses share the denomination. An
            // aggregate value declines: its leaves' widths
            // are not the platform word (a bucket copied out
            // of a hash table is `(i32, i32)`, not
            // `(isize, isize)`), so pricing it here would
            // store the wrong width over its neighbours and
            // record a false element type for the block.
            // Aggregate copies arrive through the copy paths,
            // which denominate their byte image exactly (see
            // `copy_bytes_into_elem_block`); any other
            // aggregate write keeps the demote below.
            if self.alloc_ty(id).is_none()
                && !matches!(value, Value::Tuple(_) | Value::Enum { .. })
            {
                if let Some(t) = Self::word_ty_of_value(&value) {
                    if let Some(size) = self.ty_size_full(&t) {
                        if size > 0 {
                            if let Some(at) = (i as u64)
                                .checked_mul(size)
                                .and_then(|off| addr.checked_add(off))
                            {
                                if at + size <= addr + extent {
                                    if let Some(denominated) = self
                                        .denominate_value(
                                            frames,
                                            &value,
                                            None,
                                        )
                                    {
                                        if codec.encodable(
                                            &t,
                                            &denominated,
                                        ) {
                                            self.record_alloc_ty(
                                                id,
                                                t.clone(),
                                            );
                                            let mut mem = self
                                                .memory
                                                .borrow_mut();
                                            return Some(codec.store(
                                                &mut mem,
                                                at,
                                                &t,
                                                &denominated,
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            return None;
        }
        let elem_size = elem_size?;
        if elem_size == 0 {
            return None;
        }
        let at = addr.checked_add((i as u64).checked_mul(elem_size)?)?;
        if projection.len() == 1 {
            let t = match &elem_ty {
                Some(t) => t.clone(),
                None => Self::scalar_ty_for_width(&value, elem_size)?,
            };
            let denominated = self.denominate_value(frames, &value, None)?;
            // Shaping (see the byte-offset arm) rescues a
            // value in a modelled form the codec cannot
            // encode -- a string in its abstract form under
            // a `String` element, the shape a collect's
            // first-element write carries when the element
            // came from a modelled producer. Without the
            // rescue the write falls to the demote below,
            // whose fiction then holds the element in its
            // modelled form, a form the block's element
            // readers do not serve.
            let denominated = if codec.encodable(&t, &denominated) {
                denominated
            } else {
                let shaped = self.fat_shaped_value(frames, &t, &denominated);
                if codec.encodable(&t, &shaped) {
                    shaped
                } else {
                    return None;
                }
            };
            let mut mem = self.memory.borrow_mut();
            return Some(codec.store(&mut mem, at, &t, &denominated));
        }
        // A position inside the element: load the element,
        // assign into it, store it back.
        let t = elem_ty?;
        let mut element = self.codec_lenient
            .load(&self.memory.borrow(), at, &t)
            .ok()?;
        let place_desc = format!("allocation #{id}");
        if let Err(e) = assign_projected(
            &mut element,
            &projection[1..],
            value,
            "<allocation>",
            &place_desc,
            true,
            Some(self.program()),
            Some(t.clone()),
        ) {
            return Some(Err(e));
        }
        let denominated = self.denominate_value(frames, &element, None)?;
        if !codec.encodable(&t, &denominated) {
            return None;
        }
        let mut mem = self.memory.borrow_mut();
        Some(codec.store(&mut mem, at, &t, &denominated))
    }

    pub(crate) fn write_resolved(
        &self,
        frames: &mut Vec<Frame>,
        target: &Resolved,
        value: Value,
    ) -> InterpResult<()> {
        self.write_resolved_typed(frames, target, value, None)
    }

    /// The declared type at the position the remainder of a
    /// union-crossing write addresses (see
    /// [`Self::write_resolved_typed`]): the target root's
    /// declared type — the same evidence the ordinary path's
    /// per-target arms compute — walked through the projection
    /// prefix the crossing consumed, up to and including its
    /// union field step. `None` when the walk cannot follow
    /// the prefix (the crossing's remainder then keeps the
    /// shape-only judgments, as before).
    fn crossing_rest_ty(
        &self,
        target: &Resolved,
        func: &str,
        rest: &[RefProj],
    ) -> Option<Ty> {
        let effective;
        let (projection, root_ty) = match target {
            Resolved::Place { local, projection, .. } => {
                let root_ty = self
                    .program()
                    .get(func)
                    .and_then(|body| body.local_ty(Local(*local)))
                    .cloned()?;
                (projection.as_slice(), root_ty)
            }
            Resolved::Static { name, projection } => {
                let root_ty = self.program().static_tys.get(name).cloned()?;
                (projection.as_slice(), root_ty)
            }
            Resolved::Alloc { id, projection } => {
                effective = self.elem_block_projection(*id, projection);
                let root_ty = self.alloc_ty(*id)?;
                let root_ty = if self.is_elem_block(*id) {
                    Ty::Slice(Box::new(root_ty))
                } else {
                    root_ty
                };
                (effective.as_slice(), root_ty)
            }
            Resolved::Value(..) => return None,
        };
        let pos = projection
            .iter()
            .position(|s| matches!(s, RefProj::UnionField { .. }))?;
        if projection[pos + 1..] != *rest {
            return None;
        }
        // The written field's type: its recorded scalar shape
        // names it with the generics instantiated, where the
        // field-table walk through a generic wrapper (a
        // `ManuallyDrop<T>` field, a `MaybeUninit<T>` field)
        // loses the type at the wrapper's parameter. The
        // shape's answer therefore stands when it has one;
        // the walk's answer covers the rest.
        let RefProj::UnionField { idx, table } = projection[pos] else {
            unreachable!("the position names a union field step")
        };
        if let Some(shape) = self
            .program()
            .union_tables
            .get(table)
            .and_then(|shapes| shapes.get(idx))
            .and_then(|o| o.as_ref())
        {
            if let Some(ty) = scalar_shape_to_ty(shape) {
                return Some(ty);
            }
        }
        step_ty_across(Some(self.program()), Some(root_ty), &projection[..=pos])
    }

    /// The flat-storage splice (see the offer in
    /// [`Self::write_resolved_typed`]): a scalar `value`
    /// written through a pointer at the byte storage an
    /// allocation or static root holds as [`Value::Bytes`].
    /// The storage is its own denomination -- its bytes are
    /// the value -- so no recorded type or layout is needed
    /// to price the write (the byte view above declines a
    /// root with no type on record, which is how the
    /// fabricated storages -- a signal frame, a process
    /// argument string -- arrive here): the projection's
    /// steps are byte steps (a byte offset, or an index into
    /// the flat storage, the only element denomination it
    /// has), and the write's width is the pointee's declared
    /// width when the caller's evidence names a scalar, else
    /// the one byte a byte value carries. The splice applies
    /// only when the whole width lands inside the storage;
    /// anything else declines and the ordinary paths judge
    /// the write, so an out-of-range displaced write keeps
    /// the projection error it has today. A non-scalar value
    /// declines: a value that denotes the storage itself (a
    /// fresh byte string, an aggregate) is a whole-value
    /// write, which the arms below apply by replacement, as
    /// a direct assignment to the storage's own place does.
    /// Element blocks decline: their base pointer denotes
    /// element 0 of the element tuple, a denomination the
    /// allocation arm below already applies.
    fn bytes_storage_splice(
        &self,
        target: &Resolved,
        value: &Value,
        root_ty: Option<&Ty>,
    ) -> Option<InterpResult<()>> {
        let projection: &[RefProj] = match target {
            Resolved::Alloc { id, projection } => {
                if self.is_elem_block(*id) {
                    return None;
                }
                projection
            }
            Resolved::Static { projection, .. } => projection,
            _ => return None,
        };
        // The projection's byte position: every step over a
        // flat storage is a byte step.
        let mut pos: usize = 0;
        for step in projection {
            pos = match step {
                RefProj::ByteOffset(d) if *d >= 0 => pos.checked_add(*d as usize)?,
                RefProj::Index(i) => pos.checked_add(*i)?,
                _ => return None,
            };
        }
        // The write's width and bits: the pointee's declared
        // scalar width when the caller's evidence names one,
        // else the single byte a byte value carries.
        let (bits, width) = match root_ty.and_then(scalar_shape_of_ty) {
            Some(shape) if shape.bits() % 8 == 0 => {
                let width = (shape.bits() / 8) as usize;
                if width == 0 || width > 16 {
                    return None;
                }
                (self.flatten_scalar(value, &shape).ok()?, width)
            }
            _ => (u128::from(value_as_storage_byte(value)?), 1),
        };
        let end = pos.checked_add(width)?;
        match target {
            Resolved::Alloc { id, .. } => {
                // The flat byte block's bytes live in its
                // guest memory (see `bytes_storage_read`); a
                // handle-held byte value splices in place.
                if self.alloc_is_handle_held(*id) {
                    let mut store = self.alloc_handles.borrow_mut();
                    let slot = store.get_mut(id)?;
                    let Value::Bytes(bytes) = slot else {
                        return None;
                    };
                    if end > bytes.len() {
                        return None;
                    }
                    for k in 0..width {
                        bytes[pos + k] = ((bits >> (8 * k)) & 0xff) as u8;
                    }
                    return Some(Ok(()));
                }
                let info = self.alloc_entry(*id)?;
                if !info.flat_bytes {
                    return None;
                }
                let len =
                    info.layout.map(|(size, _)| size).unwrap_or(0) as usize;
                if end > len {
                    return None;
                }
                let addr = self.alloc_addrs.borrow().get(id).copied()?;
                let mut buf = [0u8; 16];
                for k in 0..width {
                    buf[k] = ((bits >> (8 * k)) & 0xff) as u8;
                }
                self.memory
                    .borrow_mut()
                    .write_bytes(addr + pos as u64, &buf[..width])
                    .ok()?;
                Some(Ok(()))
            }
            Resolved::Static { name, .. } => {
                if self.static_is_handle_held(name) {
                    let mut store = self.static_handles.borrow_mut();
                    let slot = store.get_mut(name)?;
                    let Value::Bytes(bytes) = slot else {
                        return None;
                    };
                    if end > bytes.len() {
                        return None;
                    }
                    for k in 0..width {
                        bytes[pos + k] = ((bits >> (8 * k)) & 0xff) as u8;
                    }
                    return Some(Ok(()));
                }
                // A flat byte static's content is its
                // statics-region bytes: the write lands there.
                let addr = self.static_address(name);
                let flat = self
                    .memory
                    .borrow()
                    .allocation_info(addr)
                    .map(|info| info.flat_bytes)
                    .unwrap_or(false);
                if !flat {
                    return None;
                }
                let len = self
                    .memory
                    .borrow()
                    .allocation_info(addr)
                    .and_then(|info| info.layout)
                    .map(|(size, _)| size)
                    .unwrap_or(0) as usize;
                if end > len {
                    return None;
                }
                let mut buf = [0u8; 16];
                for k in 0..width {
                    buf[k] = ((bits >> (8 * k)) & 0xff) as u8;
                }
                self.memory
                    .borrow_mut()
                    .write_bytes(addr + pos as u64, &buf[..width])
                    .ok()?;
                Some(Ok(()))
            }
            _ => unreachable!("the target kinds were matched above"),
        }
    }

    /// [`Self::write_resolved`] with the caller's type evidence:
    /// `root_ty`, the declared type of the value at the target's
    /// root (for an allocation target, its pointee type), is
    /// walked alongside the projected assignment so the
    /// navigation's wrapper judgments can consult the declared
    /// types (see `wrapper_descent_sanctioned`). Callers without
    /// evidence use `write_resolved`, whose judgments are the
    /// shape-only ones.
    /// Whether a resolved target denotes one element of a
    /// storage-less buffer: a fat pointer value whose base
    /// is a bare address no allocation, static or place
    /// stands behind (the dangling pointer a zero-sized
    /// buffer's construction forms), at an in-bounds index
    /// step. The buffer's elements were never stored
    /// anywhere -- each is the uninitialised slot an elided
    /// store leaves -- so a write at such a position has no
    /// storage to update. The judgement is the write side
    /// of the element reading's (see `slice_elements_ref`):
    /// the same base shape, the same deref failure.
    fn storage_less_fat_elem(
        &self,
        frames: &[Frame],
        base: &Value,
        projection: &[RefProj],
    ) -> bool {
        let Value::FatRef {
            base: inner,
            len,
        } = base
        else {
            return false;
        };
        if !matches!(&**inner, Value::Ref(RefTarget::Address(_))) {
            return false;
        }
        if self.deref_value(frames, inner).is_ok() {
            return false;
        }
        matches!(projection, [RefProj::Index(i)] if (*i as u128) < *len)
    }

    pub(crate) fn write_resolved_typed(
        &self,
        frames: &mut Vec<Frame>,
        target: &Resolved,
        value: Value,
        root_ty: Option<&Ty>,
    ) -> InterpResult<()> {
        // A zero-sized write into an allocation carries no
        // bytes: it must not record a type on the block,
        // demote it, or otherwise disturb its denomination.
        // A `ThinBox`'s unit header written ahead of its
        // value is the standing case: the header's write is
        // a no-op the value's own write must find the block
        // pristine after.
        if matches!(target, Resolved::Alloc { .. }) {
            if let Some(ty) = root_ty {
                if self.ty_size_full(ty) == Some(0) {
                    // The write itself stays a no-op, but an
                    // element position of an element block is
                    // accounted in the block's held value: the
                    // block's element sequence is the only
                    // record of how many elements stand in it,
                    // and a zero-sized buffer's pushes are
                    // exactly these writes (see
                    // `account_zero_sized_element_write`).
                    self.account_zero_sized_element_write(target, &value);
                    return Ok(());
                }
            }
        }
        // A typed write at an allocation's root is a write
        // of the allocation's whole storage value: the first
        // such write records the allocation's root type, the
        // layout oracle the address walks consult for
        // allocations created by the allocator shim (which
        // knows only the allocation's size and alignment).
        // First writer wins: an allocation's storage type is
        // fixed by what first fills it, and later root writes
        // are views of the same storage. A write through the
        // block's slot step alone -- a single index or field
        // step onto the one-element tuple a raw block stores
        // its value in -- is a root write in the same sense
        // when the value it carries is an aggregate spanning
        // the whole allocation: the counted allocations'
        // constructors store their inner aggregate exactly
        // so, and no plainer root write need ever reach the
        // block (an `ArcInner` store is the standing case --
        // its `RcInner` sibling happens to be stored again
        // at the root later, an `ArcInner` never is).
        if let Resolved::Alloc {
            id,
            projection,
        } = target
        {
            // The aggregate must span the whole allocation,
            // judged by its type's layout: the size the
            // layout tables record for the type (resolving a
            // bare ADT name the instance resolution leaves
            // ambiguous by the allocation's own size, as the
            // address walks resolve it) is the allocation's
            // recorded size.
            let slot_step = projection.len() == 1
                && matches!(
                    projection[0],
                    RefProj::Index(0) | RefProj::Field(0)
                )
                && matches!(value, Value::Tuple(_) | Value::Enum { .. })
                && root_ty.is_some_and(|ty| {
                    let size = self.alloc_entry(*id).map(|info| info.size);
                    self.ty_size_full(ty).is_some_and(|total| Some(total) == size)
                        || match ty {
                            Ty::Adt(name) => size.is_some_and(|size| {
                                self.adt_instance_for_size(name, size).is_some()
                            }),
                            _ => false,
                        }
                });
            if (projection.is_empty() || slot_step)
                && self.alloc_ty(*id).is_none()
            {
                if let Some(ty) = root_ty {
                    if !matches!(ty, Ty::Unit) {
                        self.record_alloc_ty(*id, ty.clone());
                    }
                }
            }
        }
        // Mirror the write into the guest memory (migration
        // increment M1-2, see `mirror_write`): the byte image
        // lands at the target's address while the value
        // stores remain the resolution path.
        self.mirror_write(frames, target, &value);
        // A write crossing a union field boundary composes
        // with the held field's bytes (see
        // `union_crossing_write`); every other write takes the
        // ordinary path below.
        // A write through a target carrying a recorded
        // denomination (see `RefProj::View`) first offers the
        // span to the byte view, which splices the value's
        // bytes into the birth storage (see
        // `Interpreter::view_write`); a declined view falls to
        // the paths below unchanged.
        if !matches!(target, Resolved::Value(..)) {

            if let Some(written) = self.view_write(frames, target, &value) {
                return written;
            }
        }
        // A scalar write through a pointer into the flat
        // byte storage a target root holds as `Value::Bytes`
        // splices into the storage at the projection's byte
        // position (see `bytes_storage_splice`); the splice
        // declines the writes that are not that shape, which
        // fall to the paths below unchanged.
        if let Some(spliced) = self.bytes_storage_splice(target, &value, root_ty) {
            return spliced;
        }
        // A single-byte store at a union position with no
        // displacement (a byte pointer cast from the union's
        // own pointer) splices into the union's storage
        // image rather than replacing the union value (see
        // `union_byte_base_write`).
        if let Some(spliced) =
            self.union_byte_base_write(frames, target, &value)
        {
            return spliced;
        }
        let grow = matches!(target, Resolved::Alloc { .. });
        let mut pending = Some(value);
        let crossed = self.union_crossing_write(
            frames,
            target,
            true,
            |temp, rest, func, place| {
                let value = pending
                    .take()
                    .expect("a crossing write applies the value once");
                // The declared type at the position `rest`
                // addresses, walked from the target root's
                // declared type through the projection prefix
                // the crossing consumed: the projected
                // assignment's byte-splice judgments need the
                // declared widths at the written position (a
                // displaced scalar write judged by the value's
                // own byte width alone splices into the wrong
                // scalar; see `assign_projected`).
                let rest_ty = self.crossing_rest_ty(target, func, rest);
                assign_projected(
                    temp,
                    rest,
                    value,
                    func,
                    place,
                    grow,
                    Some(self.program()),
                    rest_ty,
                )
            },
        );
        if let Some(done) = crossed {
            return done;
        }
        let value = pending
            .take()
            .expect("a declined crossing leaves the value unapplied");
        // A write whose projection crosses a stored pointer
        // (see `pointer_crossed_target`) denotes the pointee's
        // storage past the pointer, which the value-tree
        // navigation below cannot reach: it runs there instead.
        // The crossed target's own root evidence governs, so
        // the caller's root type does not carry over.
        if let Some(crossed) = self.pointer_crossed_target(frames, target) {
            return self.write_resolved_typed(frames, &crossed, value, None);
        }
        match target {
            Resolved::Value(base, projection) => {
                // A write at an element position of a
                // storage-less fat pointer (see
                // `storage_less_fat_elem`): the denoted
                // element is an elided-store slot no storage
                // backs, so the write updates nothing -- the
                // slot's readers supply the element type's
                // single value, exactly as the element
                // reading of such a pointer answers (see
                // `slice_elements_ref`). The in-place
                // collect's element transfer over a drained
                // zero-sized buffer is the standing case: it
                // writes each element back through the
                // source buffer's fat pointer, whose base is
                // the dangling address the buffer's
                // construction formed.
                if self.storage_less_fat_elem(frames, base, projection) {
                    return Ok(());
                }
                Err(InterpError::type_mismatch(
                    "assignment",
                    "mutable place",
                    "constant aggregate",
                ))
            }
            Resolved::Static { name, projection } => {
                if self.static_is_handle_held(name) {
                    let mut store = self.static_handles.borrow_mut();
                    let slot = store
                        .get_mut(name)
                        .ok_or_else(|| self.missing_static(name))?;
                    if projection.is_empty() {
                        *slot = value;
                        return Ok(());
                    }
                    let place_desc = format!("static {name}");
                    let root_ty = self.program().static_tys.get(name).cloned();
                    self.materialise_projected_string_root(
                        slot,
                        root_ty.as_ref(),
                        projection,
                    );
                    return assign_projected(
                        slot,
                        projection,
                        value,
                        "<static>",
                        &place_desc,
                        false,
                        Some(self.program()),
                        root_ty,
                    );
                }
                if projection.is_empty() {
                    self.store_static_value(name, value);
                    return Ok(());
                }
                let mut root = self.static_value(name)?;
                let place_desc = format!("static {name}");
                let root_ty = self.program().static_tys.get(name).cloned();
                self.materialise_projected_string_root(
                    &mut root,
                    root_ty.as_ref(),
                    projection,
                );
                assign_projected(
                    &mut root,
                    projection,
                    value,
                    "<static>",
                    &place_desc,
                    false,
                    Some(self.program()),
                    root_ty,
                )?;
                self.store_static_value(name, root);
                Ok(())
            }
            Resolved::Alloc { id, projection: raw_projection } => {
                // The caller's type denominates the block
                // only when the write addresses the block's
                // root or one whole element of it: a write
                // at a byte-denominated position inside the
                // block (a raw table's control byte, priced
                // as the byte it is) names that position's
                // type, and recording it as the block's type
                // would misprice every element access that
                // trusts the record -- the table block whose
                // record said `u8` for its bucket pairs is
                // the standing example. Element writes carry
                // their own denomination records in the
                // element write paths below.
                if let Some(t) = root_ty {
                    if self.alloc_ty(*id).is_none() {
                        let denominates = match raw_projection
                            .as_slice()
                        {
                            [] => true,
                            [RefProj::Index(_)] => self
                                .ty_size_full(t)
                                .is_some_and(|size| size > 1),
                            [RefProj::ByteOffset(d)] => {
                                *d >= 0
                                    && self
                                        .ty_size_full(t)
                                        .is_some_and(|size| {
                                            size > 1
                                                && (*d as u64)
                                                    % size
                                                    == 0
                                        })
                            }
                            // A field of the root aggregate
                            // through the block's slot step:
                            // the caller's type names the
                            // root aggregate the field
                            // belongs to (the counted
                            // allocations' constructors fill
                            // their inner aggregate field by
                            // field, exactly so, and no root
                            // write need ever reach the
                            // block), so it denominates the
                            // block as the root writes above
                            // do. The record claims the
                            // block IS an instance of the
                            // named aggregate, and the only
                            // aggregates that fill their
                            // block that way are the
                            // dynamically sized ones: the
                            // recorded DST descriptor for
                            // the name, its sized prefix
                            // fitting the block, is the
                            // evidence. A sized aggregate
                            // under the same write shape is
                            // a payload written into a
                            // wrapper's block (a `Vec`
                            // ptr-written into a fresh
                            // box), where the record would
                            // misprice the block for the
                            // demote seed and every walk
                            // that trusts it.
                            [RefProj::Index(0), RefProj::Field(_)]
                            | [RefProj::Field(0), RefProj::Field(_)] => {
                                match t {
                                    Ty::Adt(name) => {
                                        let size = self
                                            .alloc_entry(*id)
                                            .map(|info| info.size);
                                        self.program()
                                            .adt_dst_layouts
                                            .iter()
                                            .any(|(key, desc)| {
                                                (key == name
                                                    || key
                                                        .split('<')
                                                        .next()
                                                        .unwrap_or(
                                                            key.as_str(),
                                                        )
                                                        == name
                                                            .as_str())
                                                    && size
                                                        .is_some_and(
                                                            |size| {
                                                                desc.prefix_end
                                                                    <= size
                                                            },
                                                        )
                                            })
                                    }
                                    _ => false,
                                }
                            }
                            _ => false,
                        };
                        if denominates {
                            self.record_alloc_ty(*id, t.clone());
                        }
                    }
                }
                // Prepare the string position the write
                // enters, as the place-rooted write does
                // (see `materialise_alloc_string_position`):
                // a projected write into a nested string's
                // interior navigates the aggregate's fields,
                // and the abstract form has none.
                self.materialise_alloc_string_position(
                    frames, *id, raw_projection, false,
                );
                // A bare uninitialised value at an element
                // position of a memory-resident block is a
                // clearing of that element's bytes, not a
                // reason to invent a handle fiction for the
                // block: the guest memory tracks
                // initialisation itself, and a fiction
                // seeded here would shadow the block's real
                // memory content (its control region, its
                // bulk-copied elements) behind a hole. The
                // canonical writer is a table rehash copying
                // bucket pairs whose second slot is a hole.
                // Handle-held blocks keep the fiction write
                // below, which clears the held slot.
                if matches!(value, Value::Uninit)
                    && self.is_elem_block(*id)
                    && !self.alloc_is_handle_held(*id)
                {
                    let extent = self
                        .alloc_entry(*id)
                        .map(|info| info.size)
                        .unwrap_or(0);
                    let width = self
                        .alloc_ty(*id)
                        .and_then(|t| self.ty_size(&t))
                        .or_else(|| self.elem_block_width(*id));
                    let span: Option<(u64, u64)> =
                        match raw_projection.as_slice() {
                            [] => Some((0, extent)),
                            [RefProj::Index(k), ..] => width.map(
                                |w| (*k as u64 * w, w),
                            ),
                            [RefProj::ByteOffset(d), ..]
                                if *d >= 0 =>
                            {
                                let pos = *d as u64;
                                let size = width
                                    .unwrap_or(extent - pos);
                                Some((pos, size))
                            }
                            _ => None,
                        };
                    if let Some((pos, size)) = span {
                        if pos + size <= extent && size > 0 {
                            if let Some(addr) = self
                                .alloc_addrs
                                .borrow()
                                .get(id)
                                .copied()
                            {
                                self.memory
                                    .borrow_mut()
                                    .mark_uninit(addr + pos, size)?;
                                return Ok(());
                            }
                        }
                    }
                }
                // A flat byte fill at a byte-denominated
                // position (the intrinsic fill over a raw
                // block's control region is the canonical
                // shape): a tuple of one repeated byte-sized
                // scalar, or a single one, spanning to the
                // block's end is the bytes themselves,
                // written directly -- no type denominates
                // them, and the handle table must not shadow
                // a region the block's other accesses price
                // in bytes. The span-to-the-end condition is
                // what tells a fill from an aggregate
                // element whose fields coincide in value:
                // a fill region is the allocation's tail
                // (a control region, a fresh buffer's whole
                // extent), while an element write lands
                // inside a block that continues past it.
                // (A recorded element width of one byte
                // does not arbitrate: a raw table's bucket
                // array is zero-filled byte-wise before its
                // first element write, so the record only
                // proves byte traffic happened.)
                // Typed writes keep the paths below.
                if root_ty.is_none()
                    && !self.alloc_is_handle_held(*id)
                    && !self
                        .alloc_entry(*id)
                        .map(|info| info.flat_bytes)
                        .unwrap_or(false)
                {
                    let flat: Option<Vec<u8>> = match &value {
                        Value::Tuple(items) if !items.is_empty() => {
                            let mut bytes =
                                Vec::with_capacity(items.len());
                            let mut ok = true;
                            for item in items {
                                match Self::byte_sized_scalar(item) {
                                    Some(b) => bytes.push(b),
                                    None => {
                                        ok = false;
                                        break;
                                    }
                                }
                            }
                            // The fill shape only: one byte
                            // value repeated (the intrinsic
                            // fill writes `vec![fill; n]`). A
                            // tuple of differing byte-valued
                            // scalars is an aggregate element
                            // whose fields happen to be small
                            // (a hash table bucket), and pricing
                            // each field at one byte would
                            // write a prefix of the element and
                            // leave the rest uninitialised.
                            if ok
                                && bytes
                                    .iter()
                                    .all(|b| *b == bytes[0])
                            {
                                Some(bytes)
                            } else {
                                None
                            }
                        }
                        other => Self::byte_sized_scalar(other)
                            .map(|b| vec![b]),
                    };
                    if let Some(bytes) = flat {
                        let pos: Option<u64> = match raw_projection.as_slice() {
                            [] => Some(0),
                            [RefProj::ByteOffset(d)] if *d >= 0 => {
                                Some(*d as u64)
                            }
                            _ => None,
                        };
                        if let Some(pos) = pos {
                            let extent = self
                                .alloc_entry(*id)
                                .map(|info| info.size)
                                .unwrap_or(0);
                            if pos + bytes.len() as u64 == extent {
                                let addr = self
                                    .alloc_addrs
                                    .borrow()
                                    .get(id)
                                    .copied()
                                    .unwrap_or(0);
                                let mut mem = self.memory.borrow_mut();
                                return mem.write_bytes(addr + pos, &bytes);
                            }
                        }
                    }
                }
                // A handle-held element block's byte-priced
                // positions stay in its guest memory even
                // after a demote: a single byte (under any
                // one-field wrappers) at a byte-denominated
                // position is the byte the block's memory
                // readers consult -- the group loads over a
                // raw table's control region are the
                // canonical case -- so it is written there,
                // not into the handle fiction. The fiction's
                // slots at byte positions stay uninitialised
                // and keep deferring to the bytes on the read
                // side, so the two stores never disagree
                // about a byte position.
                if self.alloc_is_handle_held(*id) && self.is_elem_block(*id) {
                    if let Some(byte) = Self::byte_sized_scalar(&value) {
                        // Which positions are byte-priced in the
                        // block's own economy? A block that was
                        // demoted out of guest memory denominates
                        // its raw regions in bytes: every lone byte
                        // position is one (a raw table's control
                        // region is the canonical case), and its
                        // byte writes must land in memory because
                        // the vector loads read them back by
                        // address. A block born handle-held
                        // denominates its positions by its
                        // elements: only a position no element
                        // reading can reach -- an index whose
                        // element-priced position falls outside
                        // the block -- is a byte position there.
                        // A byte offset denominates itself in
                        // both. (A wide element whose value
                        // happens to fit in a byte -- a `usize`
                        // slot holding 1 -- is an element write
                        // on a born-held block, and only its
                        // first byte would land here.)
                        let demoted = self.alloc_was_demoted(*id);
                        let elem_width = self
                            .alloc_ty(*id)
                            .and_then(|t| {
                                self.ty_size_full(&t)
                                    .or_else(|| self.ty_size(&t))
                            })
                            .or_else(|| self.elem_block_width(*id));
                        // The element width the handle fiction
                        // itself denominates, when it is an
                        // element sequence covering the block's
                        // extent in wider-than-byte elements
                        // (an array a projected write seeded
                        // the fiction from): its in-fiction
                        // indices are element positions, not
                        // byte positions, whatever the value
                        // being written happens to fit in --
                        // a wide element holding a small
                        // number is an element write. (A raw
                        // table's fiction denominates its
                        // buckets the same way; its control
                        // region indices run past the fiction
                        // and stay byte positions.)
                        let fiction_elem: Option<(u64, u64)> = {
                            let extent = self
                                .alloc_entry(*id)
                                .map(|info| info.size)
                                .unwrap_or(0);
                            let store = self.alloc_handles.borrow();
                            match store.get(id) {
                                Some(Value::Tuple(items))
                                    if !items.is_empty()
                                        && extent > 0
                                        && extent
                                            % items.len() as u64
                                            == 0 =>
                                {
                                    let width =
                                        extent / items.len() as u64;
                                    if width > 1 {
                                        Some((items.len() as u64, width))
                                    } else {
                                        None
                                    }
                                }
                                _ => None,
                            }
                        };
                        let extent0 = self
                            .alloc_entry(*id)
                            .map(|info| info.size)
                            .unwrap_or(0);
                        let pos: Option<u64> = match raw_projection.as_slice() {
                            [] if demoted => match fiction_elem {
                                // The root position is the
                                // fiction's first element,
                                // denominated in its width.
                                Some(_) => None,
                                None => Some(0),
                            },
                            [RefProj::ByteOffset(d)] if *d >= 0 => {
                                Some(*d as u64)
                            }
                            [RefProj::Index(k)] if demoted => {
                                match fiction_elem {
                                    Some((len, _))
                                        if (*k as u64) < len =>
                                    {
                                        None
                                    }
                                    _ => Some(*k as u64),
                                }
                            }
                            [RefProj::Index(k)] => match elem_width {
                                Some(w)
                                    if w > 1
                                        && (*k as u64)
                                            .saturating_mul(w)
                                            >= extent0 =>
                                {
                                    Some(*k as u64)
                                }
                                _ => None,
                            },
                            _ => None,
                        };
                        // The route above is for positions
                        // the held value does not denominate:
                        // its slots there are uninitialised
                        // and defer to the memory bytes. A
                        // held value that is itself a byte
                        // sequence covering the position --
                        // the element block a string or
                        // vector materialisation fills with
                        // its bytes -- denominates the
                        // position as its own element: the
                        // block's element readers consult the
                        // held value, not the memory, so a
                        // memory-only write there is lost to
                        // them. Those writes decline this
                        // route and take the projected write
                        // below (the entry mirror keeps the
                        // memory image in step).
                        let held_covers = pos.is_some_and(|pos| {
                            self.held_fiction_covers_byte(*id, pos)
                        });
                        if let Some(pos) = pos.filter(|_| !held_covers) {
                            let extent = self
                                .alloc_entry(*id)
                                .map(|info| info.size)
                                .unwrap_or(0);
                            if pos < extent {
                                let addr = self
                                    .alloc_addrs
                                    .borrow()
                                    .get(id)
                                    .copied()
                                    .unwrap_or(0);
                                let mut mem = self.memory.borrow_mut();
                                return mem.write_bytes(addr + pos, &[byte]);
                            }
                        }
                    }
                }
                let projection = &self.elem_block_projection(*id, raw_projection);
                if self.alloc_is_handle_held(*id) {
                    let mut store = self.alloc_handles.borrow_mut();
                    let slot = store
                        .get_mut(id)
                        .ok_or_else(|| self.missing_alloc(*id))?;
                    return self.alloc_projected_write(
                        slot, *id, projection, value, root_ty,
                    );
                }
                if !self.alloc_addrs.borrow().contains_key(id) {
                    return Err(self.missing_alloc(*id));
                }
                // A raw block's base pointer denotes its first
                // element: a whole-root write of a non-tuple
                // value writes element 0, not the block as a
                // whole (the element write below applies it).
                // The same denomination judgement as the
                // handle-held path (see `alloc_projected_write`)
                // applies to a tuple value: type evidence
                // naming one element makes the tuple that
                // element, not the block's array value.
                let tuple_is_element = match root_ty {
                    Some(t) => {
                        !matches!(t, Ty::Array(..) | Ty::Slice(..))
                            && self
                                .alloc_ty(*id)
                                .map_or(true, |record| record == *t)
                    }
                    None => false,
                };
                let zero;
                let projection: &[RefProj] = if projection.is_empty()
                    && self.is_elem_block(*id)
                    && (!matches!(value, Value::Tuple(_)) || tuple_is_element)
                {
                    zero = [RefProj::Index(0)];
                    &zero
                } else {
                    projection
                };
                if projection.is_empty() {
                    // A whole-root write: the value becomes
                    // the allocation's content.
                    self.store_alloc_value(frames, *id, value);
                    return Ok(());
                }
                // Byte-priced positions: the mirror pricing's
                // codec store, then the element write.
                if let Some(done) = self.alloc_mirror_write(frames, target, &value)
                {
                    return done;
                }
                if let Some(done) = self.alloc_element_write(
                    frames,
                    *id,
                    raw_projection,
                    projection,
                    value.clone(),
                    root_ty,
                ) {
                    return done;
                }
                // No byte pricing judges the write: demote —
                // the projected assignment runs over the
                // loaded whole value, which then lives in the
                // handle table.
                // For a raw element block the type on record
                // denominates ONE element, so a whole value
                // loaded at that type is one element, not the
                // block: it must not seed the fiction. (A byte
                // image of the whole block is the only other
                // form `alloc_value` returns for such a block,
                // and it denominates the block exactly.)
                let whole = self.alloc_value(*id).filter(|_| {
                    if !self.is_elem_block(*id) {
                        return true;
                    }
                    let extent = self
                        .alloc_entry(*id)
                        .map(|info| info.size)
                        .unwrap_or(0);
                    match self.alloc_ty(*id) {
                        Some(t) => self
                            .ty_size_full(&t)
                            .is_some_and(|size| size >= extent),
                        None => true,
                    }
                });
                let mut base = match whole {
                    Some(value) => value,
                    None => {
                        // No whole value loads: seed the
                        // projected write from the type on
                        // record (or the write's own root
                        // type) with a lenient load, whose
                        // uninitialised leaves decode as the
                        // uninitialised value -- the fiction
                        // the projected write then patches.
                        // The block's byte-priced regions are
                        // not part of the fiction and keep
                        // being served from memory (see the
                        // read side's fallback). A fresh
                        // block with no type to load seeds
                        // from the uninitialised hole itself.
                        let seed_ty = root_ty
                            .cloned()
                            .filter(|t| {
                                // The write's root type denominates
                                // the position the projection ENDS at
                                // (the pointee past the pointer's own
                                // baked-in steps), not the block's
                                // root: it may seed the block's
                                // fiction only when the projection
                                // walks the type's own declared
                                // structure, so the value the
                                // projected write navigates is the
                                // root value the projection
                                // addresses. A projection the type
                                // cannot walk -- an index step over
                                // an ADT, the slot step of the
                                // block's storage form, which the
                                // pointee type does not carry --
                                // leaves the seed to the block's own
                                // record or the uninitialised hole
                                // the projected write grows along
                                // the projection.
                                projection.is_empty()
                                    || self
                                        .projection_storage_offset(
                                            t, projection,
                                        )
                                        .is_some()
                            })
                            .or_else(|| self.alloc_ty(*id));
                        let extent = self
                            .alloc_entry(*id)
                            .map(|info| info.size)
                            .unwrap_or(0);
                        let seed_ty = seed_ty.filter(|t| {
                            // A seed type denominating one
                            // element of a larger block loads
                            // that element alone; the fiction
                            // built on it would shadow the
                            // block's remaining elements with
                            // the element's own fields.
                            self.ty_size_full(t)
                                .is_some_and(|size| size >= extent)
                        });
                        let loaded = seed_ty.and_then(|t| {
                            let addr = self
                                .alloc_addrs
                                .borrow()
                                .get(id)
                                .copied()?;
                            self.codec_lenient
                            .load(&self.memory.borrow(), addr, &t)
                            .ok()
                            .or_else(|| Some(Self::type_hole(&t)))
                        });
                        match loaded {
                            Some(value) => value,
                            None => {
                                // A live allocation with no
                                // loadable seed: the projected
                                // write patches the
                                // uninitialised hole, and the
                                // positions the resulting
                                // fiction cannot serve keep
                                // reading from the block's
                                // bytes (the read side's
                                // fallback). Only an allocation
                                // the store no longer holds is
                                // missing.
                                if self.alloc_entry(*id).is_some() {
                                    Value::Uninit
                                } else {
                                    return Err(
                                        self.missing_alloc(*id)
                                    );
                                }
                            }
                        }
                    }
                };
                self.alloc_projected_write(
                    &mut base, *id, projection, value, root_ty,
                )?;
                // The fiction of a raw element block denominates
                // the block's elements, so its sequence runs to
                // the block's element count: a sequence that ends
                // at the patched element misjudges every position
                // past its end -- the byte-write route above
                // prices an index past the fiction as a byte
                // position of the demoted block (and a wide
                // element whose value fits in a byte, a handle
                // over a small token word, is then stored as that
                // one byte), and the projected read prices it as
                // past the written region, so the element written
                // there is lost and its later reads fall back to
                // the block's unwritten bytes. Pad the sequence
                // to the count with the uninitialised value, the
                // assembly the read side's whole-value load
                // already performs (see `elem_block_elements`).
                if self.is_elem_block(*id) {
                    if let Value::Tuple(items) = &mut base {
                        let extent = self
                            .alloc_entry(*id)
                            .map(|info| info.size)
                            .unwrap_or(0);
                        // The padding claims the fiction as the
                        // block's element store for the whole
                        // extent -- every position an element
                        // position, the unwritten ones
                        // uninitialised elements -- and the
                        // claim stands only where a type
                        // denominates the block's elements: the
                        // type on record for the block, or the
                        // demoting write's own type, with the
                        // fiction's items that type's values
                        // (the read side's own validation of a
                        // held tuple, in `elem_block_elements`).
                        // The element width an access recorded
                        // (`elem_block_width`) names how that
                        // access priced the block, not what its
                        // elements are: a block its other
                        // accesses denominate in bytes -- a
                        // header word ahead of a payload the
                        // byte routes serve out of guest memory,
                        // a thin box's allocation above all --
                        // keeps the positions past the fiction's
                        // end for the read side's memory
                        // fallback, and padding there would
                        // confiscate them for a store that does
                        // not hold them.
                        let elem_ty = self
                            .alloc_ty(*id)
                            .or_else(|| root_ty.cloned());
                        let count = elem_ty.as_ref().and_then(
                            |elem_ty| {
                                let width =
                                    self.ty_size_full(elem_ty)?;
                                if width == 0 || extent % width != 0 {
                                    return None;
                                }
                                let fits = items.iter().all(|item| {
                                    *item == Value::Uninit
                                        || value_fits_ty(item, elem_ty)
                                });
                                fits.then_some(
                                    (extent / width) as usize,
                                )
                            },
                        );
                        if let Some(count) = count {
                            while items.len() < count {
                                items.push(Value::Uninit);
                            }
                        }
                    }
                }
                self.alloc_handles.borrow_mut().insert(*id, base);
                // The block lived in memory until this
                // write: its byte-priced regions stay in
                // memory from here on (see the byte-write
                // branch above and `AllocEntry::demoted`).
                self.mark_alloc_demoted(*id);
                Ok(())
            }
            Resolved::Place {
                frame_pos,
                local,
                projection,
            } => {
                if projection.is_empty() {
                    // Direct local of the target frame: normalize
                    // against that frame's declared type.
                    let func = frames[*frame_pos].func.clone();
                    let program: &'a Program = self.program;
                    let target_body = program.get(&func).ok_or_else(|| {
                        InterpError::UnknownFunction { name: func.clone() }
                    })?;
                    if *local >= target_body.local_count() {
                        return Err(InterpError::UnknownLocal {
                            func: func.clone(),
                            local: *local,
                        });
                    }
                    let value =
                        self.normalize_for_ty(value, target_body.local_ty(Local(*local)))?;
                    let frame = &frames[*frame_pos];
                    self.store_local(frames, frame, *local, value)?;
                    return Ok(());
                }
                let func = frames[*frame_pos].func.clone();
                let root_ty = self
                    .program()
                    .get(&func)
                    .and_then(|body| {
                        body.local_ty(Local(*local)).map(|ty| {
                            self.byte_view_place_base_ty(body, *local, ty.clone())
                        })
                    });
                let place_desc = describe_resolved(*local, projection);
                let frame = &frames[*frame_pos];
                self.modify_local(frames, frame, *local, |slot| {
                    self.materialise_projected_string_root(
                        slot,
                        root_ty.as_ref(),
                        projection,
                    );
                    assign_projected(
                        slot,
                        projection,
                        value,
                        &func,
                        &place_desc,
                        false,
                        Some(self.program()),
                        root_ty,
                    )
                })
            }
        }
    }

    /// Mutate the value a resolved target denotes in place,
    /// running `f` on the stored slot. Callers must preserve the
    /// value's top-level form (an `Enum` stays the same `Enum`, a
    /// `Str` stays a `Str`): write normalization
    /// ([`Self::normalize_for_ty`]) is the identity for those
    /// forms, so skipping the read-modify-write round trip through
    /// [`Self::write_resolved`] — which clones every element of an
    /// aggregate on the way out and back in — is unobservable.
    pub(crate) fn modify_resolved<R>(
        &self,
        frames: &mut Vec<Frame>,
        target: &Resolved,
        f: impl FnOnce(&mut Value) -> InterpResult<R>,
    ) -> InterpResult<R> {
        // A modification crossing a union field boundary
        // composes with the held field's bytes (see
        // `union_crossing_write`); every other target takes
        // the paths below. A projection ending in a vector
        // length step is left to the length-slot pre-pass: the
        // length is not storage inside the field value the
        // crossing materialises.
        let grow = matches!(target, Resolved::Place { .. });
        let mut pending = Some(f);
        let crossed = self.union_crossing_write(
            frames,
            target,
            false,
            |temp, rest, func, place| {
                let f = pending
                    .take()
                    .expect("a crossing modification applies once");
                let slot = navigate_mut_grow(
                    temp,
                    rest,
                    func,
                    place,
                    grow,
                    Some(self.program()),
                    None,
                )?;
                f(slot)
            },
        );
        if let Some(done) = crossed {
            return done;
        }
        let f = pending
            .take()
            .expect("a declined crossing leaves the modification unapplied");
        // A modification whose projection crosses a stored
        // pointer denotes the pointee's storage past the
        // pointer (see `pointer_crossed_target`), which the
        // value-tree navigation below cannot reach: it runs
        // there instead.
        if let Some(crossed) = self.pointer_crossed_target(frames, target) {
            return self.modify_resolved(frames, &crossed, f);
        }
        // A read-modify-write through a vector length-slot
        // reference (see [`RefProj::VecLen`]): the slot is not
        // storage inside the vector value, so the modification
        // runs on the declared length as a detached value and
        // the result is stored back through the whole-value
        // write, which applies the `Vec::set_len` storage
        // change to the vector itself.
        let len_head = match target {
            Resolved::Place {
                frame_pos,
                local,
                projection,
            } if projection.last() == Some(&RefProj::VecLen) => {
                Some(Resolved::Place {
                    frame_pos: *frame_pos,
                    local: *local,
                    projection: projection[..projection.len() - 1].to_vec(),
                })
            }
            Resolved::Static { name, projection }
                if projection.last() == Some(&RefProj::VecLen) =>
            {
                Some(Resolved::Static {
                    name: name.clone(),
                    projection: projection[..projection.len() - 1].to_vec(),
                })
            }
            Resolved::Alloc { id, projection }
                if projection.last() == Some(&RefProj::VecLen) =>
            {
                Some(Resolved::Alloc {
                    id: *id,
                    projection: projection[..projection.len() - 1].to_vec(),
                })
            }
            _ => None,
        };
        if let Some(head) = len_head {
            // Navigate to the vector value itself and update its
            // declared length where it lives: `Vec::extend_with`'s
            // fill loop increments the length once per element
            // through `SetLenOnDrop::increment_len`, so reading
            // and writing back a clone of the whole vector per
            // update (the generic whole-value route) would make
            // growth quadratic in the element count. The update
            // itself runs on the length as a detached value, then
            // [`assign_vec_len`] applies it to the navigated slot.
            macro_rules! len_slot_update {
                ($slot:expr, $desc:expr) => {{
                    let slot = $slot;
                    let len = vec_value_len(slot).ok_or_else(|| {
                        InterpError::type_mismatch(
                            "vector length slot read-modify-write",
                            "vector value",
                            slot.kind_name(),
                        )
                    })?;
                    let mut current = Value::Uint(len);
                    let result = f(&mut current)?;
                    assign_vec_len(slot, current, $desc)?;
                    return Ok(result);
                }};
            }
            match &head {
                Resolved::Place {
                    frame_pos,
                    local,
                    projection,
                } => {
                    let func = frames[*frame_pos].func.clone();
                    let place_desc = describe_resolved(*local, projection);
                    let frame = &frames[*frame_pos];
                    let mut root = self.load_local(frame, *local)?;
                    let slot = navigate_mut(&mut root, projection, &func, &place_desc)?;
                    let len = vec_value_len(slot).ok_or_else(|| {
                        InterpError::type_mismatch(
                            "vector length slot read-modify-write",
                            "vector value",
                            slot.kind_name(),
                        )
                    })?;
                    let mut current = Value::Uint(len);
                    let result = f(&mut current)?;
                    assign_vec_len(slot, current, &place_desc)?;
                    self.store_local(frames, frame, *local, root)?;
                    return Ok(result);
                }
                Resolved::Static { name, projection } => {
                    let place_desc = format!("static {name}");
                    if self.static_is_handle_held(name) {
                        let mut store = self.static_handles.borrow_mut();
                        let slot = store
                            .get_mut(name)
                            .ok_or_else(|| self.missing_static(name))?;
                        let slot =
                            navigate_mut(slot, projection, "<static>", &place_desc)?;
                        len_slot_update!(slot, &place_desc);
                    }
                    let mut root = self.static_value(name)?;
                    let slot =
                        navigate_mut(&mut root, projection, "<static>", &place_desc)?;
                    let len = vec_value_len(slot).ok_or_else(|| {
                        InterpError::type_mismatch(
                            "vector length slot read-modify-write",
                            "vector value",
                            slot.kind_name(),
                        )
                    })?;
                    let mut current = Value::Uint(len);
                    let result = f(&mut current)?;
                    assign_vec_len(slot, current, &place_desc)?;
                    self.store_static_value(name, root);
                    return Ok(result);
                }
                Resolved::Alloc { id, projection } => {
                    if self.alloc_is_handle_held(*id) {
                        let mut store = self.alloc_handles.borrow_mut();
                        let slot = store
                            .get_mut(id)
                            .ok_or_else(|| self.missing_alloc(*id))?;
                        let place_desc = format!("allocation #{id}");
                        let slot = navigate_mut(
                            slot,
                            projection,
                            "<allocation>",
                            &place_desc,
                        )?;
                        len_slot_update!(slot, &place_desc);
                    }
                    // A memory-backed allocation's vector: the
                    // length update runs over the loaded root
                    // value and stores back (the generic
                    // whole-value route the in-place update
                    // exists to avoid for the element storage —
                    // the vector value itself is the small
                    // aggregate, never the elements).
                    let mut root = self
                        .alloc_value(*id)
                        .ok_or_else(|| self.missing_alloc(*id))?;
                    let place_desc = format!("allocation #{id}");
                    let result = {
                        let slot = navigate_mut(
                            &mut root,
                            projection,
                            "<allocation>",
                            &place_desc,
                        )?;
                        let len = vec_value_len(slot).ok_or_else(|| {
                            InterpError::type_mismatch(
                                "vector length slot read-modify-write",
                                "vector value",
                                slot.kind_name(),
                            )
                        })?;
                        let mut current = Value::Uint(len);
                        let result = f(&mut current)?;
                        assign_vec_len(slot, current, &place_desc)?;
                        result
                    };
                    self.store_alloc_value(frames, *id, root);
                    return Ok(result);
                }
                Resolved::Value(..) => {
                    unreachable!("length-slot heads are never constant aggregates")
                }
            }
        }
        match target {
            Resolved::Value(..) => Err(InterpError::type_mismatch(
                "assignment",
                "mutable place",
                "constant aggregate",
            )),
            Resolved::Static { name, projection } => {
                let place_desc = format!("static {name}");
                if self.static_is_handle_held(name) {
                    let mut store = self.static_handles.borrow_mut();
                    let slot = store
                        .get_mut(name)
                        .ok_or_else(|| self.missing_static(name))?;
                    let slot = navigate_mut(slot, projection, "<static>", &place_desc)?;
                    return f(slot);
                }
                let mut root = self.static_value(name)?;
                let slot = navigate_mut(&mut root, projection, "<static>", &place_desc)?;
                let result = f(slot)?;
                self.store_static_value(name, root);
                Ok(result)
            }
            Resolved::Alloc { id, projection } => {
                // Prepare the string position the
                // modification enters (see
                // `materialise_alloc_string_position`): a
                // length-slot update over a nested string's
                // vector judges the slot it navigates to,
                // and the abstract form is no vector value.
                self.materialise_alloc_string_position(
                    frames, *id, projection, false,
                );
                let root_ty = self.alloc_ty(*id);
                let root_ty = match root_ty {
                    Some(element_ty) if self.is_elem_block(*id) => {
                        Some(Ty::Slice(Box::new(element_ty)))
                    }
                    other => other,
                };
                let place_desc = format!("allocation #{id}");
                if self.alloc_is_handle_held(*id) {
                    let mut store = self.alloc_handles.borrow_mut();
                    let slot = store
                        .get_mut(id)
                        .ok_or_else(|| self.missing_alloc(*id))?;
                    grow_tuples_along(
                        slot,
                        projection,
                        Some(self.program()),
                        root_ty,
                    );
                    let slot =
                        navigate_mut(slot, projection, "<allocation>", &place_desc)?;
                    return f(slot);
                }
                let mut root = self
                    .alloc_value(*id)
                    .ok_or_else(|| self.missing_alloc(*id))?;
                grow_tuples_along(
                    &mut root,
                    projection,
                    Some(self.program()),
                    root_ty,
                );
                let result = {
                    let slot = navigate_mut(
                        &mut root,
                        projection,
                        "<allocation>",
                        &place_desc,
                    )?;
                    f(slot)?
                };
                self.store_alloc_value(frames, *id, root);
                Ok(result)
            }
            Resolved::Place {
                frame_pos,
                local,
                projection,
            } => {
                let func = frames[*frame_pos].func.clone();
                let root_ty = self
                    .program()
                    .get(&func)
                    .and_then(|body| {
                        body.local_ty(Local(*local)).map(|ty| {
                            self.byte_view_place_base_ty(body, *local, ty.clone())
                        })
                    });
                let place_desc = describe_resolved(*local, projection);
                let frame = &frames[*frame_pos];
                self.modify_local(frames, frame, *local, |slot| {
                    let slot = navigate_mut_grow(
                        slot,
                        projection,
                        &func,
                        &place_desc,
                        false,
                        Some(self.program()),
                        root_ty,
                    )?;
                    f(slot)
                })
            }
        }
    }

    /// Read element `index` of the aggregate a resolved target
    /// denotes (the element access `copy_nonoverlapping` performs).
    pub(crate) fn read_resolved_at(
        &self,
        frames: &[Frame],
        target: &Resolved,
        index: usize,
    ) -> InterpResult<Value> {
        match target {
            Resolved::Place {
                frame_pos,
                local,
                projection,
            } => {
                let mut projection = projection.clone();
                projection.push(RefProj::Index(index));
                self.read_resolved(
                    frames,
                    &Resolved::Place {
                        frame_pos: *frame_pos,
                        local: *local,
                        projection,
                    },
                )
            }
            Resolved::Static { name, projection } => {
                let mut projection = projection.clone();
                projection.push(RefProj::Index(index));
                self.read_resolved(
                    frames,
                    &Resolved::Static {
                        name: name.clone(),
                        projection,
                    },
                )
            }
            Resolved::Alloc { id, projection } => {
                let mut projection = projection.clone();
                projection.push(RefProj::Index(index));
                self.read_resolved(
                    frames,
                    &Resolved::Alloc {
                        id: *id,
                        projection,
                    },
                )
            }
            Resolved::Value(base, projection) => {
                let mut projection = projection.clone();
                projection.push(RefProj::Index(index));
                project_value(base.clone(), &projection, "<constant>", "copy_nonoverlapping source")
            }
        }
    }

    /// Write element `index` of the aggregate a resolved target
    /// denotes. Writing through a constant aggregate is the error
    /// `write_resolved` already produces for it.
    pub(crate) fn write_resolved_at(
        &self,
        frames: &mut Vec<Frame>,
        target: &Resolved,
        index: usize,
        value: Value,
    ) -> InterpResult<()> {
        match target {
            Resolved::Place {
                frame_pos,
                local,
                projection,
            } => {
                let mut projection = projection.clone();
                projection.push(RefProj::Index(index));
                self.write_resolved(
                    frames,
                    &Resolved::Place {
                        frame_pos: *frame_pos,
                        local: *local,
                        projection,
                    },
                    value,
                )
            }
            Resolved::Static { name, projection } => {
                let mut projection = projection.clone();
                projection.push(RefProj::Index(index));
                self.write_resolved(
                    frames,
                    &Resolved::Static {
                        name: name.clone(),
                        projection,
                    },
                    value,
                )
            }
            Resolved::Alloc { id, projection } => {
                let mut projection = projection.clone();
                projection.push(RefProj::Index(index));
                self.write_resolved(
                    frames,
                    &Resolved::Alloc {
                        id: *id,
                        projection,
                    },
                    value,
                )
            }
            Resolved::Value(..) => self.write_resolved(frames, target, value),
        }
    }

    /// Read element `index` of the sequence a bulk-memory
    /// operation (copy / fill / compare) starting at `target`
    /// reads. Such an operation's pointer denotes the sequence's
    /// first element, which two target shapes express: an
    /// aggregate (an array place, a fat pointer's base), whose
    /// elements the plain indexed access
    /// ([`Self::read_resolved_at`]) walks, or a single element —
    /// a trailing index projection, the shape an array-to-element
    /// pointer cast produces — whose siblings continue the
    /// sequence, so the index adds to the trailing one. Which
    /// shape a target is follows from the value it denotes: an
    /// aggregate value (a nested array's row included) takes the
    /// plain access; anything else is one element of the sequence.
    /// A single element can also be denoted through a whole-value
    /// entry path (a wrapper's field -- a `ManuallyDrop` payload,
    /// a swap temporary's `MaybeUninit` field): the typed access
    /// recognises that shape by the value's fit for the element
    /// type (see `seq_target_denotes_single`).
    /// Whether `target` denotes a single element of a typed
    /// sequence access: the value at the target fits the element
    /// type as it stands, while the component the plain indexed
    /// access would take as element 0 does not -- the target is
    /// an element position entered through a whole-value entry
    /// path (a wrapper's field), and the indexed access would
    /// fragment the element into its first component (a box
    /// element read through its `ManuallyDrop` field came back
    /// as the bare pointer, and the slot the copy stored it
    /// into no longer held a box any consumer recognises). A
    /// genuine sequence base fails the test on one side or the
    /// other: its element 0 fits the type, or its whole value
    /// is not one element.
    fn seq_target_denotes_single(
        &self,
        frames: &[Frame],
        target: &Resolved,
        elem: &Ty,
    ) -> bool {
        let Ok(whole) = self.read_resolved(frames, target) else {
            return false;
        };
        if !value_fits_ty(&whole, elem) {
            return false;
        }
        match self.read_resolved_at(frames, target, 0) {
            Ok(component) => !value_fits_ty(&component, elem),
            Err(_) => false,
        }
    }

    pub(crate) fn read_seq_at(
        &self,
        frames: &[Frame],
        target: &Resolved,
        index: usize,
    ) -> InterpResult<Value> {
        self.read_seq_at_with_elem(frames, target, index, None)
    }

    /// Whether a sequence access's composed target is the
    /// byte-denominated composition `seq_element_target`
    /// makes for a bare element step over an element block
    /// whose element width differs from the access's element
    /// size: the original target is the block at its base
    /// or a lone element index, the composition is the
    /// same block at the position's byte displacement.
    /// Only that shape is priced by
    /// [`Self::seq_byte_denom_read`] and
    /// [`Self::seq_byte_denom_write`]; every other
    /// composition keeps the plain paths.
    fn seq_byte_denom_shape(
        &self,
        original: &Resolved,
        composed: &Resolved,
    ) -> bool {
        let (
            Resolved::Alloc {
                id: orig_id,
                projection: orig_proj,
            },
            Resolved::Alloc {
                id,
                projection: proj,
            },
        ) = (original, composed)
        else {
            return false;
        };
        orig_id == id
            && self.is_elem_block(*id)
            && (orig_proj.is_empty()
                || matches!(orig_proj.as_slice(), [RefProj::Index(_)]))
            && matches!(proj.as_slice(), [RefProj::ByteOffset(_)])
    }

    /// The reading of a sequence element at a
    /// byte-denominated composition (see
    /// [`Self::seq_byte_denom_shape`]): the block's stored
    /// elements price the position first (see
    /// [`Self::seq_byte_denom_storage_read`]), and the
    /// byte view prices what they do not judge -- a byte
    /// element as the single byte at the position, a wider
    /// scalar element composed from the position's bytes.
    /// An aggregate element has no reading here and the
    /// plain typed read keeps it. `None` when the
    /// composition is not the byte-denominated shape or
    /// neither pricing judges the block.
    fn seq_byte_denom_read(
        &self,
        frames: &[Frame],
        original: &Resolved,
        composed: &Resolved,
        elem: Option<&Ty>,
    ) -> Option<InterpResult<Value>> {
        if !self.seq_byte_denom_shape(original, composed) {
            return None;
        }
        let ty = elem?;
        if let Some(stored) =
            self.seq_byte_denom_storage_read(composed, ty)
        {
            return Some(stored);
        }
        match self.ty_size_full(ty) {
            Some(1) => self.byte_view_read(frames, composed, 0, true),
            Some(_) => {
                let shape = scalar_shape_of_ty(ty)?;
                self.byte_view_compose(frames, composed, &shape)
            }
            None => None,
        }
    }

    /// The element evidence of a byte-denominated
    /// composition (see [`Self::seq_byte_denom_read`]): the
    /// block's id, the position, its stored elements, and
    /// the shape its elements flatten through. Only a
    /// scalar element block is priced from its elements:
    /// a pointer element's bytes are its address, whose
    /// reconstruction would lose the pointer's identity,
    /// and an aggregate element has no single flattening.
    /// The element type is the allocation record's own
    /// (an array or slice record's element, any other
    /// record itself) and must agree with the block's
    /// element width on record.
    fn seq_byte_denom_storage(
        &self,
        composed: &Resolved,
    ) -> Option<(u64, usize, usize, Vec<Value>, ScalarShape)> {
        let Resolved::Alloc { id, projection } = composed else {
            return None;
        };
        let [RefProj::ByteOffset(at)] = projection.as_slice()
        else {
            return None;
        };
        let at = usize::try_from(*at).ok()?;
        let width =
            usize::try_from(self.elem_block_elem_size(*id)?).ok()?;
        if width == 0 {
            return None;
        }
        let elem_ty = match self.alloc_ty(*id)? {
            Ty::Array(elem, _) | Ty::Slice(elem) => *elem,
            ty => ty,
        };
        if self.ty_size_full(&elem_ty) != Some(width as u64) {
            return None;
        }
        let shape = scalar_shape_of_ty(&elem_ty)?;
        if !matches!(
            shape,
            ScalarShape::Int { .. }
                | ScalarShape::Float { .. }
                | ScalarShape::Bool
                | ScalarShape::Char
        ) {
            return None;
        }
        let value = self.alloc_value(*id)?;
        let Value::Tuple(items) = value else {
            return None;
        };
        Some((*id, at, width, items, shape))
    }

    /// The reading of a byte-denominated sequence element
    /// from the block's stored elements (see
    /// [`Self::seq_byte_denom_storage`]): the access's
    /// bytes are the elements' flattened images at the
    /// position, constructed through the access's own
    /// shape. The byte view prices the same position from
    /// the block's recorded layout instead, which a
    /// modelled buffer outgrows in place -- its birth
    /// layout stands while its element list grows -- so
    /// the view's storage can end before the block's own
    /// elements do, and its per-slot width can disagree
    /// with theirs. `None` when the position is outside
    /// the elements' span or an element does not flatten:
    /// the byte view or the plain paths then keep their
    /// verdicts.
    fn seq_byte_denom_storage_read(
        &self,
        composed: &Resolved,
        ty: &Ty,
    ) -> Option<InterpResult<Value>> {
        let (_, at, width, items, shape) =
            self.seq_byte_denom_storage(composed)?;
        let size = usize::try_from(self.ty_size_full(ty)?).ok()?;
        if size == 0 || at.checked_add(size)? > items.len() * width {
            return None;
        }
        let access_shape = scalar_shape_of_ty(ty)?;
        let mut bits: u128 = 0;
        for j in 0..size {
            let pos = at + j;
            let image =
                self.flatten_scalar(&items[pos / width], &shape).ok()?;
            let byte = (image >> (8 * (pos % width))) & 0xFF;
            bits |= byte << (8 * j);
        }
        Some(self.construct_scalar(bits, &access_shape))
    }

    /// The write matching
    /// [`Self::seq_byte_denom_storage_read`]: the value's
    /// byte image is spliced into the elements' flattened
    /// images at the position, the elements are
    /// reconstructed through their shape, and the composed
    /// element list is stored back whole, as the byte
    /// view's own stores store their composed base.
    fn seq_byte_denom_storage_write(
        &self,
        frames: &mut Vec<Frame>,
        composed: &Resolved,
        value: &Value,
        ty: &Ty,
    ) -> Option<InterpResult<()>> {
        let (id, at, width, mut items, shape) =
            self.seq_byte_denom_storage(composed)?;
        let size = usize::try_from(self.ty_size_full(ty)?).ok()?;
        if size == 0 || at.checked_add(size)? > items.len() * width {
            return None;
        }
        let access_shape = scalar_shape_of_ty(ty)?;
        let bits = self.flatten_scalar(value, &access_shape).ok()?;
        for j in 0..size {
            let pos = at + j;
            let slot = pos / width;
            let image =
                self.flatten_scalar(&items[slot], &shape).ok()?;
            let byte = (bits >> (8 * j)) & 0xFF;
            let spliced = (image & !(0xFFu128 << (8 * (pos % width))))
                | (byte << (8 * (pos % width)));
            items[slot] = self.construct_scalar(spliced, &shape).ok()?;
        }
        Some(self.write_resolved(
            frames,
            &Resolved::Alloc {
                id,
                projection: Vec::new(),
            },
            Value::Tuple(items),
        ))
    }

    /// The byte-view write matching
    /// [`Self::seq_byte_denom_read`]: a byte element is
    /// the single byte at the position, a scalar element
    /// stores through its shape, and an aggregate element
    /// splices its byte image at the position. `None`
    /// when the composition is not the byte-denominated
    /// shape or the view does not judge the block.
    fn seq_byte_denom_write(
        &self,
        frames: &mut Vec<Frame>,
        original: &Resolved,
        composed: &Resolved,
        value: &Value,
        elem: Option<&Ty>,
    ) -> Option<InterpResult<()>> {
        if !self.seq_byte_denom_shape(original, composed) {
            return None;
        }
        let ty = elem?;
        if let Some(stored) = self.seq_byte_denom_storage_write(
            frames, composed, value, ty,
        ) {
            return Some(stored);
        }
        match self.ty_size_full(ty) {
            Some(1) => {
                self.byte_view_write(frames, composed, 0, value, true)
            }
            Some(_) => {
                let shape = scalar_shape_of_ty(ty)?;
                match shape {
                    ScalarShape::Array(..) => self
                        .byte_view_displaced_store(
                            frames, composed, value, ty,
                        ),
                    _ => self.byte_view_shaped_store(
                        frames, composed, value, &shape,
                    ),
                }
            }
            None => None,
        }
    }

    /// [`Self::read_seq_at`] with the sequence's element type,
    /// when the caller knows it (a bulk copy's declared pointee
    /// type): a string element's stored value is the string
    /// data itself, which the untyped access cannot tell from
    /// the string's own byte storage.
    pub(crate) fn read_seq_at_with_elem(
        &self,
        frames: &[Frame],
        target: &Resolved,
        index: usize,
        elem: Option<&Ty>,
    ) -> InterpResult<Value> {
        // The recording `shaped_store` keeps, for a bulk
        // access that knows its element type (see there).
        // The access denominates the block by the whole
        // element type, not only by its width: the type is
        // the same evidence in stronger form, and a block
        // left memory-resident by typed accesses (its
        // handle fiction flushed element by element) is
        // otherwise left with a width and no type, which
        // the block's untyped whole-sequence readers (a
        // modelled clone's element extraction) cannot
        // price -- they fall to the base position's first
        // element and distribute its fields as the
        // sequence. First writer wins, as for the width;
        // the type stands only when it prices at the
        // width on record (a caller's narrower unit -- a
        // shaped access's lane -- is not the block's
        // element type, and recording it would misprice
        // every later access).
        if let (Resolved::Alloc { id, .. }, Some(ty)) = (target, elem) {
            if self.is_elem_block(*id) {
                if let Some(size) = self.ty_size(ty) {
                    let width_ok = size > 1
                        && match self.elem_block_width(*id) {
                            Some(w) => w == size,
                            None => true,
                        };
                    self.record_elem_block_width(*id, size);
                    if width_ok && self.alloc_ty(*id).is_none() {
                        self.record_alloc_ty(*id, ty.clone());
                    }
                }
            }
        }
        let orig_target = target;
        match self.seq_element_target(frames, target, index, elem)? {
            Some(target) => {
                // A byte-denominated composition over an
                // element block (see `seq_element_target`):
                // the byte pricing (see
                // `seq_byte_denom_read`) prices the position
                // over the block's flat storage, where the
                // plain typed read below would fold the
                // displacement back into an element index.
                if let Some(view) = self.seq_byte_denom_read(
                    frames, orig_target, &target, elem,
                ) {
                    return view;
                }
                // The read is typed by the element type, as
                // `read_bulk_base` types the base read: a
                // byte-displaced element position over an
                // allocation's storage is priced by the
                // caller's type evidence (the codec load at
                // the displacement), and the untyped read
                // denominates the same position as a single
                // byte of the storage -- a wider element
                // read back as its own first byte (a raw
                // table's bulk bucket copy taking every
                // bucket after the first for a byte of the
                // first bucket it passed).
                let value =
                    self.read_resolved_typed(frames, &target, elem)?;
                // An element read under a declared scalar
                // element type over storage holding a fieldless
                // enum value answers with the discriminant, as
                // a typed place read does (see
                // `read_resolved_typed`): a bulk copy of bytes
                // out of an enum array (the escape-formatting
                // slice copied into a writer's buffer) must move
                // the bytes the elements denote, not the enum
                // values themselves, or the destination holds
                // ADT values where its own readers expect bytes.
                if let Some(ty) = elem {
                    if let Value::Enum { variant, fields } = &value {
                        if fields.is_empty()
                            && matches!(
                                ty,
                                Ty::Uint(_) | Ty::Int(_) | Ty::Bool
                            )
                        {
                            if let Some(converted) = self
                                .fieldless_enum_scalar(
                                    frames,
                                    &target,
                                    *variant,
                                    ty,
                                )
                            {
                                return Ok(converted);
                            }
                        }
                    }
                }
                Ok(value)
            }
            None => {
                if let Some(scalar) = self.seq_scalar(frames, target)? {
                    return Ok(Value::Uint(scalar_byte(&scalar, index)? as u128));
                }
                // A byte-displaced aggregate target: the byte
                // view of the base value's storage owns the
                // read (the indexed access below cannot address
                // a byte inside an element or a field). The
                // view's position denominates in bytes, so it
                // judges only a byte-wide access: a wider
                // element's index is an element position, not
                // a byte position, and the element's own judges
                // below own that read.
                if elem.is_some_and(|ty| self.ty_size(ty) == Some(1)) {
                    if let Some(view) =
                        self.byte_view_read(frames, target, index as i128, true)
                    {
                        return view;
                    }
                }
                // A target denoting a single element (see
                // `seq_target_denotes_single`): element 0 is
                // the value at the target itself, whole.
                if index == 0 {
                    if let Some(ty) = elem {
                        if self.seq_target_denotes_single(frames, target, ty) {
                            return self.read_resolved(frames, target);
                        }
                    }
                }
                self.read_resolved_at(frames, target, index)
            }
        }
    }

    /// Write element `index` of the sequence a bulk-memory
    /// operation starting at `target` writes (see
    /// [`Self::read_seq_at`]).
    pub(crate) fn write_seq_at(
        &self,
        frames: &mut Vec<Frame>,
        target: &Resolved,
        index: usize,
        value: Value,
    ) -> InterpResult<()> {
        self.write_seq_at_with_elem(frames, target, index, value, None)
    }

    /// [`Self::write_seq_at`] with the sequence's element type
    /// (see [`Self::read_seq_at_with_elem`]).
    pub(crate) fn write_seq_at_with_elem(
        &self,
        frames: &mut Vec<Frame>,
        target: &Resolved,
        index: usize,
        value: Value,
        elem: Option<&Ty>,
    ) -> InterpResult<()> {
        // The recording `read_seq_at_with_elem` keeps, on
        // the write side (see there).
        if let (Resolved::Alloc { id, .. }, Some(ty)) = (target, elem) {
            if self.is_elem_block(*id) {
                if let Some(size) = self.ty_size(ty) {
                    self.record_elem_block_width(*id, size);
                }
            }
        }
        let orig_target = target;
        match self.seq_element_target(frames, target, index, elem)? {
            Some(target) => {
                // A byte-denominated composition over an
                // element block (see the read side): the
                // byte pricing (see
                // `seq_byte_denom_write`) owns the write,
                // where the plain write below would fold
                // the displacement back into an element
                // index.
                if let Some(view) = self.seq_byte_denom_write(
                    frames, orig_target, &target, &value, elem,
                ) {
                    view
                } else {
                    self.write_resolved(frames, &target, value)
                }
            }
            None => {
                if let Some(scalar) = self.seq_scalar(frames, target)? {
                    let byte = match &value {
                        Value::Uint(v) if *v <= 0xFF => *v as u8,
                        Value::Int(v) if (-128..=255).contains(v) => *v as u8,
                        _ => {
                            return self.write_resolved_at(frames, target, index, value);
                        }
                    };
                    let patched = scalar_with_byte(&scalar, index, byte)?;
                    return self.write_resolved(frames, target, patched);
                }
                // A byte-displaced aggregate target: the byte
                // view of the base value's storage owns the
                // write (see `read_seq_at`).
                if let Some(view) =
                    self.byte_view_write(frames, target, index as i128, &value, true)
                {
                    return view;
                }
                // A target denoting a single element (see
                // `seq_target_denotes_single`): element 0 is
                // the position itself, so the value replaces
                // it whole rather than landing in its first
                // component.
                if index == 0 {
                    if let Some(ty) = elem {
                        if self.seq_target_denotes_single(frames, target, ty) {
                            return self.write_resolved(frames, target, value);
                        }
                    }
                }
                self.write_resolved_at(frames, target, index, value)
            }
        }
    }
}

impl<'a> Interpreter<'a> {
/// A read through a dereference whose place is declared an
/// array of exactly `n` elements, over storage holding a
/// longer element sequence: the pointer the place was read
/// through named the whole allocation (a fat pointer cast to
/// an array pointer drops the fat metadata at the cast, and
/// a sub-slice's `as_ptr` names the allocation it was carved
/// from), so the stored sequence is the allocation's, not
/// the array's. The declared array is its first `n`
/// elements. Any other read is returned unchanged.
fn truncate_to_declared_array(
    value: Value,
    place: &Place,
    place_ty: Option<&Ty>,
) -> Value {
    let Some(Ty::Array(_, n)) = place_ty else {
        return value;
    };
    // A projection that already applies a subslice window
    // holds its window from the projector: the declared
    // length of such a place can be the pattern tail's
    // degenerate length rather than the window's, and the
    // read value must stand as projected.
    if !place
        .projection
        .iter()
        .any(|step| matches!(step, ProjectionElem::Deref))
        || place
            .projection
            .iter()
            .any(|step| matches!(step, ProjectionElem::Subslice { .. }))
    {
        return value;
    }
    let n = usize::try_from(*n).unwrap_or(usize::MAX);
    match value {
        Value::Tuple(mut items) if items.len() > n => {
            items.truncate(n);
            Value::Tuple(items)
        }
        Value::Bytes(mut bytes) if bytes.len() > n => {
            bytes.truncate(n);
            Value::Bytes(bytes)
        }
        other => other,
    }
}

    pub(crate) fn read_place(
        &self,
        frames: &[Frame],
        body: &Body,
        place: &Place,
    ) -> InterpResult<Value> {
        let target = self.resolve_place(frames, body, place)?;
        // The place's declared type, when the local's declared
        // type alone determines it: it judges the byte view
        // below and the read's uninitialized outcome (a
        // `MaybeUninit` place's uninitialized content is its
        // ordinary value; see `read_resolved_typed`).
        let place_ty = self.place_result_ty(body, place);
        // A direct deref of a byte pointer (the place's own type
        // is one byte wide) into a byte-displaced target: the
        // byte view of the base value's storage owns the read.
        if let Some(ty) = &place_ty {
            if matches!(
                ty,
                Ty::Uint(UintTy::U8) | Ty::Int(IntTy::I8) | Ty::Bool
            ) {
                if let Some(view) = self.byte_view_read(frames, &target, 0, false) {
                    return view;
                }
            }
        }
        // A windowed element read whose declared type is
        // wider than the window's byte denomination (a
        // reinterpreted slice's element over a byte buffer,
        // above all): the byte view below prices the
        // position in the window's own denomination and
        // answers with the single byte there, where the
        // owned typed read constructs the element from the
        // window's bytes at the declared width (see
        // `typed_window_element`). The owned read goes
        // first for the shape; its verdict stands only
        // when it is not the scalar the byte pricing would
        // have given (an aggregate place never holds one),
        // and every other outcome keeps the paths below.
        if let Some(t) = &place_ty {
            if matches!(t, Ty::Adt(_) | Ty::Array(..) | Ty::Tuple(_))
                && self.ty_size_full(t).is_some_and(|size| size > 1)
            {
                let projection = match &target {
                    Resolved::Place { projection, .. }
                    | Resolved::Static { projection, .. }
                    | Resolved::Alloc { projection, .. }
                    | Resolved::Value(_, projection) => projection,
                };
                if projection
                    .iter()
                    .any(|step| matches!(step, RefProj::Subslice { .. }))
                {
                    if let Ok(value) = self.read_resolved_typed(
                        frames,
                        &target,
                        Some(t),
                    ) {
                        if !matches!(
                            value,
                            Value::Uint(_)
                                | Value::Int(_)
                                | Value::Float(_)
                                | Value::Bool(_)
                        ) {
                            return Ok(Self::truncate_to_declared_array(
                                value,
                                place,
                                place_ty.as_ref(),
                            ));
                        }
                    }
                }
            }
        }
        // A read through a foreign view (a reference transmuted
        // to a different ADT over the same storage): the byte
        // view owns it when it can judge it (see
        // `Interpreter::foreign_read`).
        if let Some(read) = self.foreign_read(frames, body, place, &target) {
            return read.map(|value| {
                Self::truncate_to_declared_array(value, place, place_ty.as_ref())
            });
        }
        // An aggregate (array) read through a byte-displaced
        // target (the load side of the displaced store above):
        // the byte view composes the value from the base
        // storage's bytes at the displaced position. The same
        // composition owns an array read at an indexed
        // position over a byte-denominated value base, whose
        // position steps denominate in the base's bytes (see
        // `byte_view_indexed_array_load`). A target the byte
        // view cannot judge falls through to the ordinary
        // path.
        if let Some(ty) = &place_ty {
            if matches!(ty, Ty::Array(..)) {
                let projection = match &target {
                    Resolved::Place { projection, .. }
                    | Resolved::Static { projection, .. }
                    | Resolved::Alloc { projection, .. }
                    | Resolved::Value(_, projection) => projection,
                };
                let displaced = projection
                    .iter()
                    .any(|s| matches!(s, RefProj::ByteOffset(d) if *d != 0));
                if displaced {
                    if let Some(view) =
                        self.byte_view_displaced_load(frames, &target, ty)
                    {
                        return view;
                    }
                }
                if let Some(view) =
                    self.byte_view_indexed_array_load(&target, ty)
                {
                    return view;
                }
            }
        }
        // An array-typed read at the base of a modelled
        // vector's storage (see
        // `array_value_at_vec_storage`): the storage position
        // the target denotes is the vector's element sequence
        // itself, whose array the declared type names.
        if let Some(Ty::Array(elem, n)) = &place_ty {
            if let Some(value) =
                self.array_value_at_vec_storage(frames, &target, elem, *n)
            {
                return Ok(value);
            }
        }
        // An array-typed read over an element-entry target
        // (see `array_span_over_entry`): the span of elements
        // the entry denotes, where the borrowing read below
        // returns the entered element alone.
        if let Some(array_ty @ Ty::Array(..)) = &place_ty {
            if let Some(value) =
                self.array_span_over_entry(frames, &target, array_ty)
            {
                return value;
            }
        }
        // Read through the borrowing form: a projected read lends
        // the denoted value out of the frame's storage, so only
        // the projected part is cloned into the owned result,
        // where the owned read cloned the whole base aggregate
        // (every element of a vector, for a single indexed read).
        // Results and errors are identical (see
        // `read_resolved_ref`).
        Ok(Self::truncate_to_declared_array(
            self.read_resolved_ref_typed(frames, &target, place_ty.as_ref())?
                .into_owned(),
            place,
            place_ty.as_ref(),
        ))
    }

    /// An array-typed read at the base of a modelled
    /// vector's storage: the value a `Vec` place holds is its
    /// element list (a sparse element list, or the aggregate
    /// whose fields are the elements -- see
    /// `vec_place_array_ty`), and a raw pointer formed over
    /// the vector (`Vec::as_ptr` and its kin) resolves to the
    /// vector's own place, with no projection or with the
    /// single element step the buffer pointer's denomination
    /// carries (the pointer names element 0, the step every
    /// element access through it consumes). A read of the
    /// whole array the pointer was cast to -- the
    /// `ptr::read` at the heart of
    /// `<[T; N] as TryFrom<Vec<T>>>::try_from`, above all --
    /// denotes the element sequence the position starts, not
    /// the stored form the ordinary walk answers with (the
    /// element-fields aggregate itself, or its first element
    /// under the carried step), so the read is the sequence's
    /// first `n` elements in array form. The judgement is
    /// the storage's own: the target's root type must be a
    /// `Vec` (the position is a vector's buffer, not another
    /// aggregate's base), the position must be the
    /// sequence's start, the stored form must be a sequence
    /// form holding at least `n` elements, and every one of
    /// the first `n` must fit the declared element type.
    /// The sparse form's stored elements past its length are
    /// the buffer's contents the length no longer claims --
    /// exactly what the native read reads after the
    /// `set_len(0)` the conversion performs -- so the stored
    /// list, not the length, is the sequence judged. Any
    /// other shape keeps the ordinary read, as before.
    fn array_value_at_vec_storage(
        &self,
        frames: &[Frame],
        target: &Resolved,
        elem: &Ty,
        n: u64,
    ) -> Option<Value> {
        let (root_ty, projection): (Ty, &[RefProj]) = match target {
            Resolved::Place {
                frame_pos,
                local,
                projection,
            } => {
                let frame = frames.get(*frame_pos)?;
                let ty = self
                    .program()
                    .get(&frame.func)
                    .and_then(|body| body.local_ty(Local(*local)))
                    .cloned()?;
                (ty, projection)
            }
            Resolved::Static { name, projection } => {
                (self.static_ty(name)?, projection)
            }
            _ => return None,
        };
        if !is_vec_adt_ty(&root_ty) {
            return None;
        }
        // The position must be the sequence's start: no
        // steps at all, or the buffer pointer's own element
        // step alone.
        if !(projection.is_empty()
            || matches!(projection, [RefProj::Index(0)]))
        {
            return None;
        }
        let root = match target {
            Resolved::Place {
                frame_pos, local, ..
            } => self.local_value_opt(frames.get(*frame_pos)?, *local)?,
            Resolved::Static { name, .. } => self.static_value(name).ok()?,
            _ => return None,
        };
        let count = usize::try_from(n).ok()?;
        let items: Vec<Value> = match &root {
            Value::SparseVec { elems, .. } => {
                if elems.len() < count {
                    return None;
                }
                elems[..count].to_vec()
            }
            Value::Enum { variant: 0, fields } => {
                // The aggregate-prefixed form is not the
                // element list: its first fields are the
                // vector's own bookkeeping (the `RawVec`
                // record, then the length), a form the
                // builtin writers maintain and read
                // themselves (see `vec_modelled_to_real_form`).
                let aggregate_prefixed = fields.len() >= 2
                    && matches!(&fields[1], Value::Uint(_))
                    && matches!(
                        &fields[0],
                        Value::Enum {
                            fields: buf_fields,
                            ..
                        } if buf_fields.len() == 2
                            && matches!(
                                &buf_fields[0],
                                Value::Enum {
                                    fields: inner_fields,
                                    ..
                                } if inner_fields.len() == 3
                            )
                    );
                if aggregate_prefixed || fields.len() < count {
                    return None;
                }
                fields[..count].to_vec()
            }
            Value::Tuple(items) => {
                if items.len() < count {
                    return None;
                }
                items[..count].to_vec()
            }
            Value::Repeated { len, .. } => {
                if *len < u128::from(n) {
                    return None;
                }
                (0..count)
                    .map(|i| root.repeated_at(i as u128))
                    .collect::<Option<Vec<_>>>()?
            }
            _ => return None,
        };
        if items.iter().all(|v| value_fits_ty(v, elem)) {
            Some(Value::Tuple(items))
        } else {
            None
        }
    }

    pub(crate) fn write_place(
        &self,
        frames: &mut Vec<Frame>,
        body: &Body,
        place: &Place,
        value: Value,
    ) -> InterpResult<()> {
        if let Some(written) = self.write_vec_len_slot(frames, body, place, &value) {
            return written;
        }
        if let Some(written) = self.write_vec_buf_slot(frames, body, place, &value) {
            return written;
        }
        let target = self.resolve_place_mode(frames, body, place, false)?;
        let place_ty = self.place_result_ty(body, place);
        // A direct deref of a byte pointer (see `read_place`):
        // the byte view of the base value's storage owns the
        // write.
        if let Some(ty) = &place_ty {
            if matches!(
                ty,
                Ty::Uint(UintTy::U8) | Ty::Int(IntTy::I8) | Ty::Bool
            ) {
                if let Some(view) = self.byte_view_write(frames, &target, 0, &value, false)
                {
                    return view;
                }
            }
        }
        // A write through a foreign view (a reference
        // transmuted to a different ADT over the same storage):
        // the byte view owns it when it can judge it (see
        // `Interpreter::foreign_write`).
        if let Some(written) =
            self.foreign_write(frames, body, place, &target, &value)
        {
            return written;
        }
        // A scalar write through a byte-displaced target (a
        // wider pointer cast from a byte pointer, or a pointer
        // displaced by a whole element from an element's
        // base): the position is a byte position in the base
        // value's storage and the write covers the pointee's
        // declared width, which the shaped store's byte-view
        // path splices at that position. Judging the write by
        // the value's own byte width instead (the projected
        // assignment's byte splice) writes only the low byte
        // when the value happens to fit in one, leaving the
        // rest of the pointee's width stale. A target the byte
        // view cannot judge falls through to the ordinary
        // path inside the shaped store, unchanged.
        if let Some(ty) = &place_ty {
            if let Some(shape) = scalar_shape_of_ty(ty) {
                let projection = match &target {
                    Resolved::Place { projection, .. }
                    | Resolved::Static { projection, .. }
                    | Resolved::Alloc { projection, .. }
                    | Resolved::Value(_, projection) => projection,
                };
                let displaced = projection
                    .iter()
                    .any(|s| matches!(s, RefProj::ByteOffset(d) if *d != 0));
                let elem_block = matches!(&target, Resolved::Alloc { id, .. }
                    if self.is_elem_block(*id));
                if displaced && !elem_block {
                    // A `MaybeUninit` chunk at a displaced
                    // position is the byte view's displaced
                    // store, not the shaped store: the chunk
                    // is an aggregate byte image (the generic
                    // swap bodies' exchange unit), and the
                    // shaped store's structural fallback
                    // cannot price a byte displacement inside
                    // an aggregate value. The displaced store
                    // declining keeps the shaped store.
                    if matches!(ty, Ty::Adt(name)
                        if name == "std::mem::MaybeUninit"
                            || name.starts_with("std::mem::MaybeUninit<"))
                    {
                        let instanced = projection
                            .iter()
                            .find_map(|step| match step {
                                RefProj::View(Ty::Adt(name)) if name
                                    .starts_with(
                                        "std::mem::MaybeUninit<",
                                    ) =>
                                {
                                    Some(Ty::Adt(name.clone()))
                                }
                                _ => None,
                            })
                            .unwrap_or_else(|| ty.clone());
                        if let Some(view) = self.byte_view_displaced_store(
                            frames, &target, &value, &instanced,
                        ) {
                            return view;
                        }
                    }
                    let root_ty = self.resolved_root_ty(body, place);
                    return self.shaped_store(
                        frames,
                        &target,
                        value,
                        &shape,
                        root_ty.as_ref(),
                    );
                }
            }
        }
        // An aggregate (array) write through a byte-displaced
        // target (a reference transmuted to an array type at a
        // byte offset inside differently typed storage): the
        // position crosses the base storage's element
        // boundaries, so no structural projection denotes it,
        // but the byte view splices the value's byte image at
        // the displaced position (see
        // `byte_view_displaced_store`). A target the byte view
        // cannot judge falls through to the ordinary path.
        if let Some(ty) = &place_ty {
            // A `MaybeUninit` chunk type denominates the
            // same displaced byte storage an array type
            // does: the generic swap bodies spell their
            // chunks as `MaybeUninit<[u8; N]>`, and a chunk
            // write at a byte displacement inside an
            // aggregate value (a wider struct exchanged
            // chunk by chunk) is the byte view's judgement
            // exactly as an array write there is. The
            // declared type names the union bare; the
            // instanced spelling rides the target's view
            // steps.
            let view_ty: Option<Ty> = if matches!(ty, Ty::Array(..)) {
                Some(ty.clone())
            } else if matches!(ty, Ty::Adt(name)
                if name == "std::mem::MaybeUninit"
                    || name.starts_with("std::mem::MaybeUninit<"))
            {
                let projection = match &target {
                    Resolved::Place { projection, .. }
                    | Resolved::Static { projection, .. }
                    | Resolved::Alloc { projection, .. }
                    | Resolved::Value(_, projection) => projection,
                };
                projection
                    .iter()
                    .find_map(|step| match step {
                        RefProj::View(Ty::Adt(name)) if name
                            .starts_with("std::mem::MaybeUninit<") =>
                        {
                            Some(Ty::Adt(name.clone()))
                        }
                        _ => None,
                    })
                    .or_else(|| Some(ty.clone()))
            } else {
                None
            };
            if let Some(ty) = &view_ty {
                let projection = match &target {
                    Resolved::Place { projection, .. }
                    | Resolved::Static { projection, .. }
                    | Resolved::Alloc { projection, .. }
                    | Resolved::Value(_, projection) => projection,
                };
                let displaced = projection
                    .iter()
                    .any(|s| matches!(s, RefProj::ByteOffset(d) if *d != 0));
                let elem_block = matches!(&target, Resolved::Alloc { id, .. }
                    if self.is_elem_block(*id));
                if displaced && !elem_block {
                    if let Some(view) = self.byte_view_displaced_store(
                        frames, &target, &value, ty,
                    ) {
                        return view;
                    }
                }
            }
        }
        // A write of a zero-sized value through a dereference
        // that denoted no storage (see
        // `storage_less_zst_deref`) stores nothing: the value
        // has no scalar content, and every later read of the
        // pointee fabricates the same single value.
        if matches!(target, Resolved::Value(..))
            && !value_tree_has_scalar(&value)
            && place
                .projection
                .iter()
                .any(|step| matches!(step, ProjectionElem::Deref))
        {
            return Ok(());
        }
        // An element-position write over a raw element
        // block denominates the block's elements in the
        // written place's declared type, as a shaped
        // access's shape does (see `shaped_store`): the
        // accesses that later reach the position carrying
        // no type of their own (a raw-pointer element
        // write's own successors included) price it by
        // that denomination. Only an element position
        // denominates: a field inside the element is the
        // field's width, not the element's.
        if let (Resolved::Alloc { id, projection }, Some(ty)) =
            (&target, &place_ty)
        {
            if self.is_elem_block(*id)
                && matches!(
                    projection.as_slice(),
                    [RefProj::Index(_)]
                )
            {
                if let Some(size) = self.ty_size_full(ty) {
                    if size > 0 {
                        self.record_elem_block_width(*id, size);
                        if size > 1 && self.alloc_ty(*id).is_none() {
                            self.record_alloc_ty(*id, ty.clone());
                        }
                    }
                }
            }
        }
        let root_ty = self.resolved_root_ty(body, place);
        self.write_resolved_typed(frames, &target, value, root_ty.as_ref())
    }

    /// A write to a `Vec`'s buffer bookkeeping slots through a
    /// wrapper reference (see `vec_buf_chain_reentry`): the
    /// shape a collected `RawVecInner` body takes when it
    /// stores the regrown buffer pointer and capacity
    /// (`grow_amortized`'s `(*self).0 = ...; (*self).1 = ...`,
    /// and the same stores one `RawVec` field step further
    /// out). Neither slot is storage in the element-list value.
    /// The buffer pointer is derived from the vector place
    /// itself, so storing it changes nothing: the elements do
    /// not move when the allocation is regrown — the fresh
    /// allocation the allocator produced is simply not where
    /// the model keeps them, and every later pointer read is
    /// answered from the place again. The capacity is the
    /// extent of the element storage, so storing it applies
    /// that extent to the vector value: slots past the length
    /// are the spare capacity the next append overwrites, and
    /// a shrink drops the spare slots past the new extent (the
    /// declared length itself is never cut by a capacity
    /// store). `None` when the place is not such a slot (or
    /// the stored capacity is past the model's materialisation
    /// limit, mirroring the allocation model's own limit in
    /// `Builtin::RustAlloc`).
    pub(crate) fn write_vec_buf_slot(
        &self,
        frames: &mut Vec<Frame>,
        body: &Body,
        place: &Place,
        value: &Value,
    ) -> Option<InterpResult<()>> {
        let local_ty = body.local_ty(place.local)?;
        let Ty::Ref(pointee) = local_ty else {
            return None;
        };
        let depth = buf_chain_depth(pointee)?;
        let proj = &place.projection;
        if proj.first() != Some(&ProjectionElem::Deref) {
            return None;
        }
        let mut steps: &[ProjectionElem] = &proj[1..];
        if depth == 1 {
            // A `RawVec` reference: the inner field step comes
            // first, and the slots are the inner's own fields.
            match steps.first() {
                Some(ProjectionElem::Field(0)) => steps = &steps[1..],
                _ => return None,
            }
        } else if depth != 2 {
            return None;
        }
        enum Slot {
            Cap,
            Ptr,
        }
        let slot = match steps {
            [ProjectionElem::Field(1)]
            | [ProjectionElem::Field(1), ProjectionElem::Field(0)] => Slot::Cap,
            [ProjectionElem::Field(0)]
            | [ProjectionElem::Field(0), ProjectionElem::Field(0)]
            | [
                ProjectionElem::Field(0),
                ProjectionElem::Field(0),
                ProjectionElem::Field(0),
            ] => Slot::Ptr,
            _ => return None,
        };
        let frame = frames.last()?;
        let ref_value = self.local_value_opt(frame, place.local.0)?;
        let (base, _) = match self.vec_buf_chain_reentry(frames, &ref_value, Some(pointee)) {
            Ok(Some(pair)) => pair,
            Ok(None) => return None,
            Err(e) => return Some(Err(e)),
        };
        // A vector in its real aggregate form holds the
        // buffer bookkeeping in the `RawVec` fields
        // themselves: the store lands on the field the chain
        // steps name, and the element-list translation below
        // does not apply.
        if let Ok(held) = self.read_resolved(frames, &base) {
            if crate::builtins::vec_real_aggregate_parts(&held).is_some() {
                let steps = steps.to_vec();
                let value = value.clone();
                return Some(self.modify_resolved(frames, &base, move |slot| {
                    if aggregate_buf_slot_write(slot, &steps, &value) {
                        Ok(())
                    } else {
                        Err(InterpError::type_mismatch(
                            "Vec buffer slot write",
                            "real aggregate vector value",
                            slot.kind_name(),
                        ))
                    }
                }));
            }
        }
        match slot {
            Slot::Ptr => Some(Ok(())),
            Slot::Cap => {
                let new_cap = cap_value_count(value)?;
                if new_cap > (1 << 28) {
                    return None;
                }
                Some(self.modify_resolved(frames, &base, |slot| {
                    let (mut elems, len) =
                        match std::mem::replace(slot, Value::Uninit) {
                            Value::Enum { fields, .. } => {
                                let len = fields.len();
                                (fields, len)
                            }
                            Value::SparseVec { elems, len, .. } => (
                                elems,
                                usize::try_from(len).unwrap_or(usize::MAX),
                            ),
                            other => {
                                return Err(InterpError::type_mismatch(
                                    "Vec capacity slot write",
                                    "vector value",
                                    other.kind_name(),
                                ));
                            }
                        };
                    // The write declares the vector's new
                    // storage extent: the sparse form accounts
                    // it as its capacity (see `Value::SparseVec`)
                    // instead of materialising the slots, and
                    // stored elements past the new extent are
                    // gone with the storage they sat in.
                    let stored = new_cap.max(len);
                    if elems.len() > stored {
                        elems.truncate(stored);
                    }
                    *slot = crate::builtins::vec_with_len(
                        elems,
                        len,
                        &Value::Uninit,
                        stored as u128,
                    );
                    Ok(())
                }))
            }
        }
    }

    /// A write to a `Vec`'s length slot, when `place` denotes
    /// one (see `vec_len_slot_base`): the shape an inlined
    /// `Vec::len` mutation takes (e.g. `pop`'s `self.len -= 1`,
    /// or a shaped store of the length in `dedup_by`). The slot
    /// is not storage in the element-list value, so the write
    /// applies the `Vec::set_len` storage change (see
    /// `crate::builtins::vec_with_len`) to the vector place
    /// itself: the declared length changes and the stored
    /// elements stay — the tail past the new length is spare
    /// capacity a later append overwrites, and a reader through
    /// the buffer pointer (the `pop` body reading the element
    /// it just un-declared) still reaches it. `None` when the
    /// place is not a length slot (or the value is not an
    /// integer length).
    pub(crate) fn write_vec_len_slot(
        &self,
        frames: &mut Vec<Frame>,
        body: &Body,
        place: &Place,
        value: &Value,
    ) -> Option<InterpResult<()>> {
        let base = vec_len_slot_base(self.program(), body, place)?;
        let new_len = match value {
            Value::Uint(n) => usize::try_from(*n).ok()?,
            Value::Int(n) if *n >= 0 => usize::try_from(*n).ok()?,
            _ => return None,
        };
        let target = match self.resolve_place(frames, body, &base) {
            Ok(target) => target,
            Err(e) => return Some(Err(e)),
        };
        let uninit_elem = vec_elem_tag(self.program(), body, &base)
            .map(|tag| crate::builtins::uninit_elem_value_for_tag(&tag))
            .unwrap_or(Value::Uninit);
        Some(self.modify_resolved(frames, &target, |slot| {
            // A vector in its real aggregate form (`[RawVec,
            // len]`, the shape a converted body builds with an
            // aggregate assignment) holds the length in the
            // slot itself: the store lands on that field, and
            // the elements (which live behind the buffer
            // pointer) are untouched. The element-list form
            // takes the `vec_with_len` translation below.
            if let Some((buf, _)) = crate::builtins::vec_real_aggregate_parts(slot) {
                *slot = Value::Enum {
                    variant: 0,
                    fields: vec![buf, Value::Uint(new_len as u128)],
                };
                return Ok(());
            }
            // The length change keeps the storage the value
            // already accounts (see `vec_with_len`): a shrink
            // (a `pop` decrement) must not collapse the
            // capacity onto the new length.
            let prev_cap = crate::builtins::vec_stored_len(slot).unwrap_or(0);
            let elems = match std::mem::replace(slot, Value::Uninit) {
                Value::Enum { fields, .. } => fields,
                Value::SparseVec { elems, .. } => elems,
                other => {
                    return Err(InterpError::type_mismatch(
                        "Vec length slot write",
                        "vector value",
                        other.kind_name(),
                    ));
                }
            };
            *slot = crate::builtins::vec_with_len(elems, new_len, &uninit_elem, prev_cap);
            Ok(())
        }))
    }
}

/// Human-readable form of a resolved place, for error messages.
pub(crate) fn describe_resolved(local: usize, projection: &[RefProj]) -> String {
    use std::fmt::Write as _;
    let mut out = format!("_{local}");
    for proj in projection {
        match proj {
            RefProj::Field(i) => {
                let _ = write!(out, ".{i}");
            }
            RefProj::UnionField { idx, .. } => {
                let _ = write!(out, ".{idx}");
            }
            RefProj::Index(i) => {
                let _ = write!(out, "[{i}]");
            }
            RefProj::Downcast(v) => {
                let _ = write!(out, " as variant {v}");
            }
            RefProj::Subslice { offset, len } => {
                let _ = write!(out, "[{offset}..{}]", offset + len);
            }
            RefProj::ByteOffset(d) => {
                let _ = write!(out, " +byte {d}");
            }
            RefProj::VecLen => {
                let _ = write!(out, ".len");
            }
            RefProj::View(ty) => {
                let _ = write!(out, " as view {ty:?}");
            }
        }
    }
    out
}

#[cfg(test)]
mod write_bound_tests {
    use super::*;

    /// A projected write whose index step sits at the
    /// materialisation bound must produce the navigation's
    /// interpreter error, not resize the allocation's storage
    /// first: the growth pre-pass runs ahead of the bounded
    /// navigation, and at the extreme index its size
    /// computation overflows the host's arithmetic.
    #[test]
    fn alloc_write_at_materialisation_bound_errors() {
        let program = Program::default();
        let interp = Interpreter::new(&program);
        let id = interp.alloc_insert(Value::Enum {
            variant: 0,
            fields: vec![Value::Tuple(vec![Value::Int(1), Value::Int(2)])],
        });
        let mut frames: Vec<Frame> = Vec::new();
        let target = Resolved::Alloc {
            id,
            projection: vec![RefProj::Field(0), RefProj::Index(usize::MAX)],
        };
        let result = interp.write_resolved(&mut frames, &target, Value::Int(7));
        assert!(result.is_err(), "write at the bound must error");
        // The storage is untouched by the rejected write.
        assert_eq!(
            interp.alloc_value(id),
            Some(Value::Enum {
                variant: 0,
                fields: vec![Value::Tuple(vec![Value::Int(1), Value::Int(2)])],
            })
        );
    }
}

#[cfg(test)]
mod alloc_root_value_tests {
    use super::*;

    /// A slice-rooted allocation keeps its value when its
    /// root type is recorded: the codec can store a slice's
    /// elements but can never load the value back (its
    /// length lives only in the fat pointer that names it),
    /// so promotion into the bytes must not drop the handle
    /// entry -- a promoted slice read back as nothing, and
    /// every later dereference answered "freed allocation".
    #[test]
    /// A pair written at a byte offset into an element
    /// block (the raw hash table's bucket write) reads back
    /// through a field step at the same offset, with the
    /// leaf type supplied or with no type evidence: the
    /// element type on record denominates the aggregate.
    /// Regression: the denomination priced the position
    /// with the shallow size walk, which declines
    /// multi-field tuples, and the read fell back to a
    /// single byte that could not take the field step.
    #[test]
    fn byteoffset_pair_write_reads_back_through_field() {
        let program = Program::default();
        let interp = Interpreter::new(&program);
        let id = interp.alloc_insert_sized(84, 8, false).expect("alloc");
        let pair_ty = Ty::Tuple(vec![
            Ty::Uint(UintTy::Usize),
            Ty::Uint(UintTy::Usize),
        ]);
        // ByteOffset write of a pair at byte 48, as the raw
        // table's typed bucket write arrives.
        let target = Resolved::Alloc {
            id,
            projection: vec![RefProj::ByteOffset(48)],
        };
        let mut frames: Vec<Frame> = Vec::new();
        interp
            .write_resolved_typed(
                &mut frames,
                &target,
                Value::Tuple(vec![Value::Uint(4), Value::Uint(40)]),
                Some(&pair_ty),
            )
            .expect("byteoffset pair write");
        // Read back [ByteOffset(48), Field(1)] with the leaf
        // type supplied, as the sum closure's read arrives.
        let read_target = Resolved::Alloc {
            id,
            projection: vec![RefProj::ByteOffset(48), RefProj::Field(1)],
        };
        let got = interp.read_resolved_typed(
            &frames,
            &read_target,
            Some(&Ty::Uint(UintTy::Usize)),
        );
        assert_eq!(got.expect("byteoffset field read"), Value::Uint(40));
        // And with no type evidence.
        let got = interp.read_resolved_typed(&frames, &read_target, None);
        assert_eq!(got.expect("byteoffset field read untyped"), Value::Uint(40));
    }

    #[test]
    fn slice_rooted_alloc_keeps_its_value() {
        let program = Program::default();
        let interp = Interpreter::new(&program);
        let elements = Value::Tuple(vec![
            Value::Int(1),
            Value::Int(2),
            Value::Int(3),
        ]);
        let id = interp.alloc_insert(elements.clone());
        interp.record_alloc_ty(
            id,
            Ty::Slice(Box::new(Ty::Int(IntTy::I32))),
        );
        assert_eq!(interp.alloc_value(id), Some(elements));
    }

    /// The same for a str root: the bytes are storable, the
    /// value is not loadable, so it stays handle-held.
    #[test]
    fn str_rooted_alloc_keeps_its_value() {
        let program = Program::default();
        let interp = Interpreter::new(&program);
        let id = interp.alloc_insert(Value::Str("hello".to_string()));
        interp.record_alloc_ty(id, Ty::Str);
        assert_eq!(
            interp.alloc_value(id),
            Some(Value::Str("hello".to_string()))
        );
    }
}

#[cfg(test)]
mod bytes_storage_splice_tests {
    use super::*;

    /// A scalar write through a pointer at the base of a
    /// flat byte storage splices the byte in: the storage
    /// keeps its form and its other bytes (the whole-value
    /// replacement this fixes made the allocation hold the
    /// scalar itself, after which every displaced access to
    /// the string failed).
    #[test]
    fn bare_byte_write_splices_into_bytes_alloc() {
        let program = Program::default();
        let interp = Interpreter::new(&program);
        let id = interp.alloc_insert(Value::Bytes(b"hello".to_vec()));
        let mut frames: Vec<Frame> = Vec::new();
        let target = Resolved::Alloc {
            id,
            projection: vec![],
        };
        interp
            .write_resolved(&mut frames, &target, Value::Int(90))
            .unwrap();
        assert_eq!(interp.alloc_value(id), Some(Value::Bytes(b"Zello".to_vec())));
        // The spliced storage still answers its element
        // reads, the read side's flat denomination.
        let at1 = Resolved::Alloc {
            id,
            projection: vec![RefProj::Index(1)],
        };
        assert_eq!(
            interp.read_resolved(&frames, &at1).unwrap(),
            Value::Uint(101)
        );
        // A typed byte write (the caller's pointee evidence
        // names i8) splices the same way.
        let ty = Ty::Int(crate::ir::IntTy::I8);
        interp
            .write_resolved_typed(&mut frames, &target, Value::Int(65), Some(&ty))
            .unwrap();
        assert_eq!(interp.alloc_value(id), Some(Value::Bytes(b"Aello".to_vec())));
    }

    /// A byte write displaced into the storage (a write
    /// through `p.add(1)`) splices at the displacement
    /// instead of failing the projection.
    #[test]
    fn displaced_byte_write_splices_into_bytes_alloc() {
        let program = Program::default();
        let interp = Interpreter::new(&program);
        let id = interp.alloc_insert(Value::Bytes(b"hello".to_vec()));
        let mut frames: Vec<Frame> = Vec::new();
        let target = Resolved::Alloc {
            id,
            projection: vec![RefProj::ByteOffset(1)],
        };
        interp
            .write_resolved(&mut frames, &target, Value::Int(65))
            .unwrap();
        assert_eq!(interp.alloc_value(id), Some(Value::Bytes(b"hAllo".to_vec())));
    }

    /// An indexed byte write (the sequential-write shape a
    /// bulk byte fill takes) splices at the index.
    #[test]
    fn indexed_byte_write_splices_into_bytes_alloc() {
        let program = Program::default();
        let interp = Interpreter::new(&program);
        let id = interp.alloc_insert(Value::Bytes(b"hello".to_vec()));
        let mut frames: Vec<Frame> = Vec::new();
        let target = Resolved::Alloc {
            id,
            projection: vec![RefProj::Index(2)],
        };
        interp
            .write_resolved(&mut frames, &target, Value::Int(65))
            .unwrap();
        assert_eq!(interp.alloc_value(id), Some(Value::Bytes(b"heAlo".to_vec())));
    }

    /// A wider scalar write at the base splices its whole
    /// declared width, little-endian, not just its low byte
    /// and not the whole storage.
    #[test]
    fn wider_scalar_write_splices_at_the_declared_width() {
        let program = Program::default();
        let interp = Interpreter::new(&program);
        let id = interp.alloc_insert(Value::Bytes(b"hello".to_vec()));
        let mut frames: Vec<Frame> = Vec::new();
        let target = Resolved::Alloc {
            id,
            projection: vec![],
        };
        let ty = Ty::Uint(crate::ir::UintTy::U16);
        interp
            .write_resolved_typed(&mut frames, &target, Value::Uint(0x1234), Some(&ty))
            .unwrap();
        assert_eq!(
            interp.alloc_value(id),
            Some(Value::Bytes(vec![0x34, 0x12, b'l', b'l', b'o']))
        );
    }

    /// A write whose width lands past the storage's end
    /// declines the splice: the ordinary path keeps the
    /// projection error it gives today, and the storage is
    /// untouched.
    #[test]
    fn out_of_range_byte_write_keeps_the_projection_error() {
        let program = Program::default();
        let interp = Interpreter::new(&program);
        let id = interp.alloc_insert(Value::Bytes(b"hello".to_vec()));
        let mut frames: Vec<Frame> = Vec::new();
        let target = Resolved::Alloc {
            id,
            projection: vec![RefProj::ByteOffset(5)],
        };
        let result = interp.write_resolved(&mut frames, &target, Value::Int(65));
        assert!(result.is_err(), "out-of-range write must error: {result:?}");
        assert_eq!(interp.alloc_value(id), Some(Value::Bytes(b"hello".to_vec())));
    }

    /// A whole-value write to the storage (a fresh byte
    /// string, an aggregate) still replaces it: only scalar
    /// writes denominate as bytes of the storage.
    #[test]
    fn whole_value_write_to_bytes_alloc_still_replaces() {
        let program = Program::default();
        let interp = Interpreter::new(&program);
        let id = interp.alloc_insert(Value::Bytes(b"hello".to_vec()));
        let mut frames: Vec<Frame> = Vec::new();
        let target = Resolved::Alloc {
            id,
            projection: vec![],
        };
        interp
            .write_resolved(&mut frames, &target, Value::Bytes(b"world!".to_vec()))
            .unwrap();
        assert_eq!(
            interp.alloc_value(id),
            Some(Value::Bytes(b"world!".to_vec()))
        );
        interp
            .write_resolved(
                &mut frames,
                &target,
                Value::Tuple(vec![Value::Int(1)]),
            )
            .unwrap();
        assert_eq!(
            interp.alloc_value(id),
            Some(Value::Tuple(vec![Value::Int(1)]))
        );
    }

    /// The same denomination at a static root: a scalar
    /// write through a pointer at a byte-string static's
    /// base splices instead of replacing the static's value.
    #[test]
    fn bare_byte_write_splices_into_bytes_static() {
        let program = Program::default();
        let interp = Interpreter::new(&program);
        interp.store_static_value("S", Value::Bytes(b"hello".to_vec()));
        interp
            .statics_seeded
            .borrow_mut()
            .insert("S".to_string());
        let mut frames: Vec<Frame> = Vec::new();
        let target = Resolved::Static {
            name: "S".to_string(),
            projection: vec![],
        };
        interp
            .write_resolved(&mut frames, &target, Value::Int(90))
            .unwrap();
        assert_eq!(
            interp.static_value("S").unwrap(),
            Value::Bytes(b"Zello".to_vec())
        );
    }

    /// A scalar write at the base of an allocation holding
    /// an aggregate is not the splice's shape: the existing
    /// whole-value semantics stand.
    #[test]
    fn scalar_write_to_aggregate_alloc_is_not_spliced() {
        let program = Program::default();
        let interp = Interpreter::new(&program);
        let id = interp.alloc_insert(Value::Tuple(vec![Value::Int(1), Value::Int(2)]));
        let mut frames: Vec<Frame> = Vec::new();
        let target = Resolved::Alloc {
            id,
            projection: vec![],
        };
        interp
            .write_resolved(&mut frames, &target, Value::Int(7))
            .unwrap();
        assert_eq!(interp.alloc_value(id), Some(Value::Int(7)));
    }
}

#[cfg(test)]
mod bytes_storage_read_tests {
    use super::*;

    /// A byte read through a pointer displaced into a flat
    /// byte storage (a `p.add(1)` deref of a fabricated
    /// string's storage) serves the byte at the displacement:
    /// the storage is its own denomination, as on the write
    /// side (see `bytes_storage_splice`). The structural
    /// projector has no byte-level view of the storage and
    /// rejects the displaced step at the value boundary, and
    /// the byte view declines a root with no type on record.
    #[test]
    fn displaced_byte_read_serves_the_byte_at_the_offset() {
        let program = Program::default();
        let interp = Interpreter::new(&program);
        let id = interp.alloc_insert(Value::Bytes(b"hello".to_vec()));
        let frames: Vec<Frame> = Vec::new();
        let target = Resolved::Alloc {
            id,
            projection: vec![RefProj::ByteOffset(1)],
        };
        assert_eq!(
            interp.read_resolved(&frames, &target).unwrap(),
            Value::Uint(101)
        );
        // The borrowing read shares the decision: it is the
        // read the peek form lends through.
        let lent = interp.read_resolved_ref(&frames, &target).unwrap();
        assert_eq!(*lent, Value::Uint(101));
    }

    /// A wider scalar read at a displacement serves the
    /// declared width's bytes, little-endian, constructed as
    /// the scalar the caller's evidence names.
    #[test]
    fn displaced_wider_scalar_read_serves_the_declared_width() {
        let program = Program::default();
        let interp = Interpreter::new(&program);
        let id = interp.alloc_insert(Value::Bytes(b"hello".to_vec()));
        let frames: Vec<Frame> = Vec::new();
        let target = Resolved::Alloc {
            id,
            projection: vec![RefProj::ByteOffset(1)],
        };
        let ty = Ty::Uint(crate::ir::UintTy::U16);
        assert_eq!(
            interp
                .read_resolved_typed(&frames, &target, Some(&ty))
                .unwrap(),
            Value::Uint(0x6c65)
        );
        // A signed byte read at a displacement sign-extends
        // the byte it serves.
        let id2 = interp.alloc_insert(Value::Bytes(vec![b'h', 0x80, b'l']));
        let target2 = Resolved::Alloc {
            id: id2,
            projection: vec![RefProj::ByteOffset(1)],
        };
        let ty8 = Ty::Int(crate::ir::IntTy::I8);
        assert_eq!(
            interp
                .read_resolved_typed(&frames, &target2, Some(&ty8))
                .unwrap(),
            Value::Int(-128)
        );
    }

    /// A byte step after the displacement (a sequence access
    /// over the displaced base) adds to the position, the
    /// combination the projector's own scalar-storage arm
    /// applies.
    #[test]
    fn displaced_read_combines_the_following_byte_steps() {
        let program = Program::default();
        let interp = Interpreter::new(&program);
        let id = interp.alloc_insert(Value::Bytes(b"hello".to_vec()));
        let frames: Vec<Frame> = Vec::new();
        let target = Resolved::Alloc {
            id,
            projection: vec![RefProj::ByteOffset(1), RefProj::Index(1)],
        };
        assert_eq!(
            interp.read_resolved(&frames, &target).unwrap(),
            Value::Uint(108)
        );
        let target2 = Resolved::Alloc {
            id,
            projection: vec![RefProj::Index(1), RefProj::ByteOffset(1)],
        };
        assert_eq!(
            interp.read_resolved(&frames, &target2).unwrap(),
            Value::Uint(108)
        );
    }

    /// The same denomination at a static root: a displaced
    /// read of a byte-string static's storage serves the
    /// byte at the displacement.
    #[test]
    fn displaced_byte_read_serves_a_bytes_static() {
        let program = Program::default();
        let interp = Interpreter::new(&program);
        interp.store_static_value("S", Value::Bytes(b"hello".to_vec()));
        interp
            .statics_seeded
            .borrow_mut()
            .insert("S".to_string());
        let frames: Vec<Frame> = Vec::new();
        let target = Resolved::Static {
            name: "S".to_string(),
            projection: vec![RefProj::ByteOffset(2)],
        };
        assert_eq!(
            interp.read_resolved(&frames, &target).unwrap(),
            Value::Uint(108)
        );
    }

    /// A displaced read whose width lands past the storage's
    /// end declines: the ordinary path keeps the projection
    /// error it gives today.
    #[test]
    fn out_of_range_displaced_read_keeps_the_projection_error() {
        let program = Program::default();
        let interp = Interpreter::new(&program);
        let id = interp.alloc_insert(Value::Bytes(b"hello".to_vec()));
        let frames: Vec<Frame> = Vec::new();
        let target = Resolved::Alloc {
            id,
            projection: vec![RefProj::ByteOffset(5)],
        };
        let result = interp.read_resolved(&frames, &target);
        assert!(result.is_err(), "out-of-range read must error: {result:?}");
        let ty = Ty::Uint(crate::ir::UintTy::U16);
        let target2 = Resolved::Alloc {
            id,
            projection: vec![RefProj::ByteOffset(4)],
        };
        let result2 = interp.read_resolved_typed(&frames, &target2, Some(&ty));
        assert!(
            result2.is_err(),
            "a width overrunning the storage must error: {result2:?}"
        );
        assert_eq!(interp.alloc_value(id), Some(Value::Bytes(b"hello".to_vec())));
    }

    /// The undisplaced shapes keep the ordinary path's
    /// answers: a whole-value read of the storage, and an
    /// indexed element read (the flat storage's own element
    /// denomination).
    #[test]
    fn undisplaced_reads_of_bytes_alloc_are_unchanged() {
        let program = Program::default();
        let interp = Interpreter::new(&program);
        let id = interp.alloc_insert(Value::Bytes(b"hello".to_vec()));
        let frames: Vec<Frame> = Vec::new();
        let whole = Resolved::Alloc {
            id,
            projection: vec![],
        };
        assert_eq!(
            interp.read_resolved(&frames, &whole).unwrap(),
            Value::Bytes(b"hello".to_vec())
        );
        let at1 = Resolved::Alloc {
            id,
            projection: vec![RefProj::Index(1)],
        };
        assert_eq!(
            interp.read_resolved(&frames, &at1).unwrap(),
            Value::Uint(101)
        );
    }

    /// A displaced read of a root holding an aggregate is
    /// not the flat storage's shape: the projector's
    /// boundary error stands, as does a negative
    /// displacement's.
    #[test]
    fn displaced_read_of_non_bytes_root_is_unchanged() {
        let program = Program::default();
        let interp = Interpreter::new(&program);
        let id = interp.alloc_insert(Value::Tuple(vec![Value::Int(1), Value::Int(2)]));
        let frames: Vec<Frame> = Vec::new();
        let target = Resolved::Alloc {
            id,
            projection: vec![RefProj::ByteOffset(1)],
        };
        let result = interp.read_resolved(&frames, &target);
        assert!(result.is_err(), "aggregate root must error: {result:?}");
        let id2 = interp.alloc_insert(Value::Bytes(b"hello".to_vec()));
        let target2 = Resolved::Alloc {
            id: id2,
            projection: vec![RefProj::ByteOffset(-1)],
        };
        let result2 = interp.read_resolved(&frames, &target2);
        assert!(
            result2.is_err(),
            "negative displacement must error: {result2:?}"
        );
    }
}


impl<'a> Interpreter<'a> {
    /// Mirror a write into the guest memory (migration
    /// increment M1-2): the written value's byte image lands
    /// at the target's address through the codec, so the
    /// memory substrate agrees with the value stores while
    /// the stores remain the resolution path. Best effort by
    /// construction: a shape the codec cannot encode, an
    /// address the model cannot derive, or a position whose
    /// declared type cannot be walked leaves the memory
    /// unwritten, and nothing in this increment reads it
    /// back — the mirror exists so the substrate is already
    /// populated when M1-3 moves resolution onto it.
    /// Whether the handle fiction of allocation `id`
    /// denominates byte position `pos` as one of its own
    /// bytes: the fiction is a byte string covering the
    /// position, or a byte-slot sequence covering it (every
    /// slot uninitialised or a byte-sized scalar). A fiction
    /// of wider elements does not denominate its byte
    /// positions: they belong to the block's guest memory
    /// (see the byte route in `write_resolved_typed`).
    pub(crate) fn held_fiction_covers_byte(&self, id: u64, pos: u64) -> bool {
        let store = self.alloc_handles.borrow();
        match store.get(&id) {
            Some(Value::Bytes(bytes)) => (pos as usize) < bytes.len(),
            Some(Value::Tuple(items)) => {
                (pos as usize) < items.len()
                    && items.iter().all(|item| {
                        matches!(item, Value::Uninit)
                            || Self::byte_sized_scalar(item).is_some()
                    })
            }
            _ => false,
        }
    }

    pub(crate) fn mirror_write(
        &self,
        frames: &[Frame],
        target: &Resolved,
        value: &Value,
    ) {
        let Some((addr, ty)) = self.mirror_position(frames, target) else {
            return;
        };
        self.mirror_value_at(addr, &ty, value);
    }

    /// The (address, declared type) a resolved write target
    /// denotes, for mirroring: the root's address plus the
    /// projection's byte displacement, and the type the
    /// projection walk reaches from the root's declared type.
    fn mirror_position(
        &self,
        frames: &[Frame],
        target: &Resolved,
    ) -> Option<(u64, Ty)> {
        let (root_addr, root_ty, projection): (u64, Ty, &[RefProj]) =
            match target {
                Resolved::Place {
                    frame_pos,
                    local,
                    projection,
                } => {
                    let frame = frames.get(*frame_pos)?;
                    let (func, base) = self
                        .frame_info
                        .borrow()
                        .get(&frame.id)
                        .map(|(f, b)| (f.clone(), *b))?;
                    let layout = self.slot_layout(&func)?;
                    let slot = layout.slots.get(*local).copied()??;
                    let root_ty = self
                        .program()
                        .get(&func)?
                        .local_ty(crate::ir::Local(*local))
                        .cloned()?;
                    (base.checked_add(slot)?, root_ty, projection)
                }
                Resolved::Static { name, projection } => (
                    self.static_address(name),
                    self.program().static_tys.get(name).cloned()?,
                    projection,
                ),
                Resolved::Alloc { id, projection } => (
                    self.alloc_addrs.borrow().get(id).copied()?,
                    self.alloc_ty(*id)?,
                    projection,
                ),
                Resolved::Value(..) => return None,
            };
        let offset = self.projection_offset(Some(&root_ty), projection, None)?;
        let addr = displaced(root_addr, offset)?;
        let ty = step_ty_across(Some(self.program()), Some(root_ty), projection)?;
        Some((addr, ty))
    }

    /// Store a value's byte image at an address through the
    /// codec (see `mirror_write`): shapes over the mirror's
    /// size bound are skipped, and a codec error leaves the
    /// memory unwritten.
    pub(crate) fn mirror_value_at(&self, addr: u64, ty: &Ty, value: &Value) {
        if self.ty_size_full(ty).is_none_or(|size| size > 4096) {
            return;
        }
        let codec = &self.codec;
        let mut mem = self.memory.borrow_mut();
        let _ = codec.store(&mut mem, addr, ty, value);
    }
}

