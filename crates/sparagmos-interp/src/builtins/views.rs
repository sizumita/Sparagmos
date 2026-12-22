//! Slice views, snapshot rescue and element access helpers.

use std::borrow::Cow;

/// Whether `value` is a self-contained sequence value a
/// range window can be denominated over (see
/// `Interpreter::range_view_base`): the aggregate forms
/// `project_value`'s `Subslice` arms window in place, so a
/// window over the value reads the parent's elements
/// without materialising a copy.
fn sequence_view_value(value: &Value) -> bool {
    matches!(
        value,
        Value::Tuple(_)
            | Value::Bytes(_)
            | Value::Str(_)
            | Value::SparseVec { .. }
            | Value::Repeated { .. }
            | Value::Enum { .. }
            | Value::FatRef { .. }
    )
}


use crate::error::{InterpError, InterpResult};
use crate::ir::{IntTy, Ty, UintTy};
use crate::interp::{
    layered_wrapper_pointer, project_value, rc_handle_id, scalar_storage_byte,
    scalar_storage_len, Frame, Interpreter, Resolved,
};
use crate::value::{RefProj, RefTarget, Value};

use super::*;

impl<'a> Interpreter<'a> {
    /// The character set of a `&[char]` pattern argument, read
    /// through `slice_elements` so the length and the sibling
    /// elements survive even when the slice's base references an
    /// individual element. `None` when the value is not a slice
    /// whose every element is a character.
    /// The bytes of a byte-slice argument, read through
    /// `slice_elements` so the length and the sibling elements
    /// survive even when the slice's base references an
    /// individual element. `None` when the value is not a slice
    /// whose every element is a byte.
    pub(super) fn byte_slice_of_fat_ref(
        &self,
        frames: &[Frame],
        value: &Value,
    ) -> Option<Vec<u8>> {
        let (elems, _) = self.slice_elements(frames, value).ok()?;
        let mut bytes = Vec::with_capacity(elems.len());
        for (index, e) in elems.iter().enumerate() {
            match e {
                Value::Uint(v) => bytes.push(u8::try_from(*v).ok()?),
                // A fieldless enum element (a byte slice cast
                // from an enum array) contributes the byte its
                // discriminant denotes at its storage
                // position; any other element is not a byte
                // this reading can take.
                _ => bytes.push(
                    self.enum_slice_element_byte(frames, value, index, e)?,
                ),
            }
        }
        Some(bytes)
    }

    /// The elements a byte-denominated copy out of the
    /// sequence `value` denotes carries away: an element
    /// standing in a stored form (a byte slice cast from an
    /// enum array) is replaced by the byte its discriminant
    /// denotes at its storage position, judged while the
    /// position is still at hand -- past the copy the
    /// positions the evidence lives in are gone, so a later
    /// byte reading of the copied sequence could not judge
    /// them. Every other element stands as it is. The
    /// callers gate on the copy's own byte element tag, the
    /// denomination that makes this the reading (the
    /// `slice::to_vec` and `Vec::extend_from_slice` copies
    /// apply the same conversion inline).
    pub(super) fn byte_copy_elements(
        &self,
        frames: &[Frame],
        value: &Value,
        elems: Vec<Value>,
    ) -> Vec<Value> {
        elems
            .into_iter()
            .enumerate()
            .map(|(index, item)| {
                match self.enum_slice_element_byte(frames, value, index, &item) {
                    Some(b) => Value::Uint(b as u128),
                    None => item,
                }
            })
            .collect()
    }

    pub(super) fn char_set_of_slice(&self, frames: &[Frame], value: &Value) -> Option<Vec<char>> {
        let (elems, _) = self.slice_elements(frames, value).ok()?;
        let mut set = Vec::with_capacity(elems.len());
        for e in &elems {
            let Value::Uint(v) = e else { return None };
            set.push(char::from_u32(*v as u32)?);
        }
        Some(set)
    }

    /// The element snapshot of a fat pointer whose base denotes
    /// a scalar's own storage (the `slice::from_ref` /
    /// `slice::from_mut` shape over a scalar place, or a raw
    /// view of one): the storage is the element sequence
    /// itself — one element of the scalar's own type, or the
    /// storage's bytes for a byte element. `None` for any other
    /// shape: a wider or narrower non-byte element over the
    /// storage is a punned view the plain readings judge (and
    /// reject) instead.
    pub(super) fn scalar_backed_slice_elements(
        &self,
        frames: &[Frame],
        value: &Value,
        elem_tag: &str,
    ) -> Option<Vec<Value>> {
        let Value::FatRef { base, len } = value else {
            return None;
        };
        let target = self.deref_value(frames, base).ok()?;
        // A base denoting an element position denotes that
        // element of a container, not a scalar's storage: the
        // sibling readings' shape. The position may be entered
        // through a wrapper's field steps (an element-entry
        // suffix) as well as ending at the index step itself.
        if self.base_denotes_element_span(frames, &target, *len) {
            return None;
        }
        let scalar = self.read_resolved(frames, &target).ok()?;
        if scalar_storage_len(&scalar).is_none() {
            return None;
        }
        let (size, _) = self.layout_of(elem_tag)?;
        if *len == 1
            && !matches!(elem_tag.trim(), "u8" | "i8")
            && self.target_is_scalar_storage(frames, &target, size as usize)
        {
            // One element of the storage's own width: the
            // element is the scalar itself, or -- for an
            // element of a different scalar kind -- its
            // punned reading under that kind. (Judged
            // before the byte reading below, whose one-byte case it
            // subsumes: a `bool` element — the
            // `slice::from_ref(&true)` shape — is the scalar,
            // not its byte.)
            return Some(vec![
                self.punned_scalar_element(frames, &target, elem_tag)
                    .unwrap_or(scalar),
            ]);
        }
        if size == 1 {
            // Byte elements: the storage's own bytes under its
            // declared layout, up to the fat length (a float
            // storage's bytes are its own width's, not the
            // widened model's). An `i8` element denotes the
            // byte's signed value: a consumer that resolves the
            // yielded reference directly (the formatting path)
            // reads the snapshot as the element itself, so an
            // unsigned construction would print 255 for -1.
            let signed = elem_tag.trim() == "i8";
            let layout_bytes =
                self.scalar_storage_layout_bytes(frames, &target, *len as usize);
            let mut out = Vec::new();
            for i in 0..(*len as usize) {
                let byte = match &layout_bytes {
                    Some(bytes) => *bytes.get(i)?,
                    None => {
                        if matches!(scalar, Value::Float(_) | Value::Float128(_)) {
                            // A float storage whose declared
                            // layout is not at hand has no honest
                            // byte reading: its model form is
                            // widened.
                            return None;
                        }
                        scalar_storage_byte(&scalar, i)?
                    }
                };
                out.push(if signed {
                    Value::Int(i128::from(byte as i8))
                } else {
                    Value::Uint(u128::from(byte))
                });
            }
            return Some(out);
        }
        if *len == 1 && self.target_is_scalar_storage(frames, &target, size as usize) {
            // One element of the storage's own width: the
            // element is the scalar itself, or its punned
            // reading under a different element kind.
            return Some(vec![
                self.punned_scalar_element(frames, &target, elem_tag)
                    .unwrap_or(scalar),
            ]);
        }
        None
    }

    /// The elements an iteration over the slice `value`
    /// yields under the element type `elem_ty` the
    /// consumer's own type names, when the slice is a fat
    /// pointer whose formation regrouped its storage's
    /// elements (see `foreign_slice_elements`): the
    /// elements composed from the storage's bytes under
    /// that type, rather than the stored shape the plain
    /// element reading materialises. A reference to the
    /// fat pointer is followed. `None` when the value
    /// denotes no such pointer or the view does not judge
    /// it; the caller keeps its ordinary element reading.
    pub(crate) fn regrouped_iter_elements(
        &self,
        frames: &[Frame],
        value: &Value,
        elem_ty: &Ty,
    ) -> Option<Vec<Value>> {
        let fat = match value {
            Value::FatRef { .. } => value.clone(),
            Value::Ref(_) => {
                let target = self.deref_value(frames, value).ok()?;
                match self.read_resolved(frames, &target).ok()? {
                    v @ Value::FatRef { .. } => v,
                    _ => return None,
                }
            }
            _ => return None,
        };
        self.foreign_slice_elements(frames, &fat, elem_ty)
    }

    pub(crate) fn slice_elements(
        &self,
        frames: &[Frame],
        value: &Value,
    ) -> InterpResult<(Vec<Value>, u128)> {
        // A fat pointer whose base denotes an element of a
        // body-built collection's buffer header -- the base
        // target ends in an element index over the header's
        // own place -- denotes the header's buffer from
        // that element on; the header's pointer field names
        // the buffer the elements live in. The gate is the
        // buffer header's own shape (the `RawVec` aggregate
        // or its inner triple): a whole vector value at the
        // prefix is the ordinary element reading's business,
        // not this re-denomination's.
        if let Value::FatRef { base, len } = value {
            if let Value::Ref(_) = &**base {
                if let Ok(resolved) =
                    self.deref_value(frames, base)
                {
                    if let Some((prefix, idx)) =
                        crate::interp::split_trailing_index(
                            &resolved,
                        )
                    {
                        if let Ok(header) =
                            self.read_resolved(frames, &prefix)
                        {
                            if let Some(ptr) = crate::interp::
                                header_rawvec_buffer_ptr(&header)
                            {
                                let view = Value::FatRef {
                                    base: Box::new(ptr),
                                    len: len
                                        .saturating_add(
                                            idx as u128,
                                        ),
                                };
                                return self
                                    .slice_elements(frames, &view);
                            }
                        }
                    }
                }
            }
        }
        // A fat pointer whose base denotes a window over a
        // body-built collection's buffer header -- the base
        // target ends in a sub-slice step over the header's
        // own place (the spelling a range window over the
        // header's slice leaves, the chunk family steps'
        // remaining slices above all) -- denotes the window
        // of the header's buffer the step selects. The plain
        // resolution below projects the step onto the
        // header's aggregate value, whose fields are the
        // header's own parts (its buffer header and length),
        // not the buffer's elements, so the window is read
        // through the buffer the header names, as for the
        // element-entry spelling above (see
        // `header_buffer_window`).
        if let Value::FatRef { base, len } = value {
            if let Value::Ref(_) = &**base {
                if let Ok(resolved) = self.deref_value(frames, base) {
                    if let Some((prefix, offset, _)) =
                        crate::interp::composed_trailing_subslice(
                            &resolved,
                        )
                    {
                        if let Ok(header) =
                            self.read_resolved(frames, &prefix)
                        {
                            let count = usize::try_from(*len)
                                .unwrap_or(usize::MAX);
                            if let Some(elems) = self.header_buffer_window(
                                frames, &header, offset, count,
                            ) {
                                return Ok((elems?, *len));
                            }
                        }
                    }
                }
            }
        }
        let (elems, len) = self.slice_elements_ref(frames, value)?;
        // An owned copy of a sparse sequence's elements would
        // materialise its uninitialised tail: past the
        // materialisation limit that stays an explicit error
        // rather than an allocation that exhausts the host.
        // (Borrowing consumers use `slice_elements_ref` and read
        // the tail as the uninitialised slots they are.)
        if elems.stored_len() < elems.len()
            && elems.len() > MAX_VEC_SET_LEN_ELEMENTS
        {
            return Err(unsupported(format!(
                "a slice of {len} elements is beyond the value model's materialisation limit"
            )));
        }
        let mut elems = elems.into_vec();
        // An element of a single-valued type whose store MIR
        // elided reaches the snapshot as an uninitialised slot;
        // it denotes the type's one value (see
        // `rescue_elided_snapshot`).
        if let Some((frame_pos, local, path)) = self.seq_snapshot_key(frames, value) {
            let frame = &frames[frame_pos];
            self.rescue_elided_snapshot(frame, local, &path, &mut elems);
        }
        Ok((elems, len))
    }

    /// The (frame, local, path) key of the sequence a reference
    /// value denotes, for the elided-store rescue: the target
    /// place and the projection the sequence sits at within it.
    /// An element snapshot taken from such a place carries no
    /// type of its own, so this key is the snapshot's only
    /// route back to the canonical values conversion recorded
    /// for the place (see `Body::zst_fields`). `None` for
    /// value-backed targets (their elements were materialised
    /// by whoever built them).
    fn seq_snapshot_key(
        &self,
        frames: &[Frame],
        value: &Value,
    ) -> Option<(usize, usize, Vec<RefProj>)> {
        let target = match value {
            Value::FatRef { base, .. } => self.deref_value(frames, base).ok()?,
            _ => self.deref_value(frames, value).ok()?,
        };
        let Resolved::Place {
            frame_pos,
            local,
            projection,
        } = target
        else {
            return None;
        };
        let mut path = projection;
        if matches!(path.last(), Some(RefProj::Index(_))) {
            path.pop();
        }
        Some((frame_pos, local, path))
    }

    /// Rescue the elided-store elements of an element snapshot
    /// of the sequence at `path` in `local`: an element whose
    /// type has a single value denotes that value, which
    /// conversion recorded under the path's index step (see
    /// `Body::zst_fields`), so an element that reaches the
    /// snapshot as an uninitialised slot is replaced by it.
    /// Elements that are themselves sequences are rescued the
    /// same way one index step deeper, so a snapshot of a
    /// nested sequence (`Vec<Vec<..>>`) denotes its elements'
    /// elements too. Nothing is replaced at a path conversion
    /// recorded nothing for: an element of a many-valued type
    /// stays the uninitialised slot it is.
    fn rescue_elided_snapshot(
        &self,
        frame: &Frame,
        local: usize,
        path: &[RefProj],
        elems: &mut [Value],
    ) {
        let mut elem_path = path.to_vec();
        elem_path.push(RefProj::Index(0));
        if let Some(canonical) = self.zst_field_value(frame, local, &elem_path) {
            for elem in elems.iter_mut() {
                if *elem == Value::Uninit {
                    *elem = canonical.clone();
                }
            }
        }
        for elem in elems.iter_mut() {
            // An element that is itself a sequence is rescued
            // the same way one index step deeper; the uninit
            // slot it holds may sit several sequences down, so
            // the descent is not gated on what the element
            // immediately holds — the recorded-path lookup
            // inside decides whether anything denotes a value,
            // and a path conversion recorded nothing for (a
            // struct's fields sit under field steps, not index
            // steps) never fires.
            self.rescue_elided_value(frame, local, &elem_path, elem);
        }
    }

    /// [`Self::rescue_elided_snapshot`] on the elements a
    /// sequence value itself holds.
    fn rescue_elided_value(
        &self,
        frame: &Frame,
        local: usize,
        path: &[RefProj],
        value: &mut Value,
    ) {
        match value {
            Value::Tuple(items) => {
                self.rescue_elided_snapshot(frame, local, path, items);
                // A tuple's items sit under field steps (an
                // array's elements, rescued above, sit under an
                // index step instead; the recorded paths say
                // which of the two a given list is).
                if self.zst_recorded_branches(frame, local, path).0 {
                    self.rescue_elided_fields(frame, local, path, items);
                }
            }
            Value::Enum { variant, fields } => {
                self.rescue_elided_snapshot(frame, local, path, fields);
                // The same field list is a struct's fields under
                // plain field steps, or an enum variant's fields
                // under the downcast that selects the variant;
                // descend along whichever the recorded paths
                // take from here. (A modelled `Vec` value's
                // elements, rescued above, sit under an index
                // step instead.)
                let (field_below, downcast_below) =
                    self.zst_recorded_branches(frame, local, path);
                if field_below {
                    self.rescue_elided_fields(frame, local, path, fields);
                }
                if downcast_below {
                    let mut variant_path = path.to_vec();
                    variant_path.push(RefProj::Downcast(*variant));
                    self.rescue_elided_fields(
                        frame,
                        local,
                        &variant_path,
                        fields,
                    );
                }
            }
            Value::SparseVec { elems, len, .. } => {
                self.rescue_elided_snapshot(frame, local, path, elems);
                // The virtual tail: the slots the declared
                // length runs past the stored prefix denote the
                // element type's single value when conversion
                // recorded one, exactly as an elided stored slot
                // does. A snapshot detached from the place has
                // no later keyed rescue to read them through, so
                // they are materialised here, within the bound
                // an owned materialisation enforces; past the
                // bound (or with nothing recorded) the tail
                // stays the uninitialised slots it denotes.
                let declared = *len;
                if declared > elems.len() as u128
                    && declared <= MAX_VEC_SET_LEN_ELEMENTS as u128
                {
                    let mut elem_path = path.to_vec();
                    elem_path.push(RefProj::Index(0));
                    if let Some(canonical) =
                        self.zst_field_value(frame, local, &elem_path)
                    {
                        elems.resize(declared as usize, canonical);
                    }
                }
            }
            _ => {}
        }
    }

    /// [`Self::rescue_elided_snapshot`] along field steps: the
    /// fields of an aggregate value at `path` -- a struct's or
    /// tuple's fields under their field steps, or one enum
    /// variant's fields with the downcast already in `path`. A
    /// field whose type has a single value denotes that value,
    /// which conversion recorded under the field's step, so a
    /// field that reaches the snapshot as an uninitialised slot
    /// is replaced by it; a field that is itself an aggregate
    /// or a sequence is rescued the same way beneath its step.
    /// Nothing is replaced at a path conversion recorded
    /// nothing for.
    fn rescue_elided_fields(
        &self,
        frame: &Frame,
        local: usize,
        path: &[RefProj],
        fields: &mut [Value],
    ) {
        for (i, field) in fields.iter_mut().enumerate() {
            let mut field_path = path.to_vec();
            field_path.push(RefProj::Field(i));
            if *field == Value::Uninit {
                if let Some(canonical) =
                    self.zst_field_value(frame, local, &field_path)
                {
                    *field = canonical;
                }
            }
            self.rescue_elided_value(frame, local, &field_path, field);
        }
    }

    /// The elements of a slice whose base pointer is address-only
    /// (a `from_raw_parts` slice over an integer address: the
    /// model holds no storage behind it), when the element type
    /// has a single value (see [`single_value_for_tag`]): every
    /// element of such a slice is that value, so the elements
    /// exist without storage. `None` for every other shape — the
    /// caller keeps its original error. The length is bounded by
    /// the same materialisation limit [`slice_elements`] applies,
    /// since the result is a materialised element list.
    pub(super) fn storageless_slice_elements(
        &self,
        frames: &[Frame],
        value: &Value,
        elem_tag: &str,
    ) -> Option<(Vec<Value>, u128)> {
        let resolved = self.resolve_value(frames, value).ok()?;
        let Value::FatRef { base, len } = &resolved else {
            return None;
        };
        if !matches!(&**base, Value::Ref(RefTarget::Address(_))) {
            return None;
        }
        if *len > MAX_VEC_SET_LEN_ELEMENTS as u128 {
            return None;
        }
        let elem = single_value_for_tag(elem_tag)?;
        Some((vec![elem; *len as usize], *len))
    }

    /// The borrowing form of [`slice_elements`]: the same elements
    /// and length, but the element storage is lent out of the
    /// resolved value wherever it is already materialised, so a
    /// consumer that needs one element (or a comparison that stops
    /// early) does not pay for a snapshot of all of them.
    /// The live element reference for an index into a
    /// place-backed receiver (the shared-`Index` counterpart of
    /// the resolution `IndexMut::index_mut` performs): the
    /// receiver's own place with an `Index` step appended, so
    /// reads and interior-mutability writes reach the container's
    /// storage. `Ok(None)` when the receiver is not backed by a
    /// live place holding an indexable aggregate — the caller
    /// falls back to a snapshot of the element.
    pub(super) fn index_place_ref(
        &self,
        frames: &[Frame],
        receiver: &Value,
        idx: usize,
        fat_len: Option<u128>,
    ) -> InterpResult<Option<Value>> {
        if !matches!(receiver, Value::Ref(_) | Value::FatRef { .. }) {
            return Ok(None);
        }
        let target = self.deref_value(frames, receiver)?;
        // A target ending in an element-entry suffix (see
        // `element_entry_suffix`) already denotes an entered
        // element of its container: the element reference is
        // that position advanced by the index, under the fat
        // length's bound — the entered element's own length and
        // shape say nothing about the sequence, so without a fat
        // length the snapshot path answers instead.
        let target_projection = match &target {
            Resolved::Place { projection, .. }
            | Resolved::Static { projection, .. }
            | Resolved::Alloc { projection, .. }
            | Resolved::Value(_, projection) => projection.clone(),
        };
        let has_suffix = element_entry_suffix(&target_projection).is_some();
        if has_suffix && fat_len.is_none() {
            return Ok(None);
        }
        let entry_suffix = match fat_len {
            Some(len) => {
                has_suffix && self.entry_suffix_denotes_elements(frames, &target, len)
            }
            None => false,
        };
        // The base is only inspected (its length and form): read
        // it by borrowing, so indexing a vector does not clone
        // every element before returning one element's reference.
        let base = self.read_resolved_ref(frames, &target)?;
        // The declared length of the base in whichever form it
        // holds: a vector in its real aggregate form counts
        // its length slot, not its two bookkeeping fields (see
        // `vec_value_len`).
        let len = match fat_len {
            Some(len) => len,
            None => match crate::interp::vec_value_len(&base).or_else(|| base.len()) {
                Some(len) => len,
                None => return Ok(None),
            },
        };
        if idx as u128 >= len {
                return Err(self.bounds_check_panic(frames, len as u128, idx as u128));
        }
        // A fat receiver whose base denotes a position
        // inside a byte container (the base target ends in
        // an element step over a byte sequence, and the fat
        // length counts fewer, wider elements than the
        // container holds from that position -- the
        // regrouped formation of `foreign_slice_elements`,
        // a `pod::slice_from_bytes` over a byte vector's
        // storage): the appended index step below would be
        // denominated in the container's bytes, not the
        // receiver's elements, and the composed position
        // lands inside the first element. The live
        // reference declines; the caller serves the
        // element from the regrouped composition.
        if let Some(fat) = fat_len {
            if self.fat_base_is_byte_position(frames, &target, fat) {
                return Ok(None);
            }
        }
        if entry_suffix {
            // The bounds check above ran against the fat length.
            let Some(projection) = advance_entry_projection(&target_projection, idx) else {
                return Ok(None);
            };
            let refr = match target {
                Resolved::Place {
                    frame_pos, local, ..
                } => Value::Ref(RefTarget::Place {
                    frame: frames[frame_pos].id,
                    local,
                    projection,
                }),
                Resolved::Static { name, .. } => {
                    Value::Ref(RefTarget::Static { name, projection })
                }
                Resolved::Alloc { id, .. } => Value::Ref(RefTarget::Alloc { id, projection }),
                // A value target holds no live place the
                // advanced projection could re-denote: the
                // snapshot path serves the element, as it
                // did when every value target declined at
                // this function's head.
                Resolved::Value(..) => return Ok(None),
            };
            return Ok(Some(refr));
        }
        // A vector in its real aggregate form (a collected
        // child output past the aggregate limit; see the
        // process builtins): the aggregate's fields are its
        // bookkeeping, not its elements -- the element lives
        // behind the buffer pointer, so the reference denotes
        // the buffer element directly, as the slice-iterator
        // state over this form does.
        if crate::builtins::vec_real_aggregate_parts(&base).is_some() {
            if let Some(Value::Ref(RefTarget::Alloc { id, projection })) =
                Self::real_vec_buffer_ptr(&base)
            {
                let mut projection = projection;
                projection.push(RefProj::Index(idx));
                return Ok(Some(Value::Ref(RefTarget::Alloc {
                    id,
                    projection,
                })));
            }
            return Ok(None);
        }
        if !matches!(
            &*base,
            Value::Tuple(_) | Value::Enum { .. } | Value::SparseVec { .. }
        ) {
            return Ok(None);
        }
        // A fat pointer of length 1 whose base denotes the
        // slice's one element itself (the `slice::from_ref` /
        // `slice::from_mut` formation over an ADT element):
        // the appended index step would enter the element's
        // own fields where the element itself belongs, so the
        // live reference declines and the snapshot path reads
        // the element whole (see `slice_elements_ref`). The
        // judgement is the declared type's, as there: the
        // target the base denotes is typed as the element
        // type itself (an ADT that is not a `Vec`).
        if fat_len == Some(1)
            && matches!(&*base, Value::Enum { .. })
            && crate::builtins::vec_real_aggregate_parts(&base).is_none()
            && self
                .target_denoted_ty(frames, &target, &target_projection)
                .is_some_and(|ty| {
                    matches!(ty, Ty::Adt(_))
                        && !crate::interp::is_vec_adt_ty(&ty)
                })
        {
            return Ok(None);
        }
        let refr = match target {
            Resolved::Place {
                frame_pos,
                local,
                mut projection,
            } => {
                projection.push(RefProj::Index(idx));
                Value::Ref(RefTarget::Place {
                    frame: frames[frame_pos].id,
                    local,
                    projection,
                })
            }
            Resolved::Static {
                name,
                mut projection,
            } => {
                projection.push(RefProj::Index(idx));
                Value::Ref(RefTarget::Static { name, projection })
            }
            Resolved::Alloc { id, mut projection } => {
                projection.push(RefProj::Index(idx));
                Value::Ref(RefTarget::Alloc { id, projection })
            }
            // A value target (the resolution passed
            // through a constant aggregate -- a boxed
            // slice's tuple form, a payload held as an
            // enum) holds no live place an appended index
            // step could re-denote: the snapshot path
            // serves the element, as it did when every
            // value target declined at this function's
            // head. Value targets still flow this far for
            // the branches above that serve them without
            // forming a reference (the real aggregate
            // form's buffer element above all).
            Resolved::Value(..) => return Ok(None),
        };
        Ok(Some(refr))
    }

    /// Whether a fat pointer's base target denotes a
    /// position inside a byte container whose remaining
    /// elements outnumber the fat length (see
    /// `index_place_ref`): the target's projection ends in
    /// an element step, the type the walk steps to there
    /// is a byte, and the container the step sits in holds
    /// more elements from that position than the fat
    /// pointer denotes -- so the fat pointer's elements
    /// are wider than the container's bytes. Any shape
    /// this cannot judge answers no.
    fn fat_base_is_byte_position(
        &self,
        frames: &[Frame],
        target: &Resolved,
        fat_len: u128,
    ) -> bool {
        let (birth, projection) = match self.target_birth(frames, target) {
            Some(pair) => pair,
            None => return false,
        };
        let (start, prefix_len) = match projection.last() {
            Some(RefProj::Index(start)) => (start, projection.len() - 1),
            Some(RefProj::Subslice { offset, .. }) => {
                (offset, projection.len() - 1)
            }
            _ => return false,
        };
        let stepped = crate::interp::step_ty_across(
            Some(self.program()),
            Some(birth),
            projection,
        );
        // The position is byte-denominated when the walk
        // steps to the byte itself, or when it cannot step
        // the root at all and the root's recorded element
        // size is one byte (a `Vec` root) -- the
        // denomination gate's own judgement (see
        // `denominate_fat_deref`).
        let byte_position = matches!(
            stepped,
            Some(Ty::Uint(UintTy::U8) | Ty::Int(IntTy::I8))
        ) || (stepped.is_none()
            && self.place_root_elem_size(frames, target) == Some(1));
        if !byte_position {
            return false;
        }
        let container = crate::builtins::resolved_with_projection(
            target,
            projection[..prefix_len].to_vec(),
        );
        let Ok(container) = self.read_resolved_ref(frames, &container)
        else {
            return false;
        };
        let Some(total) = container.len() else {
            return false;
        };
        fat_len < total.saturating_sub(*start as u128)
    }

    /// Whether the `len` elements a fat pointer denotes can be
    /// the elements of the container its base target sits in,
    /// starting at the target's trailing element index. A fat
    /// pointer formed by dereferencing a container value that
    /// itself sits at an element position (a `Vec` nested inside
    /// another container, bound by a deref pattern) denotes that
    /// value's own elements, whose count the container's
    /// remaining span can fall short of; such a span cannot be
    /// the container's elements, so the answer is no and the
    /// caller reads the pointee's own elements instead. Any
    /// shape this cannot judge answers yes, keeping the sibling
    /// reading.
    fn sibling_span_fits(&self, frames: &[Frame], target: &Resolved, len: u128) -> bool {
        let projection = match target {
            Resolved::Place { projection, .. }
            | Resolved::Static { projection, .. }
            | Resolved::Alloc { projection, .. }
            | Resolved::Value(_, projection) => projection,
        };
        let Some((&RefProj::Index(start), head)) = projection.split_last() else {
            return true;
        };
        let parent = match target {
            Resolved::Place {
                frame_pos,
                local,
                ..
            } => Resolved::Place {
                frame_pos: *frame_pos,
                local: *local,
                projection: head.to_vec(),
            },
            Resolved::Static { name, .. } => Resolved::Static {
                name: name.clone(),
                projection: head.to_vec(),
            },
            Resolved::Alloc { id, .. } => Resolved::Alloc {
                id: *id,
                projection: head.to_vec(),
            },
            Resolved::Value(value, _) => Resolved::Value(value.clone(), head.to_vec()),
        };
        match self.read_resolved(frames, &parent) {
            Ok(container) => match container.len() {
                Some(count) => (start as u128) + len <= count,
                None => true,
            },
            Err(_) => true,
        }
    }

    /// Whether the value a fat pointer base target denotes is
    /// itself a sequence of exactly the fat length: the base
    /// then denotes that sequence directly -- an array value or
    /// a `Vec` value in element form sitting at an element
    /// position of an outer container, which a deref / unsizing
    /// formation ranges over its own elements -- not the outer
    /// container elements from that position on (the raw-parts
    /// reading `target_ends_at_element` describes). The two
    /// readings collide exactly when the lengths agree; as in
    /// `entry_suffix_denotes_elements`, the direct reading wins
    /// that collision.
    ///
    /// A vector in its real aggregate form is never the
    /// sequence itself: its fields are its bookkeeping (the
    /// buffer record and the length slot), so the field count
    /// the value reports as its length is not an element
    /// count, and a fat length that happens to agree with it
    /// (the form always has two fields) must not claim the
    /// direct reading. The base of such a fat pointer denotes
    /// the position the pointer was formed at -- an element
    /// of an outer container, whose siblings the sibling walk
    /// reads -- or, where the walk declines, the value the
    /// fallback below resolves, whose elements are its
    /// buffer's (see `real_form_vec_elems`).
    fn fat_base_is_the_sequence(
        &self,
        frames: &[Frame],
        target: &Resolved,
        len: u128,
    ) -> bool {
        match self.read_resolved(frames, target) {
            Ok(value) => {
                if crate::builtins::vec_real_aggregate_parts(&value).is_some() {
                    return false;
                }
                // A byte sequence (a string's abstract form, a
                // byte vector's element form) sitting at an
                // entered element position of a live allocation
                // -- a projection that steps into the element
                // through wrapper fields after selecting it --
                // is an element of the allocation's container,
                // not the sequence the fat pointer describes:
                // the pointer was formed over the container's
                // buffer (a vector of strings' raw-parts
                // pointer is the standing case), and the
                // element's byte length agreeing with the fat
                // length is the same coincidence as the
                // real-form field count above. A byte sequence
                // at the position a deref formation itself
                // denotes (a place, a root, a plain element
                // entry) keeps the direct reading.
                if matches!(value, Value::Bytes(_) | Value::Str(_)) {
                    if let Resolved::Alloc { projection, .. } = target {
                        let mut seen_index = false;
                        let mut entered = false;
                        for step in projection {
                            match step {
                                RefProj::Index(_) => seen_index = true,
                                RefProj::Field(_)
                                | RefProj::UnionField { .. }
                                | RefProj::Downcast(_) => {
                                    entered = entered || seen_index;
                                }
                                _ => {}
                            }
                        }
                        if entered {
                            return false;
                        }
                    }
                }
                // An aggregate value at an element position
                // entered through wrapper steps after an
                // earlier element step -- the spelling a
                // buffer pointer computed through the
                // storage's wrapper layers carries (a boxed
                // array's `MaybeUninit` payload, reached
                // through the box's slot and the union's
                // field, above all) -- is an element of the
                // container the steps before the entry
                // denote, not the sequence the fat pointer
                // describes: the element's own field count
                // agreeing with the fat length is the same
                // coincidence as the byte sequence's above.
                // The container's span from the entry index
                // must cover the fat length (the sibling
                // reading's own evidence), so a value that
                // merely sits at a field of an element -- the
                // array-field reading the direct judgement
                // exists for -- keeps the direct reading.
                if matches!(value, Value::Tuple(_) | Value::Enum { .. }) {
                    if let Resolved::Alloc { projection, .. } = target {
                        if element_entered_through_wrappers(projection)
                            && self.sibling_span_fits(frames, target, len)
                        {
                            return false;
                        }
                    }
                }
                matches!(
                    value,
                    Value::Tuple(_)
                        | Value::Enum { .. }
                        | Value::SparseVec { .. }
                        | Value::ByteVec { .. }
                        | Value::Bytes(_)
                        | Value::Str(_)
                ) && value.len() == Some(len)
            }
            Err(_) => false,
        }
    }

    /// The elements of a vector in its real aggregate form,
    /// read from the buffer the vector's pointer denotes,
    /// truncated to the length the form records: the form's
    /// own fields are its bookkeeping (the buffer pointer,
    /// the capacity, the length), not its elements, so an
    /// element reading that resolved the vector value itself
    /// must continue into the buffer instead of handing the
    /// fields out as elements (the shape a collected child
    /// output past the aggregate limit takes; see
    /// `collected_bytes_value` in the process builtins).
    /// `None` when the value is not such a vector or its
    /// buffer does not resolve to a readable value; the
    /// caller keeps its ordinary element reading.
    pub(super) fn real_form_vec_elems(
        &self,
        frames: &[Frame],
        value: &Value,
    ) -> Option<SliceElems<'static>> {
        let (_, len) = crate::builtins::vec_real_aggregate_parts(value)?;
        let ptr = Self::real_vec_buffer_ptr(value)?;
        // A raw element block whose buffer pointer is spelled
        // at its first element (the grown vector's buffer
        // pointer: the block's slot step, then the element
        // step): the value at that position is the first
        // element itself, and the whole-value reading below
        // hands out that element's fields as the vector's
        // elements whenever the element is an aggregate --
        // the read does not fail there, so the base-position
        // retry below never judges it. The block's elements
        // are its element sequence from that position, read
        // through the sequence accessor like a fat pointer's
        // sibling walk.
        if let Ok(target) = self.deref_value(frames, &ptr) {
            if let Resolved::Alloc { id, .. } = &target {
                if self.is_elem_block(*id)
                    && target_ends_at_element(&target)
                {
                    let mut elems = Vec::new();
                    for i in 0..len as usize {
                        elems.push(self.read_seq_at(frames, &target, i).ok()?);
                    }
                    return Some(SliceElems::Values(Cow::Owned(elems)));
                }
            }
        }
        let read = |ptr: &Value| -> Option<SliceElems<'static>> {
            let target = self.deref_value(frames, ptr).ok()?;
            let buffer = self.read_resolved(frames, &target).ok()?;
            elements_of(Cow::Owned(buffer)).ok()
        };
        // The buffer pointer denotes the storage's base. A
        // construction that spelled the base as the first
        // element -- a trailing index-0 step, the form a
        // grown vector's buffer pointer takes -- reads the
        // first element where the storage was meant, and
        // the element reading fails there; retry at the
        // base position the step denotes.
        let elems = match read(&ptr) {
            Some(elems) => Some(elems),
            None => read(&ptr_base_position(&ptr)?),
        };
        elems.map(|elems| elems.truncated(len))
    }

    /// The elements of a vector in its real aggregate form
    /// whose buffer is held as a fat pointer value (the
    /// value-tree snapshot a storage-less buffer's
    /// construction leaves in the pointer slot -- the unsize
    /// coercion of a zero-sized array constant, above all):
    /// the fat pointer's own elements, read through the fat
    /// pointer's element reading (which judges the
    /// storage-less base the snapshot denotes), truncated to
    /// the length the aggregate records. `None` when the
    /// value is not such a vector or the snapshot's elements
    /// cannot be read. The slice readings consult this after
    /// [`Self::real_form_vec_elems`] declines: the buffer's
    /// elements are the snapshot's, never the aggregate's
    /// bookkeeping fields. Consumers that need the elements
    /// as owned values (a by-value iterator's state, a boxed
    /// slice conversion) keep the plain reading's decline
    /// instead -- the snapshot's slots are elided-store
    /// slots, whose single values only a typed or place-rooted
    /// reading supplies.
    pub(super) fn snapshot_buffer_vec_elems(
        &self,
        frames: &[Frame],
        value: &Value,
    ) -> Option<SliceElems<'static>> {
        let (_, len) = crate::builtins::vec_real_aggregate_parts(value)?;
        let ptr = Self::real_vec_buffer_ptr(value)?;
        let snapshot = match &ptr {
            Value::FatRef { .. } => ptr.clone(),
            Value::Ref(_) => match self.deref_value(frames, &ptr) {
                Ok(Resolved::Value(root, _))
                    if matches!(root, Value::FatRef { .. }) =>
                {
                    root
                }
                _ => return None,
            },
            _ => return None,
        };
        let (elems, _) = self.slice_elements_ref(frames, &snapshot).ok()?;
        Some(SliceElems::Values(Cow::Owned(elems.into_vec())).truncated(len))
    }

    pub(crate) fn slice_elements_ref<'x>(
        &self,
        frames: &'x [Frame],
        value: &'x Value,
    ) -> InterpResult<(SliceElems<'x>, u128)> {
        match value {
            Value::FatRef { base, len } => {
                // A zero-length slice has no elements: nothing
                // in its storage is read, not even the base
                // position the probes below resolve to judge
                // the elements' form. The base may denote
                // storage that was never written -- the empty
                // buffer a buffered reader hands back at
                // end-of-file, whose bytes no read ever
                // touched -- and a consumer asking for the
                // elements of an empty slice (a `memchr` over
                // the empty available window above all) must
                // not be made to read them.
                if *len == 0 {
                    return Ok((SliceElems::Values(Cow::Owned(Vec::new())), 0));
                }
                // A base pointer denoting one element of a
                // container (a raw-parts slice formed over an
                // offset element pointer) denotes the elements
                // from that position on, not the pointed element
                // itself: read them through the sequence accessor,
                // which continues to the element's siblings in the
                // container (and reads within the element when the
                // element is itself an aggregate).
                if let Ok(target) = self.deref_value(frames, base) {
                    // A sparse pointee's elements past its stored
                    // prefix are read through the ordinary path
                    // below (which reports them as the
                    // uninitialised slots they are); the sibling
                    // walk would materialise them one by one.
                    let sparse_target = matches!(
                        self.read_resolved(frames, &target),
                        Ok(Value::SparseVec { .. })
                    );
                    // A base denoting a sub-slice window of
                    // an element block (the shape
                    // `BufGuard::remaining` returns over a
                    // writer's buffer): the slice's elements
                    // are the window of the block's element
                    // sequence. The plain reading resolves
                    // the window through the block's
                    // handle-held form, which holds the
                    // buffer's first byte alone once the
                    // buffer's bytes live in memory.
                    if let Resolved::Alloc { id, projection } =
                        &target
                    {
                        if self.is_elem_block(*id) {
                            if let [RefProj::Subslice {
                                offset,
                                len: sub_len,
                            }] = projection.as_slice()
                            {
                                if let Some(elems) =
                                    self.elem_block_elements(*id)
                                {
                                    let window: Vec<Value> =
                                        elems
                                            .into_iter()
                                            .skip(*offset)
                                            .take(*sub_len)
                                            .collect();
                                    let elems = SliceElems::Values(
                                        Cow::Owned(window),
                                    )
                                    .truncated(*len as usize);
                                    return Ok((elems, *len));
                                }
                            }
                        }
                    }
                    // A base denoting an element block at
                    // its base position: the block's elements
                    // are its memory's element sequence (the
                    // codec's whole load), not the block's
                    // handle-held form -- a block whose
                    // recorded type is the element type loads
                    // whole as that one element otherwise,
                    // and the slice's remaining elements are
                    // lost (a heap buffer filled by a bulk
                    // copy and read back through
                    // `from_raw_parts`).
                    if let Resolved::Alloc { id, projection } =
                        &target
                    {
                        if self.is_elem_block(*id)
                            && projection.iter().all(|step| {
                                matches!(
                                    step,
                                    RefProj::Index(0)
                                        | RefProj::ByteOffset(0)
                                    | RefProj::Field(0)
                                )
                            })
                        {
                            if let Some(elems) =
                                self.elem_block_elements(*id)
                            {
                                let elems = SliceElems::Values(
                                    Cow::Owned(elems),
                                )
                                .truncated(*len as usize);
                                return Ok((elems, *len));
                            }
                        }
                    }
                    // A base denoting a value that is itself a
                    // sequence of exactly the fat length denotes
                    // that sequence directly (see
                    // `fat_base_is_the_sequence`): the sibling
                    // walk below would read the elements of the
                    // outer container the value sits in where
                    // the sequence elements belong.
                    let direct_target = !sparse_target
                        && self.fat_base_is_the_sequence(frames, &target, *len);
                    // An element entry spelled as a byte
                    // displacement over a byte-denominated
                    // root (a buffer pointer advanced by a
                    // byte count before a raw-parts slice
                    // formation over it) denotes the same
                    // element position an index step does:
                    // the sibling walk's per-element reads
                    // compose the access's index over the
                    // displaced position, which the
                    // projection composition folds back into
                    // the root's element denomination.
                    let displaced_entry =
                        self.displaced_byte_entry(frames, &target);
                    if !sparse_target
                        && !direct_target
                        && (target_ends_at_element(&target) || displaced_entry)
                        && self.sibling_span_fits(frames, &target, *len)
                    {
                        let mut elems = Vec::with_capacity(*len as usize);
                        for i in 0..(*len as usize) {
                            elems.push(self.read_seq_at(frames, &target, i)?);
                        }
                        let elems = SliceElems::Values(Cow::Owned(elems));
                        let elems = match self.seq_snapshot_key(frames, value) {
                            Some((frame_pos, local, path)) => elems.with_rescue(
                                |elems| {
                                    self.rescue_elided_snapshot(
                                        &frames[frame_pos],
                                        local,
                                        &path,
                                        elems,
                                    )
                                },
                            ),
                            None => elems,
                        };
                        return Ok((elems, *len));
                    }
                    // A base ending in an element-entry suffix
                    // denotes one entered element of its
                    // container; the slice's elements are the
                    // container's elements from that index on,
                    // each entered the same way.
                    if let Some(elems) =
                        self.entered_sequence_elements(frames, &target, *len)?
                    {
                        return Ok((elems, *len));
                    }
                    // A base denoting the slice's one element
                    // itself (the `slice::from_ref` /
                    // `slice::from_mut` formation over an ADT
                    // element): the target's value is the
                    // element, not an element sequence, and
                    // the ordinary element reading below would
                    // hand the element's own fields out as the
                    // slice's elements. The judgement is the
                    // target's declared type, stepped along
                    // its projection: it names the element
                    // type itself (an ADT that is not a
                    // `Vec`), and the value at the target fits
                    // that type's recorded shape.
                    if *len == 1 {
                        let projection = match &target {
                            Resolved::Place { projection, .. }
                            | Resolved::Static { projection, .. }
                            | Resolved::Alloc { projection, .. }
                            | Resolved::Value(_, projection) => {
                                projection.clone()
                            }
                        };
                        if let Some(ty) = self.target_denoted_ty(
                            frames,
                            &target,
                            &projection,
                        ) {
                            if matches!(ty, Ty::Adt(_))
                                && !crate::interp::is_vec_adt_ty(&ty)
                            {
                                if let Ok(value) =
                                    self.read_resolved(frames, &target)
                                {
                                    if matches!(value, Value::Enum { .. })
                                        && crate::builtins::vec_real_aggregate_parts(
                                            &value,
                                        )
                                        .is_none()
                                        && crate::interp::value_matches_adt_shape(
                                            self.program(),
                                            &value,
                                            &ty,
                                            0,
                                        )
                                    {
                                        return Ok((
                                            SliceElems::Values(Cow::Owned(
                                                vec![value],
                                            )),
                                            1,
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
                // A fat pointer whose base denotes no storage
                // at all (a bare address no allocation or
                // static stands behind -- the dangling pointer
                // a zero-sized buffer's construction forms):
                // its elements were never stored anywhere, so
                // each element slot is the uninitialised slot
                // an elided store leaves; a consumer holding
                // the element type (the elided-store rescue
                // for a place-rooted snapshot, the drop glue's
                // elided plans) supplies the type's single
                // value from the slot, exactly as for an elided
                // store into materialised storage.
                // The base must be the canonical dangling
                // address -- the element alignment itself, the
                // address this memory model serves every
                // zero-sized allocation (see
                // `GuestAllocator::zst_dangling`) -- for the
                // reading above to take the length word as a
                // count of stored-nowhere elements. A bare
                // address of any other shape denoting no
                // storage is not a construction snapshot: the
                // fat pointer was decoded from bytes no
                // construction wrote (an invalid value
                // `mem::uninitialized` leaves behind, above
                // all), its length word is the same unvalidated
                // data as its base, and the reading declines to
                // the resolution below, which reports it as the
                // error it is.
                if let Value::Ref(RefTarget::Address(addr)) = &**base {
                    if addr.is_power_of_two()
                        && self.deref_value(frames, base).is_err()
                    {
                        let elems = vec![Value::Uninit; *len as usize];
                        return Ok((
                            SliceElems::Values(Cow::Owned(elems)),
                            *len,
                        ));
                    }
                }
                let base = self.resolve_ref(frames, base)?;
                // A fat pointer of length 1 over a scalar
                // pointee (a `Box<T>` allocation reinterpreted
                // as a `[T; 1]` by `Box::into_boxed_slice`, a
                // one-element `from_raw_parts` over a scalar):
                // the scalar is the slice's one element (the
                // one-element view `unsized_tail_len` names).
                let elems = match &*base {
                    Value::Bool(_)
                    | Value::Int(_)
                    | Value::Uint(_)
                    | Value::Float(_)
                    | Value::Float128(_)
                        if *len == 1 =>
                    {
                        SliceElems::Values(Cow::Owned(vec![base.into_owned()]))
                    }
                    // A base that resolves to a fat pointer
                    // itself (a reborrow of a stored slice
                    // value -- the shape the `&self.inner`
                    // bodies, `as_encoded_bytes` above all,
                    // produce over a stored `&OsStr`): the
                    // outer pointer denotes the inner slice's
                    // elements, so read them through the inner
                    // pointer's own element reading, truncated
                    // to the outer length as the plain reading
                    // below truncates.
                    Value::FatRef { .. } => {
                        let (inner, _) = self.slice_elements(frames, base.as_ref())?;
                        SliceElems::Values(Cow::Owned(inner)).truncated(*len as usize)
                    }
                    // A base that resolves to a vector in
                    // its real aggregate form (see
                    // `real_form_vec_elems`): its elements
                    // are its buffer's, not its bookkeeping
                    // fields'.
                    Value::Enum { .. }
                        if crate::builtins::vec_real_aggregate_parts(&base)
                            .is_some() =>
                    {
                        match self
                            .real_form_vec_elems(frames, &base)
                            .or_else(|| {
                                self.snapshot_buffer_vec_elems(frames, &base)
                            })
                        {
                            Some(elems) => {
                                elems.truncated(*len as usize)
                            }
                            None => elements_of(base)?
                                .truncated(*len as usize),
                        }
                    }
                    _ => elements_of(base)?.truncated(*len as usize),
                };
                let elems = match self.seq_snapshot_key(frames, value) {
                    Some((frame_pos, local, path)) => elems.with_rescue(|elems| {
                        self.rescue_elided_snapshot(
                            &frames[frame_pos],
                            local,
                            &path,
                            elems,
                        )
                    }),
                    None => elems,
                };
                Ok((elems, *len))
            }
            _ => {
                let resolved = self.resolve_ref(frames, value)?;
                // A value that is a vector in its real
                // aggregate form (see `real_form_vec_elems`):
                // its elements are its buffer's, not its
                // bookkeeping fields'.
                let elems = match self
                    .real_form_vec_elems(frames, &resolved)
                    .or_else(|| {
                        self.snapshot_buffer_vec_elems(frames, &resolved)
                    })
                {
                    Some(elems) => elems,
                    None => {
                        // A bare collection wrapper around
                        // the vector (a `String` around its
                        // `Vec`): the elements are the
                        // wrapped vector's, reached by
                        // unwrapping transparent one-field
                        // layers until one of them is the
                        // vector itself.
                        let mut cur: &Value = &resolved;
                        let mut found = None;
                        loop {
                            match cur {
                                Value::Enum { fields, .. }
                                    if fields.len() == 1 =>
                                {
                                    cur = &fields[0];
                                }
                                Value::Tuple(items)
                                    if items.len() == 1 =>
                                {
                                    cur = &items[0];
                                }
                                _ => break,
                            }
                            if let Some(elems) = self
                                .real_form_vec_elems(frames, cur)
                                .or_else(|| {
                                    self.snapshot_buffer_vec_elems(
                                        frames, cur,
                                    )
                                })
                            {
                                found = Some(elems);
                                break;
                            }
                        }
                        match found {
                            Some(elems) => elems,
                            None => elements_of(resolved)?,
                        }
                    }
                };
                let len = elems.len() as u128;
                let elems = match self.seq_snapshot_key(frames, value) {
                    Some((frame_pos, local, path)) => elems.with_rescue(|elems| {
                        self.rescue_elided_snapshot(
                            &frames[frame_pos],
                            local,
                            &path,
                            elems,
                        )
                    }),
                    None => elems,
                };
                Ok((elems, len))
            }
        }
    }

    /// `Index::index` with a range argument: the sub-slice of the
    /// receiver between the range's bounds, with core's own panic
    /// messages for out-of-range bounds. The result is a fat
    /// reference aliasing the receiver's storage when the
    /// receiver is backed by live storage (see
    /// [`range_view_base`]), and a fat reference over a
    /// materialised copy of the sub-slice's elements when it is
    /// not (reads through the copy are exact; it has no storage
    /// to alias) — or, when the range runs past a sparse
    /// receiver's stored elements, over the sparse form of the
    /// range (see `Value::SparseVec`). A `str` receiver yields
    /// the sub-string, with char-boundary checks as in core.
    /// Whether a target ending in an element-entry suffix
    /// denotes its container's elements entered by the suffix
    /// (the transparent-wrapper pointer cast reading), as
    /// opposed to a sequence the base denotes directly through
    /// a genuine field step — a slice over an element's array
    /// field ends in the same projection shape, and there the
    /// field step is the sequence's own storage. The cast
    /// reading is declared only when both judgements agree: the
    /// container's span from the suffix's index covers the fat
    /// length, and the target's own value is not itself a
    /// sequence of exactly the fat length (the direct reading's
    /// shape). Any shape this cannot judge answers no, keeping
    /// the plain reading.
    pub(super) fn entry_suffix_denotes_elements(
        &self,
        frames: &[Frame],
        target: &Resolved,
        fat_len: u128,
    ) -> bool {
        let projection = match target {
            Resolved::Place { projection, .. }
            | Resolved::Static { projection, .. }
            | Resolved::Alloc { projection, .. }
            | Resolved::Value(_, projection) => projection,
        };
        let Some((container_proj, start, _)) = element_entry_suffix(projection) else {
            return false;
        };
        self.entry_denotes_elements(frames, target, &container_proj, start, fat_len)
    }

    /// The judgement under [`entry_suffix_denotes_elements`],
    /// over an explicit split of the base's projection into
    /// the container the entry sits in and the entry's index:
    /// the container holds at least `start + fat_len`
    /// elements, and the entered value is not itself the
    /// sequence of the fat length (the direct reading's
    /// shape, where the entry enters the sequence value
    /// rather than one of its elements).
    fn entry_denotes_elements(
        &self,
        frames: &[Frame],
        target: &Resolved,
        container_proj: &[RefProj],
        start: usize,
        fat_len: u128,
    ) -> bool {
        let container = resolved_with_projection(target, container_proj.to_vec());
        let Ok(container) = self.read_resolved(frames, &container) else {
            return false;
        };
        let Some(count) = container.len() else {
            return false;
        };
        if start as u128 + fat_len > count {
            return false;
        }
        let Ok(value) = self.read_resolved(frames, target) else {
            return false;
        };
        // A target value that is itself a sequence of exactly
        // the fat length is the direct reading's shape. A
        // buffer-header container does not except its entry
        // from this judgement: an element that is itself a
        // sequence of the fat length (a `Vec` row of a
        // `Vec<Vec<T>>` whose length coincides with the
        // window's, an array element of the window's length)
        // is the sequence a window over the entry cuts, and
        // serving it as one of the container buffer's
        // elements composes the window over the container
        // instead -- the range windows over a nested row
        // showed the composed window's elements under the
        // element type. The span an array-typed read over an
        // entry denotes is `array_span_over_entry`'s own
        // judgement, not this one's.
        let target_is_the_sequence = matches!(
            value,
            Value::Tuple(_)
                | Value::Enum { .. }
                | Value::SparseVec { .. }
                | Value::ByteVec { .. }
                | Value::Bytes(_)
                | Value::Str(_)
        ) && value.len() == Some(fat_len);
        !target_is_the_sequence
    }

    /// Whether a fat pointer of length `fat_len` whose base
    /// resolves to `target` denotes the span of elements from
    /// the element the base denotes on, rather than that
    /// element itself: the base ends at an element position --
    /// an index step last, or an element-entry suffix (wrapper
    /// field steps after the index step: the shape a
    /// transparent-wrapper subslice formation leaves, a `CStr`
    /// range index above all) that
    /// [`Self::entry_suffix_denotes_elements`] judges to
    /// denote the container's elements. A consumer that would
    /// resolve such a base to the entered element reads a span
    /// of any length as its first element alone, so consumers
    /// that judge a base by the shape it denotes consult this
    /// reading before following or claiming the base.
    pub(super) fn base_denotes_element_span(
        &self,
        frames: &[Frame],
        target: &Resolved,
        fat_len: u128,
    ) -> bool {
        target_ends_at_element(target)
            || self.displaced_byte_entry(frames, target)
            || self.entry_suffix_denotes_elements(frames, target, fat_len)
    }

    /// Whether a resolved target denotes an element position
    /// spelled as a byte displacement over a byte-denominated
    /// root (a buffer pointer advanced by a byte count before
    /// a raw-parts slice formation over it): the same element
    /// position an index step denotes, in the byte
    /// denomination the pointer arithmetic recorded. The
    /// slice element walk reads such a base's elements from
    /// the displaced position (see the `displaced_entry`
    /// branch of the fat-pointer element reading), so a fat
    /// pointer over the target denotes the span from that
    /// position on, not the byte sitting there.
    pub(super) fn displaced_byte_entry(
        &self,
        frames: &[Frame],
        target: &Resolved,
    ) -> bool {
        let projection = match target {
            Resolved::Place { projection, .. }
            | Resolved::Static { projection, .. }
            | Resolved::Alloc { projection, .. } => projection,
            _ => return false,
        };
        if !matches!(projection.last(), Some(RefProj::ByteOffset(_))) {
            return false;
        }
        match target {
            // An allocation root carries no local size
            // record: its byte denomination is the stored
            // value's own form (a byte string is a byte
            // sequence by construction) or the element
            // block's recorded width.
            Resolved::Alloc { id, .. } => {
                self.elem_block_elem_size(*id) == Some(1)
                    || matches!(
                        self.alloc_value(*id),
                        Some(
                            Value::Bytes(_)
                                | Value::ByteVec { .. }
                                | Value::Str(_)
                        )
                    )
            }
            _ => self.place_root_elem_size(frames, target) == Some(1),
        }
    }

    /// The elements a fat pointer denotes when its base target
    /// ends in an element-entry suffix (see
    /// [`element_entry_suffix`]): the elements of the container
    /// the base sits in, from the suffix's index on, each entered
    /// by the suffix's field steps — the reading the base's own
    /// value (the first entered element alone) cannot give.
    /// `Ok(None)` when the base does not have that shape, or its
    /// container is not a sequence the entry can be distributed
    /// over (the caller keeps its plain reading). The containers
    /// the entry distributes over are the aggregate forms and
    /// the byte-string forms.
    fn entered_sequence_elements(
        &self,
        frames: &[Frame],
        target: &Resolved,
        len: u128,
    ) -> InterpResult<Option<SliceElems<'static>>> {
        let projection = match target {
            Resolved::Place { projection, .. }
            | Resolved::Static { projection, .. }
            | Resolved::Alloc { projection, .. }
            | Resolved::Value(_, projection) => projection,
        };
        let Some((container_proj, start, entry)) = element_entry_suffix(projection) else {
            return Ok(None);
        };
        if !self.entry_suffix_denotes_elements(frames, target, len) {
            return Ok(None);
        }
        let container = resolved_with_projection(target, container_proj);
        let Ok(value) = self.read_resolved(frames, &container) else {
            return Ok(None);
        };
        let want = usize::try_from(len).unwrap_or(usize::MAX);
        match value {
            Value::Tuple(items) => {
                if items.len() < start || items.len() - start < want {
                    return Ok(None);
                }
                let mut out = Vec::with_capacity(want);
                for item in &items[start..start + want] {
                    out.push(project_value(
                        item.clone(),
                        &entry,
                        "slice elements",
                        "fat pointer base",
                    )?);
                }
                Ok(Some(SliceElems::Values(Cow::Owned(out))))
            }
            Value::SparseVec { elems, .. } => {
                let mut stored = Vec::new();
                for elem in elems.iter().skip(start).take(want) {
                    stored.push(project_value(
                        elem.clone(),
                        &entry,
                        "slice elements",
                        "fat pointer base",
                    )?);
                }
                Ok(Some(SliceElems::Sparse {
                    stored: Cow::Owned(stored),
                    len: want,
                }))
            }
            // A byte-string container (the storage form a
            // boxed byte sequence takes): its elements are its
            // bytes, each entered by the suffix's field steps
            // as the aggregate containers' elements are.
            Value::Bytes(bytes) => {
                entered_byte_elements(&bytes, start, want, &entry)
            }
            Value::Str(text) => {
                entered_byte_elements(text.as_bytes(), start, want, &entry)
            }
            _ => Ok(None),
        }
    }

    pub(super) fn index_range(
        &self,
        frames: &[Frame],
        name: &str,
        receiver: &Value,
        index: &Value,
        idx_tag: &str,
        self_tag: &str,
    ) -> InterpResult<Value> {
        // The bounds as stored in the range value: `Range` and
        // `RangeInclusive` carry [start, end], `RangeFrom` [start],
        // `RangeTo` / `RangeToInclusive` [end], `RangeFull` none
        // (it arrives as the unit value).
        let fields: &[Value] = match index {
            Value::Unit => &[],
            Value::Enum { fields, .. } => fields,
            Value::Tuple(fields) => fields,
            other => {
                return Err(InterpError::type_mismatch(
                    format!("builtin {name}"),
                    "range index value",
                    other.kind_name(),
                ))
            }
        };
        let bound = |i: usize| -> InterpResult<usize> {
            match fields.get(i) {
                Some(v) => expect_index(v, name),
                None => Err(InterpError::type_mismatch(
                    format!("builtin {name}"),
                    "range index value with bounds",
                    index.kind_name(),
                )),
            }
        };
        let kind = if idx_tag.contains("RangeFull") {
            RangeKindForIndex::Full
        } else if idx_tag.contains("RangeToInclusive") {
            RangeKindForIndex::ToInclusive
        } else if idx_tag.contains("RangeInclusive") {
            RangeKindForIndex::Inclusive
        } else if idx_tag.contains("RangeFrom") {
            RangeKindForIndex::From
        } else if idx_tag.contains("RangeTo") {
            RangeKindForIndex::To
        } else {
            RangeKindForIndex::Range
        };
        // Resolve the receiver's length first: for a `str` the
        // length is in bytes, as range indices on strings are byte
        // indices.
        let resolved = self.resolve_value(frames, receiver)?;
        // The `str` shortcut below serves a receiver whose
        // indexed type is a string (`str`, `String`): its
        // result is a `str` value. A byte slice backed by
        // string storage (`String::as_bytes`, `str::as_bytes`)
        // resolves to the same `Str` value, but its indexed
        // type is `[u8]`, and its result must stay a fat
        // reference over the storage -- handing it the
        // detached substring value priced every window over
        // it as an unrelated allocation, which guests
        // measuring distances inside the buffer (serde_json's
        // string scanner over the slice's `chunks_exact`)
        // cannot survive. With no Self tag to judge by, the
        // historical reading stands.
        let string_self = self_tag.is_empty()
            || self_tag == "str"
            || self_tag.ends_with("string::String");
        if string_self {
            if let Value::Str(text) = &resolved {
            // A `str` range is judged by core's own
            // `slice_error_fail`, not the slice wording: take
            // the raw extent and let its branch order speak.
            let len = text.len();
            let (start, end) = range_extent(&kind, &bound, len)?;
            return match text.get(start..end) {
                Some(sub) => Ok(Value::Str(sub.to_string())),
                None => Err(InterpError::panic(slice_error_fail_message(
                    text, start, end,
                ))),
            };
            }
        }
        // A vector in the real aggregate form (see
        // `vec_real_aggregate_parts`): the window is over the
        // buffer allocation's bytes, not over the aggregate's
        // two fields -- the bounds come from the recorded
        // length and the window base is the buffer reference
        // with a sub-slice step, so reads through the window
        // alias the stored bytes without materialising them.
        // The receiver is the vector place reference itself
        // or the fat reference its deref produced over it.
        let real_form_pointee = match receiver {
            Value::FatRef { base, .. } => self.resolve_value(frames, base).ok(),
            _ => self
                .deref_value(frames, receiver)
                .and_then(|target| self.read_resolved(frames, &target))
                .ok(),
        }
        .and_then(|pointee| match pointee {
            // The receiver may denote the vector through the
            // fat reference its deref produced (a reference to
            // a deref temporary): resolve one step further to
            // the vector value itself.
            Value::FatRef { ref base, .. } => self.resolve_value(frames, base).ok(),
            other => Some(other),
        });
        let real_form_window = real_form_pointee.as_ref().and_then(|base| {
            let (_, len) = crate::builtins::vec_real_aggregate_parts(base)?;
            let buf = Self::real_vec_buffer_ptr(base)?;
            let (id, projection) = match buf {
                Value::Ref(RefTarget::Alloc { id, projection }) => {
                    (id, projection)
                }
                Value::FatRef { base: inner, .. } => match *inner {
                    Value::Ref(RefTarget::Alloc { id, projection }) => {
                        (id, projection)
                    }
                    _ => return None,
                },
                _ => return None,
            };
            Some((id, projection, len))
        });
        if let Some((id, mut projection, len)) = real_form_window {
            let (start, end) = range_bounds(&kind, &bound, len as usize)?;
            projection.push(RefProj::Subslice {
                offset: start,
                len: end - start,
            });
            return Ok(Value::FatRef {
                base: Box::new(Value::Ref(RefTarget::Alloc {
                    id,
                    projection,
                })),
                len: (end - start) as u128,
            });
        }
        let (elems, len) = self.slice_elements_ref(frames, receiver)?;
        let len = usize::try_from(len).unwrap_or(usize::MAX);
        let (start, end) = range_bounds(&kind, &bound, len)?;
        let sub_len = end - start;
        // A receiver backed by live storage yields a fat
        // reference aliasing that storage, formed exactly as
        // `index_range_mut` forms its result, so that
        // interior-mutability writes through the sub-slice land
        // in the source storage and later source writes are read
        // through the sub-slice. Only a receiver with no live
        // storage behind it keeps the materialised copy below.
        if let Some(base) =
            self.range_view_base(frames, receiver, start, sub_len, len, name)?
        {
            return Ok(Value::FatRef {
                base: Box::new(base),
                len: sub_len as u128,
            });
        }
        Ok(Value::FatRef {
            base: Box::new(elems.sub_snapshot(start, end)),
            len: sub_len as u128,
        })
    }

    /// A sub-slice value over `part`, the elements of
    /// `receiver` starting at `start`: denominated as a
    /// window over the receiver itself whenever the receiver
    /// has a root a window can denominate over (see
    /// [`range_view_base`]), so the part and the whole price
    /// as one allocation and address arithmetic between them
    /// (pointer differences, `offset_from`, casts to integer)
    /// observes the true displacement. Only a receiver with
    /// no such root keeps the materialised snapshot of the
    /// part's elements, the form whose base is the element
    /// tuple itself; a snapshot prices as an unrelated
    /// allocation, which guests measuring distances inside
    /// one buffer (serde_json's string scanner over
    /// `chunks_exact` is one) cannot survive.
    pub(super) fn window_or_snapshot(
        &self,
        frames: &[Frame],
        receiver: &Value,
        start: usize,
        part: &[Value],
        receiver_len: usize,
        name: &str,
    ) -> InterpResult<Value> {
        if let Some(base) = self.range_view_base(
            frames,
            receiver,
            start,
            part.len(),
            receiver_len,
            name,
        )? {
            return Ok(Value::FatRef {
                base: Box::new(base),
                len: part.len() as u128,
            });
        }
        Ok(Value::FatRef {
            base: Box::new(Value::Tuple(part.to_vec())),
            len: part.len() as u128,
        })
    }

    /// The base for a shared range window over a receiver with
    /// live storage behind it: [`windowed_base`] over the
    /// receiver reference itself (a plain reference receiver) or
    /// over a fat receiver's base reference. `Ok(None)` when the
    /// receiver has no live storage to alias: a fat base that is
    /// not a reference, a reference to a constant aggregate or
    /// another target without storage a subslice step can
    /// window. Storage held in the sparse form aliases like
    /// any other live storage: the projectors' `Subslice` arms
    /// cover `Value::SparseVec`.
    pub(super) fn range_view_base(
        &self,
        frames: &[Frame],
        receiver: &Value,
        start: usize,
        sub_len: usize,
        receiver_len: usize,
        name: &str,
    ) -> InterpResult<Option<Value>> {
        // A receiver that is the aggregate value itself,
        // with no reference form around it (a byte-array
        // constant materialises as its byte value, and the
        // claim hands that value over directly): the window
        // denotes a position in the value, rooted exactly
        // as the fat-rooted case below roots its window --
        // the value entered by the subslice step -- so the
        // window prices as the value's own address plus the
        // displacement, the same root the whole value's
        // data pointer prices from. Returning no base here
        // fell back to a snapshot of the window's elements,
        // which priced the part and the whole as unrelated
        // allocations.
        if !matches!(receiver, Value::Ref(_) | Value::FatRef { .. })
            && sequence_view_value(receiver)
        {
            let root = Value::Ref(RefTarget::value(receiver.clone()));
            return Ok(Some(subslice_ref(&root, start, sub_len, name)?));
        }
        let base = match receiver {
            Value::Ref(_) => receiver,
            Value::FatRef { base, .. } if matches!(&**base, Value::Ref(_)) => {
                base.as_ref()
            }
            // A fat receiver whose base is the aggregate
            // itself (a slice constant's form): no reference
            // base exists, and the value-rooted window below
            // is formed over the receiver itself.
            Value::FatRef { .. } => receiver,
            _ => return Ok(None),
        };
        let live = matches!(
            base,
            Value::Ref(
                RefTarget::Place { .. }
                    | RefTarget::Static { .. }
                    | RefTarget::Alloc { .. }
            )
        );
        if live {
            return Ok(Some(self.windowed_base(
                frames,
                base,
                start,
                sub_len,
                receiver_len,
                name,
            )?));
        }
        // A receiver rooted in a value tree (a fat base that
        // is the aggregate itself, or a reference to a
        // constant aggregate) has no live storage to alias,
        // but the window still denotes a position in the
        // parent value: the base is the parent entered by
        // the subslice step, the spelling `subslice_ref`
        // gives a `Value` target, so reads through the
        // window read the parent's elements at the offset,
        // writes through it are refused as for any
        // constant, and the window prices as the parent's
        // address plus the displacement. Materialising a
        // copy of the window's elements instead priced the
        // part and the whole as unrelated allocations.
        if let Value::Ref(RefTarget::Value(parent, _)) = base {
            if sequence_view_value(parent) {
                return Ok(Some(self.windowed_base(
                    frames,
                    base,
                    start,
                    sub_len,
                    receiver_len,
                    name,
                )?));
            }
        }
        if let Value::FatRef { base: fat_base, .. } = receiver {
            if sequence_view_value(fat_base) {
                // The window's root is the fat reference's
                // aggregate base itself, not the fat value:
                // the whole slice's data pointer prices from
                // its base (a fat pointer flattens to its
                // base's address), so a window rooted at the
                // fat value interned as a different constant
                // than the base and priced the part and the
                // whole as unrelated allocations -- the
                // failure serde_json's string scanner hits
                // over a constant string's bytes, whose slice
                // is a fat reference over the constant's
                // element tuple.
                let root = Value::Ref(RefTarget::value(fat_base.as_ref().clone()));
                return Ok(Some(subslice_ref(&root, start, sub_len, name)?));
            }
        }
        Ok(None)
    }

    /// `IndexMut::index_mut` with a range argument: the mutable
    /// sub-slice of the receiver between the range's bounds, with
    /// core's own panic messages for out-of-range bounds (via
    /// [`range_bounds`], as for the shared `Index`). The result is
    /// a fat reference aliasing the receiver's storage: its base
    /// is the receiver reference with a resolved
    /// `RefProj::Subslice` step appended (the step carries the
    /// range's offset, which is what makes a range starting above
    /// zero expressible), over the receiver reference itself for a
    /// place/static receiver and over the same base for a fat
    /// receiver. A fat receiver whose base is a materialised copy
    /// has no storage to alias and stays explicitly unsupported.
    /// The base reference for a range window over a slice
    /// receiver: normally the base with a subslice step
    /// appended (see `subslice_ref`). A base ending in an
    /// element-entry suffix that denotes its container's
    /// elements (see `entry_suffix_denotes_elements`) windows
    /// the container instead: the entry index advances by the
    /// window's start and no subslice step is appended — a
    /// subslice step after the entry steps would window the
    /// first entered element rather than the sequence.
    /// Whether the container a base's element entry sits
    /// in (the base's projection up to `container_proj`)
    /// is a buffer header -- a `Vec` or a `String` -- whose
    /// elements live in the buffer it heads rather than in
    /// the place's own storage. Judged by the container's
    /// stepped type, the one denomination fact the value
    /// shapes cannot give (a modelled vector's fields are
    /// its elements, a real one's are its header parts,
    /// and a plain aggregate shares the first shape).
    fn container_is_buffer_header(
        &self,
        frames: &[Frame],
        base: &Value,
        container_proj: &[RefProj],
    ) -> bool {
        let root: Option<crate::ir::Ty> = match base {
            Value::Ref(RefTarget::Place {
                frame, local, ..
            }) => {
                let Ok(frame_pos) = self.frame_pos(frames, *frame) else {
                    return false;
                };
                let Some(frame) = frames.get(frame_pos) else {
                    return false;
                };
                self.program()
                    .get(&frame.func)
                    .and_then(|body| {
                        body.local_ty(crate::ir::Local(*local))
                    })
                    .cloned()
            }
            Value::Ref(RefTarget::Static { name, .. }) => {
                self.static_ty(name)
            }
            Value::Ref(RefTarget::Alloc { id, .. }) => {
                self.alloc_ty(*id)
            }
            _ => None,
        };
        let Some(ty) = crate::interp::step_ty_across(
            Some(self.program()),
            root,
            container_proj,
        ) else {
            return false;
        };
        if crate::interp::is_vec_adt_ty(&ty) {
            return true;
        }
        matches!(
            &ty,
            crate::ir::Ty::Adt(name)
                if name == "alloc::string::String"
                    || name == "std::string::String"
        )
    }

    fn windowed_base(
        &self,
        frames: &[Frame],
        base: &Value,
        start: usize,
        sub_len: usize,
        receiver_len: usize,
        name: &str,
    ) -> InterpResult<Value> {
        if let Value::Ref(target_ref) = base {
            let projection = match target_ref {
                RefTarget::Place { projection, .. }
                | RefTarget::Static { projection, .. }
                | RefTarget::Alloc { projection, .. }
                | RefTarget::Value(_, projection) => Some(projection),
                _ => None,
            };
            if let Some(projection) = projection {
                if element_entry_suffix(projection).is_some() {
                if let Ok(target) = self.deref_value(frames, base) {
                    if self.entry_suffix_denotes_elements(
                        frames,
                        &target,
                        receiver_len as u128,
                    ) {
                        if let Some(projection) =
                            advance_entry_projection(projection, start)
                        {
                            return Ok(ref_with_projection(base, projection));
                        }
                    }
                }
            }
                // A base ending in a bare element entry (an
                // index step with no field steps after it):
                // the shape raw-pointer arithmetic into a
                // place-held sequence leaves a fat pointer's
                // base in -- the converted `chunks_exact`
                // constructor's `split_at`, built on pointer
                // adds, leaves its stored slices in it. The
                // entry denotes the fat reference's first
                // element inside the container the prefix
                // denotes, so the window advances the entry
                // exactly as the field-entered shape above:
                // appending a subslice step after the entry
                // would window the entered element (a scalar,
                // for an element slice) rather than the
                // sequence, and priced the part as an
                // unrelated allocation. The judgement is the
                // shared one over the bare split; a base
                // whose entered value is itself the sequence
                // (a row of a nested structure) is not this
                // shape and keeps the subslice composition.
                if let Some(RefProj::Index(first)) = projection.last() {
                    let first = *first;
                    if let Ok(target) = self.deref_value(frames, base) {
                        let container_proj =
                            &projection[..projection.len() - 1];
                        if self.entry_denotes_elements(
                            frames,
                            &target,
                            container_proj,
                            first,
                            receiver_len as u128,
                        ) {
                            // A container that is a vector or
                            // string header: the entry enters
                            // the header's buffer, whose elements
                            // are not the place's own storage,
                            // and the advanced entry target
                            // prices as the header place itself
                            // (the header's address is its
                            // buffer's), so an array read over
                            // the window reads the header value
                            // instead of the buffer's elements.
                            // The window over a header place is
                            // the subslice step over the
                            // container, the denomination the
                            // range windows over such a place
                            // take: compose it over the
                            // container instead of advancing the
                            // entry.
                            if self.container_is_buffer_header(
                                frames,
                                base,
                                container_proj,
                            ) {
                                if let Some(off) = first.checked_add(start) {
                                    let mut windowed =
                                        container_proj.to_vec();
                                    windowed.push(RefProj::Subslice {
                                        offset: off,
                                        len: sub_len,
                                    });
                                    return Ok(ref_with_projection(
                                        base, windowed,
                                    ));
                                }
                            }
                            if let Some(idx) = first.checked_add(start) {
                                let mut advanced = container_proj.to_vec();
                                advanced.push(RefProj::Index(idx));
                                return Ok(ref_with_projection(base, advanced));
                            }
                        }
                    }
                }
            }
        }
        subslice_ref(base, start, sub_len, name)
    }

    pub(super) fn index_range_mut(
        &self,
        frames: &[Frame],
        name: &str,
        receiver: &Value,
        index: &Value,
        idx_tag: &str,
    ) -> InterpResult<Value> {
        // The bounds as stored in the range value, in the same
        // shapes as `index_range`.
        let fields: &[Value] = match index {
            Value::Unit => &[],
            Value::Enum { fields, .. } => fields,
            Value::Tuple(fields) => fields,
            other => {
                return Err(InterpError::type_mismatch(
                    format!("builtin {name}"),
                    "range index value",
                    other.kind_name(),
                ))
            }
        };
        let bound = |i: usize| -> InterpResult<usize> {
            match fields.get(i) {
                Some(v) => expect_index(v, name),
                None => Err(InterpError::type_mismatch(
                    format!("builtin {name}"),
                    "range index value with bounds",
                    index.kind_name(),
                )),
            }
        };
        let kind = if idx_tag.contains("RangeFull") {
            RangeKindForIndex::Full
        } else if idx_tag.contains("RangeToInclusive") {
            RangeKindForIndex::ToInclusive
        } else if idx_tag.contains("RangeInclusive") {
            RangeKindForIndex::Inclusive
        } else if idx_tag.contains("RangeFrom") {
            RangeKindForIndex::From
        } else if idx_tag.contains("RangeTo") {
            RangeKindForIndex::To
        } else {
            RangeKindForIndex::Range
        };
        // A vector in the real aggregate form (see
        // `vec_real_aggregate_parts`): the window is over the
        // buffer allocation's bytes, not over the aggregate's
        // two fields -- the bounds come from the recorded
        // length and the window base is the buffer reference
        // with a sub-slice step, so reads through the window
        // alias the stored bytes without materialising them.
        // The receiver is the vector place reference itself
        // or the fat reference its deref produced over it.
        let real_form_pointee = match receiver {
            Value::FatRef { base, .. } => self.resolve_value(frames, base).ok(),
            _ => self
                .deref_value(frames, receiver)
                .and_then(|target| self.read_resolved(frames, &target))
                .ok(),
        }
        .and_then(|pointee| match pointee {
            // The receiver may denote the vector through the
            // fat reference its deref produced (a reference to
            // a deref temporary): resolve one step further to
            // the vector value itself.
            Value::FatRef { ref base, .. } => self.resolve_value(frames, base).ok(),
            other => Some(other),
        });
        let real_form_window = real_form_pointee.as_ref().and_then(|base| {
            let (_, len) = crate::builtins::vec_real_aggregate_parts(base)?;
            let buf = Self::real_vec_buffer_ptr(base)?;
            let (id, projection) = match buf {
                Value::Ref(RefTarget::Alloc { id, projection }) => {
                    (id, projection)
                }
                Value::FatRef { base: inner, .. } => match *inner {
                    Value::Ref(RefTarget::Alloc { id, projection }) => {
                        (id, projection)
                    }
                    _ => return None,
                },
                _ => return None,
            };
            Some((id, projection, len))
        });
        if let Some((id, mut projection, len)) = real_form_window {
            let (start, end) = range_bounds(&kind, &bound, len as usize)?;
            projection.push(RefProj::Subslice {
                offset: start,
                len: end - start,
            });
            return Ok(Value::FatRef {
                base: Box::new(Value::Ref(RefTarget::Alloc {
                    id,
                    projection,
                })),
                len: (end - start) as u128,
            });
        }
        // The receiver's effective length: a fat receiver's
        // carried length, otherwise the pointed-to value's length.
        let len: usize = match receiver {
            Value::FatRef { len, .. } => usize::try_from(*len).unwrap_or(usize::MAX),
            Value::Ref(_) => {
                let resolved = self.resolve_value(frames, receiver)?;
                if matches!(resolved, Value::Str(_)) {
                    return Err(unsupported(
                        "IndexMut::index_mut with a range on a str is not runtime-supported"
                            .to_string(),
                    ));
                }
                let (_, len) = self.slice_elements(frames, receiver)?;
                usize::try_from(len).unwrap_or(usize::MAX)
            }
            other => {
                return Err(InterpError::type_mismatch(
                    "IndexMut::index_mut",
                    "mutable reference",
                    other.kind_name(),
                ))
            }
        };
        let (start, end) = range_bounds(&kind, &bound, len)?;
        let sub_len = end - start;
        match receiver {
            Value::FatRef { base, .. } => match &**base {
                Value::Ref(_) => {
                    let base = self.windowed_base(frames, base, start, sub_len, len, name)?;
                    Ok(Value::FatRef {
                        base: Box::new(base),
                        len: sub_len as u128,
                    })
                }
                other => Err(unsupported(format!(
                    "IndexMut::index_mut with a range over a {} base is not runtime-supported (a materialised copy has no storage to alias)",
                    other.kind_name()
                ))),
            },
            Value::Ref(_) => {
                let base = self.windowed_base(frames, receiver, start, sub_len, len, name)?;
                Ok(Value::FatRef {
                    base: Box::new(base),
                    len: sub_len as u128,
                })
            }
            _ => unreachable!("receiver shapes checked above"),
        }
    }

    /// The bytes of the string window a receiver denotes, when
    /// the receiver (behind any number of plain reference
    /// layers) is a fat pointer: the reading
    /// [`Self::byte_slice_of_fat_ref`] gives, whose length is
    /// the fat pointer's own, so a window over part of a larger
    /// byte storage yields the window's bytes, not the
    /// storage's. `None` for any other receiver shape, and for
    /// a window whose elements are not all bytes.
    fn string_window_bytes(
        &self,
        frames: &[Frame],
        arg: &Value,
    ) -> InterpResult<Option<Vec<u8>>> {
        let mut receiver = self.read_ref_once(frames, arg)?;
        while matches!(receiver, Value::Ref(_)) {
            let next = self.read_ref_once(frames, &receiver)?;
            if next == receiver {
                break;
            }
            receiver = next;
        }
        Ok(match receiver {
            Value::FatRef { .. } => self.byte_slice_of_fat_ref(frames, &receiver),
            _ => None,
        })
    }

    /// `AsRef::as_ref` / `AsMut::as_mut`: the receiver viewed as
    /// the target type, computed from the modelled data (see the
    /// `Builtin::AsRef` note). `generic_args` are the trait's
    /// `[Self, Target]` type arguments. The blanket impls for
    /// `&T` / `&mut T` forward to `T`'s impl, so leading
    /// references are stripped from the self type and the value
    /// resolution below follows them. For the mutable form the
    /// receiver place itself is the viewed storage for the
    /// modelled containers, so the argument reference is returned
    /// unchanged; only `Box` needs its allocation pointer.
    pub(super) fn as_ref_view(
        &self,
        frames: &[Frame],
        generic_args: &[String],
        arg: &Value,
        mutable: bool,
    ) -> InterpResult<Value> {
        let self_ty = generic_args.first().map(String::as_str).unwrap_or("");
        let target_ty = generic_args.get(1).map(String::as_str).unwrap_or("");
        let mut base_ty = self_ty;
        while let Some(rest) = base_ty
            .strip_prefix("&mut ")
            .or_else(|| base_ty.strip_prefix('&'))
        {
            base_ty = rest.trim();
        }
        let what = if mutable { "AsMut::as_mut" } else { "AsRef::as_ref" };
        if mutable {
            match base_ty {
                t if is_string_like_ty(t)
                    || t.starts_with("std::vec::Vec<")
                    || t.starts_with("alloc::vec::Vec<")
                    || t.starts_with('[') =>
                {
                    return Ok(arg.clone());
                }
                t if t.starts_with("std::boxed::Box<") => {
                    let pointee = self.resolve_value(frames, arg)?;
                    if let Value::DynRef { .. } = pointee {
                        return Ok(pointee);
                    }
                    // The box's stored pointer: the single field
                    // of the aggregate a builtin builds, or the
                    // bottom of the field-0 wrapper chain
                    // (`Box` / `Unique` / `NonNull`) a guest body
                    // builds. A fat bottom is the slice view
                    // itself; an allocation pointer is returned
                    // as it stands.
                    let inner = match pointee {
                        Value::Enum { fields, .. } if fields.len() == 1 => {
                            fields.into_iter().next().expect("len checked")
                        }
                        ref value => match layered_wrapper_pointer(value) {
                            Some(ptr) => ptr,
                            None => {
                                return Err(InterpError::type_mismatch(
                                    what,
                                    "boxed value",
                                    value.kind_name(),
                                ));
                            }
                        },
                    };
                    return Ok(match inner {
                        Value::Ref(RefTarget::Alloc { .. }) => inner,
                        Value::FatRef { .. } => inner,
                        other => Value::Ref(RefTarget::value(other)),
                    });
                }
                _ => {
                    return Err(unsupported(format!(
                        "{what} for {self_ty} is not runtime-supported"
                    )));
                }
            }
        }
        let value = self.resolve_value(frames, arg)?;
        // A string view over a window of byte storage — the
        // `char::encode_utf8` result is the shape that reaches
        // here: a fat pointer whose base denotes one element of
        // a byte array and whose length is the encoded length —
        // does not survive the resolution above: following the
        // fat pointer reads the denoted element alone, so the
        // value that arrives is a byte scalar or a one-element
        // tuple, never the window's bytes. Where the resolved
        // form is none of the shapes the string view denominates
        // and the receiver is such a fat pointer, denominate
        // the window's bytes instead, read through the fat
        // pointer itself (its length is the view's length, the
        // reading `os_str_bytes` gives an `&OsStr` argument).
        // A window whose bytes cannot be read that way — a
        // view longer than the backing storage included — keeps
        // the resolved form and the verdict it already produced.
        let window = if is_string_like_ty(base_ty)
            && (target_ty == "[u8]"
                || target_ty == "str"
                || target_ty == "std::ffi::OsStr"
                || target_ty == "std::path::Path"
                || target_ty == base_ty)
            && !matches!(
                value,
                Value::Str(_) | Value::Bytes(_) | Value::Enum { .. }
            ) {
            self.string_window_bytes(frames, arg)?
        } else {
            None
        };
        let view = match window {
            Some(bytes) => {
                let denominated = match String::from_utf8(bytes) {
                    Ok(text) => Value::Str(text),
                    Err(err) => Value::Bytes(err.into_bytes()),
                };
                self.view_value_as(frames, denominated, base_ty, target_ty, what)?
            }
            None => self.view_value_as(frames, value, base_ty, target_ty, what)?,
        };
        // `as_ref` returns a reference: a view that came out as the
        // bare pointee data (an identity view of an aggregate —
        // `Box<T> -> &T`, `Vec<T> -> &Vec<T>`, a self view) must be
        // re-wrapped as a reference to that data, or storing the
        // result fails the destination's `Ref` type check. The fat
        // and string views are already reference-shaped.
        Ok(match view {
            Value::Ref(_)
            | Value::FatRef { .. }
            | Value::DynRef { .. }
            | Value::Str(_)
            | Value::Bytes(_)
            | Value::FnPtr(_)
            | Value::Closure { .. } => view,
            other => Value::Ref(RefTarget::value(other)),
        })
    }

    /// The bytes an owned string-like value denotes in the
    /// forms the pure shape reading in `view_value_as` cannot
    /// reach, read by the accessor for its type: `String`
    /// through `string_from_real_aggregate` (the buffer behind
    /// a reference) or `string_from_element_form` (the element
    /// form whose elements keep the `MaybeUninit` union form
    /// -- the readings `resolve_string` composes), `OsString`
    /// through `os_string_bytes_any`, `PathBuf` through
    /// `path_buf_bytes_any`. Any other type, or a value in any
    /// other form, returns `None` and leaves the caller's
    /// ordinary judgement to stand.
    fn real_form_string_bytes(
        &self,
        frames: &[Frame],
        base_ty: &str,
        value: &Value,
    ) -> InterpResult<Option<Vec<u8>>> {
        match base_ty {
            "std::string::String" | "alloc::string::String" => {
                if let Some(text) =
                    self.string_from_real_aggregate(frames, value)?
                {
                    return Ok(Some(text.into_bytes()));
                }
                if let Value::Enum {
                    variant: 0,
                    fields,
                } = value
                {
                    if fields.len() == 1 {
                        if let Some(text) =
                            self.string_from_element_form(&fields[0])
                        {
                            return Ok(Some(text.into_bytes()));
                        }
                    }
                }
                Ok(None)
            }
            "std::ffi::OsString" | "std::ffi::OsStr" => {
                self.os_string_bytes_any(frames, value)
            }
            "std::path::PathBuf" | "std::path::Path" => {
                self.path_buf_bytes_any(frames, value)
            }
            _ => Ok(None),
        }
    }

    /// The value-level view behind `as_ref_view`: `value` is the
    /// receiver's data (references already followed), `base_ty`
    /// its type, `target_ty` the view's type.
    fn view_value_as(
        &self,
        frames: &[Frame],
        value: Value,
        base_ty: &str,
        target_ty: &str,
        what: &str,
    ) -> InterpResult<Value> {
        // A value still wrapped in a reference (a blanket
        // `&T` layer the type stripping already accounted for):
        // follow it and view the pointee.
        if matches!(
            value,
            Value::Ref(_) | Value::FatRef { .. } | Value::DynRef { .. }
        ) {
            let inner = self.resolve_value(frames, &value)?;
            if inner != value {
                return self.view_value_as(frames, inner, base_ty, target_ty, what);
            }
        }
        if is_string_like_ty(base_ty) {
            if target_ty == "[u8]" {
                return self.string_bytes_ref(frames, &value);
            }
            if target_ty == "str"
                || target_ty == "std::ffi::OsStr"
                || target_ty == "std::path::Path"
                || target_ty == base_ty
            {
                return match value {
                    Value::Str(_) | Value::Bytes(_) => Ok(value),
                    Value::Enum { .. } => {
                        // An owned string-like value in aggregate
                        // form (a `PathBuf` around an `OsString`
                        // around the buffer around the byte
                        // vector, the shape `pathbuf_value`
                        // builds): the view is the byte string at
                        // the bottom of the wrapper chain. The
                        // pure shape reading denominates the
                        // modelled forms; the forms it cannot
                        // reach -- the real aggregate form, whose
                        // buffer sits behind a reference, and a
                        // `String` element form whose elements
                        // keep the `MaybeUninit` union form --
                        // go through the readers that follow
                        // those shapes, as the byte accessors
                        // and the equality comparisons already do.
                        let bytes = match string_aggregate_bytes(&value) {
                            Some(bytes) => Some(bytes),
                            None => {
                                self.real_form_string_bytes(frames, base_ty, &value)?
                            }
                        };
                        match bytes {
                            Some(bytes) => {
                                // A `String`'s view is the string
                                // itself: the consumers of an
                                // `&str` read string data, and a
                                // byte-string view of a `String`
                                // is refused as a string argument
                                // downstream. The OS-string and
                                // path views stay byte strings.
                                if matches!(
                                    base_ty,
                                    "std::string::String" | "alloc::string::String"
                                ) {
                                    if let Ok(text) =
                                        String::from_utf8(bytes.clone())
                                    {
                                        return Ok(Value::Str(text));
                                    }
                                }
                                Ok(Value::Bytes(bytes))
                            }
                            None => Err(InterpError::type_mismatch(
                                what,
                                "string data",
                                value.kind_name(),
                            )),
                        }
                    }
                    other => Err(InterpError::type_mismatch(
                        what,
                        "string data",
                        other.kind_name(),
                    )),
                };
            }
        }
        if base_ty.starts_with("std::vec::Vec<")
            || base_ty.starts_with("alloc::vec::Vec<")
        {
            if target_ty.starts_with('[') {
                // The slice view of a vector: the fat pointer
                // denotes the vector's element sequence, in the
                // shape every slice consumer reads (the element
                // aggregate `boxed_slice_value` builds). A vector
                // in its real aggregate form denotes its elements
                // through its buffer pointer, which the fat
                // pointer then carries directly; a modelled
                // vector is its element list, which becomes the
                // element tuple. Wrapping the vector aggregate
                // itself would leave the fat pointer's base a
                // bare ADT value, which no dereference can follow
                // (the failure `Vec::as_ref` hit on element
                // access, where `len` and iteration still worked
                // because they read the fat pointer itself).
                if let Some((_, real_len)) = vec_real_aggregate_parts(&value) {
                    let ptr = Self::real_vec_buffer_ptr(&value).ok_or_else(|| {
                        unsupported(format!(
                            "{what} for {base_ty}: the vector's buffer pointer is not a reference value"
                        ))
                    })?;
                    return Ok(Value::FatRef {
                        base: Box::new(ptr),
                        len: real_len as u128,
                    });
                }
                let len = value.len().ok_or_else(|| {
                    InterpError::type_mismatch(
                        what,
                        "array value",
                        value.kind_name(),
                    )
                })?;
                let base = match value {
                    Value::Enum { fields, .. } => Value::Tuple(fields),
                    other => other,
                };
                return Ok(Value::FatRef {
                    base: Box::new(base),
                    len,
                });
            }
            if target_ty.starts_with("std::vec::Vec<")
                || target_ty.starts_with("alloc::vec::Vec<")
            {
                return Ok(value);
            }
        }
        if base_ty.starts_with('[') && target_ty.starts_with('[') {
            if !is_slice_tag(base_ty) && is_slice_tag(target_ty) {
                // An array viewed as a slice.
                let len = value.len().ok_or_else(|| {
                    InterpError::type_mismatch(
                        what,
                        "array value",
                        value.kind_name(),
                    )
                })?;
                return Ok(Value::FatRef {
                    base: Box::new(value),
                    len,
                });
            }
            return Ok(value);
        }
        if base_ty.starts_with("std::boxed::Box<") {
            if let Value::DynRef { .. } = value {
                return Ok(value);
            }
            let inner_ty = first_generic_param(base_ty).ok_or_else(|| {
                unsupported(format!("{what} for {base_ty}: no inner type"))
            })?;
            // The box's stored pointer: the single field of
            // the aggregate a builtin builds, or the bottom of
            // the field-0 wrapper chain (`Box` / `Unique` /
            // `NonNull`) a guest body builds — the shape
            // `Box::into_boxed_slice`'s body leaves behind.
            let field = match value {
                Value::Enum { fields, .. } if fields.len() == 1 => {
                    fields.into_iter().next().expect("len checked")
                }
                ref value => match layered_wrapper_pointer(value) {
                    Some(ptr) => ptr,
                    None => {
                        return Err(InterpError::type_mismatch(
                            what,
                            "boxed value",
                            value.kind_name(),
                        ));
                    }
                },
            };
            if target_ty == inner_ty {
                // The view is the pointee itself: the result is
                // a reference to the box's storage, not the
                // pointee value. The box field already is that
                // reference (the allocation pointer, or the fat
                // pointer that is the slice view itself); a
                // non-reference field is resolved and re-wrapped
                // as a value reference.
                return Ok(match field {
                    Value::Ref(_) | Value::FatRef { .. } | Value::DynRef { .. } => {
                        field
                    }
                    other => {
                        let pointee = self.resolve_value(frames, &other)?;
                        Value::Ref(RefTarget::value(pointee))
                    }
                });
            }
            let pointee = self.resolve_value(frames, &field)?;
            return self.view_value_as(frames, pointee, &inner_ty, target_ty, what);
        }
        if base_ty.starts_with("std::rc::Rc<")
            || base_ty.starts_with("std::sync::Arc<")
        {
            if let Value::DynRef { .. } = value {
                return Ok(value);
            }
            let inner_ty = first_generic_param(base_ty).ok_or_else(|| {
                unsupported(format!("{what} for {base_ty}: no inner type"))
            })?;
            return match rc_handle_id(&value) {
                Some(id) => {
                    let pointee = self.read_resolved(
                        frames,
                        &Resolved::Alloc {
                            id,
                            projection: self
                                .rc_pointee_projection(&value)
                                .expect("handle checked"),
                        },
                    )?;
                    self.view_value_as(frames, pointee, &inner_ty, target_ty, what)
                }
                None => Err(InterpError::type_mismatch(
                    what,
                    "a reference-counted handle",
                    value.kind_name(),
                )),
            };
        }
        if base_ty.starts_with("std::borrow::Cow<") {
            let inner_ty = last_generic_param(base_ty).ok_or_else(|| {
                unsupported(format!("{what} for {base_ty}: no inner type"))
            })?;
            return match value {
                Value::Enum { fields, .. } if !fields.is_empty() => {
                    let data = fields.into_iter().next().expect("checked non-empty");
                    self.view_value_as(frames, data, &inner_ty, target_ty, what)
                }
                other => Err(InterpError::type_mismatch(
                    what,
                    "a Cow value",
                    other.kind_name(),
                )),
            };
        }
        // A path component viewed as a path: the
        // component's own bytes are the sub-path it denotes
        // (the root is `/`, `.` and `..` are themselves, a
        // normal component is its name) -- exactly the
        // `AsRef<Path> for Component` body, whose value the
        // `FromIterator` / `Extend` chains for `PathBuf`
        // consume. A prefix component has no such byte
        // form here and keeps the unsupported error (it
        // does not occur on this platform).
        if self.program().mir_std
            && (base_ty == "std::path::Component"
                || base_ty.starts_with("std::path::Component<"))
            && target_ty == "std::path::Path"
        {
            let bytes = match &value {
                Value::Enum { variant: 1, .. } => Some(b"/".to_vec()),
                Value::Enum { variant: 2, .. } => Some(b".".to_vec()),
                Value::Enum { variant: 3, .. } => Some(b"..".to_vec()),
                Value::Enum {
                    variant: 4, fields, ..
                } if fields.len() == 1 => match &fields[0] {
                    Value::Bytes(b) => Some(b.clone()),
                    Value::Str(text) => Some(text.clone().into_bytes()),
                    Value::FatRef { .. } => {
                        self.byte_slice_of_fat_ref(frames, &fields[0])
                    }
                    _ => None,
                },
                _ => None,
            };
            if let Some(bytes) = bytes {
                return Ok(crate::builtins::sub_path_value(&bytes));
            }
        }
        if base_ty == target_ty {
            return Ok(value);
        }
        Err(unsupported(format!(
            "{what} for {base_ty} -> {target_ty} is not runtime-supported"
        )))
    }

    /// The reference formed by appending `steps` to the place
    /// a reference value denotes, when it denotes a live place:
    /// the multi-step form of [`Self::place_projected_ref`].
    pub(super) fn place_projected_ref_steps(
        &self,
        frames: &[Frame],
        arg: &Value,
        steps: &[RefProj],
    ) -> InterpResult<Option<Value>> {
        Ok(match self.deref_value(frames, arg)? {
            Resolved::Place {
                frame_pos,
                local,
                mut projection,
            } => {
                projection.extend(steps.iter().cloned());
                Some(Value::Ref(RefTarget::Place {
                    frame: frames[frame_pos].id,
                    local,
                    projection,
                }))
            }
            Resolved::Static {
                name,
                mut projection,
            } => {
                projection.extend(steps.iter().cloned());
                Some(Value::Ref(RefTarget::Static { name, projection }))
            }
            Resolved::Alloc {
                id,
                mut projection,
            } => {
                projection.extend(steps.iter().cloned());
                Some(Value::Ref(RefTarget::Alloc { id, projection }))
            }
            Resolved::Value(..) => None,
        })
    }

    /// The element form of an array value held in the
    /// model's scalar-backed form (see
    /// [`Self::smallvec_slice`]): a tuple whose first slot is
    /// one scalar carrying the initialised region's bytes and
    /// whose remaining slots are uninitialised. Only scalar
    /// element types pack this way, and only the first `len`
    /// elements are initialised, so the expansion rebuilds
    /// exactly those from the scalar's little-endian storage
    /// bytes and leaves the spare slots uninitialised. Any
    /// other shape is returned unchanged.
    pub(super) fn unpack_scalar_backed_array(
        &self,
        array: &Value,
        elem_tag: &str,
        count: usize,
        len: usize,
    ) -> Value {
        let Value::Tuple(items) = array else {
            return array.clone();
        };
        if items.len() != count || len < 2 || len > count {
            return array.clone();
        }
        if items[1..].iter().any(|item| *item != Value::Uninit) {
            return array.clone();
        }
        let scalar = &items[0];
        if crate::interp::scalar_storage_len(scalar).is_none() {
            return array.clone();
        }
        let Some((elem_size, _)) = self.layout_of(elem_tag) else {
            return array.clone();
        };
        let elem_size = elem_size as usize;
        if elem_size == 0 || len * elem_size > 16 {
            return array.clone();
        }
        let mut out: Vec<Value> = Vec::with_capacity(count);
        for i in 0..len {
            let mut bytes = [0u8; 16];
            for (k, byte) in bytes.iter_mut().take(elem_size).enumerate() {
                match crate::interp::scalar_storage_byte(scalar, i * elem_size + k) {
                    Some(b) => *byte = b,
                    None => return array.clone(),
                }
            }
            match scalar_elem_value(elem_tag, &bytes[..elem_size]) {
                Some(v) => out.push(v),
                None => return array.clone(),
            }
        }
        out.resize(count, Value::Uninit);
        Value::Tuple(out)
    }
}

/// The entered elements of a byte-string container for
/// [`Interpreter::entered_sequence_elements`]: the container's
/// bytes from `start` on, `want` of them, each entered by the
/// suffix's field steps as the aggregate containers' elements
/// are. `Ok(None)` when the container's span from `start` does
/// not cover `want` elements.
fn entered_byte_elements(
    bytes: &[u8],
    start: usize,
    want: usize,
    entry: &[RefProj],
) -> InterpResult<Option<SliceElems<'static>>> {
    if bytes.len() < start || bytes.len() - start < want {
        return Ok(None);
    }
    let mut out = Vec::with_capacity(want);
    for byte in &bytes[start..start + want] {
        out.push(project_value(
            Value::Uint(u128::from(*byte)),
            entry,
            "slice elements",
            "fat pointer base",
        )?);
    }
    Ok(Some(SliceElems::Values(Cow::Owned(out))))
}

/// The elements a slice-like value denotes, borrowed where the
/// element storage is already materialised: aggregate elements
/// lend their storage, while byte/string elements are the bytes
/// themselves (each byte is one element, exactly what
/// [`value_elements`] materialises as an integer).
/// The base position of a pointer whose projection ends
/// in an index-0 step: the same reference with that step
/// removed (the step denotes the storage's first element,
/// which is the base itself). `None` when the pointer
/// carries no such step.
fn ptr_base_position(ptr: &Value) -> Option<Value> {
    fn base(projection: &[RefProj]) -> Option<Vec<RefProj>> {
        match projection.last() {
            Some(RefProj::Index(0)) => {
                Some(projection[..projection.len() - 1].to_vec())
            }
            _ => None,
        }
    }
    match ptr {
        Value::Ref(RefTarget::Place {
            frame,
            local,
            projection,
        }) => Some(Value::Ref(RefTarget::place(
            *frame,
            *local,
            base(projection)?,
        ))),
        Value::Ref(RefTarget::Static { name, projection }) => {
            Some(Value::Ref(RefTarget::Static {
                name: name.clone(),
                projection: base(projection)?,
            }))
        }
        Value::Ref(RefTarget::Alloc { id, projection }) => {
            Some(Value::Ref(RefTarget::Alloc {
                id: *id,
                projection: base(projection)?,
            }))
        }
        Value::Ref(RefTarget::Value(v, projection)) => Some(Value::Ref(
            RefTarget::Value(v.clone(), base(projection)?),
        )),
        _ => None,
    }
}

pub(crate) enum SliceElems<'a> {
    Values(Cow<'a, [Value]>),
    Bytes(Cow<'a, [u8]>),
    /// The stored prefix of a sparse sequence (see
    /// `Value::SparseVec`) together with its declared length:
    /// indices past the prefix read as the uninitialised slot.
    Sparse { stored: Cow<'a, [Value]>, len: usize },
}

impl<'a> SliceElems<'a> {
    /// The number of elements.
    pub(crate) fn len(&self) -> usize {
        match self {
            SliceElems::Values(v) => v.len(),
            SliceElems::Bytes(b) => b.len(),
            SliceElems::Sparse { len, .. } => *len,
        }
    }

    /// The number of elements actually stored: a sparse
    /// sequence's declared length runs past its stored prefix
    /// (see `Value::SparseVec`); every other form stores them
    /// all.
    pub(crate) fn stored_len(&self) -> usize {
        match self {
            SliceElems::Values(v) => v.len(),
            SliceElems::Bytes(b) => b.len(),
            SliceElems::Sparse { stored, .. } => stored.len(),
        }
    }

    /// The element at `idx`, cloned out of the element storage (a
    /// byte element is constructed as an integer).
    pub(crate) fn at(&self, idx: usize) -> Value {
        match self {
            SliceElems::Values(v) => v[idx].clone(),
            SliceElems::Bytes(b) => Value::Uint(b[idx] as u128),
            SliceElems::Sparse { stored, .. } => stored
                .get(idx)
                .cloned()
                .unwrap_or(Value::Uninit),
        }
    }

    /// The element at `idx`, borrowed when it is stored element
    /// storage (a byte element is a constructed temporary).
    pub(crate) fn get(&self, idx: usize) -> Cow<'_, Value> {
        match self {
            SliceElems::Values(v) => Cow::Borrowed(&v[idx]),
            SliceElems::Bytes(b) => Cow::Owned(Value::Uint(b[idx] as u128)),
            SliceElems::Sparse { stored, .. } => match stored.get(idx) {
                Some(v) => Cow::Borrowed(v),
                None => Cow::Owned(Value::Uninit),
            },
        }
    }

    /// Truncate to at most `len` elements (a fat reference's
    /// carried length applied to its base's full element list, as
    /// `Vec::truncate` applies it in `slice_elements`).
    fn truncated(self, len: usize) -> Self {
        match self {
            SliceElems::Values(Cow::Borrowed(s)) => {
                SliceElems::Values(Cow::Borrowed(&s[..len.min(s.len())]))
            }
            SliceElems::Values(Cow::Owned(mut v)) => {
                v.truncate(len);
                SliceElems::Values(Cow::Owned(v))
            }
            SliceElems::Bytes(Cow::Borrowed(b)) => {
                SliceElems::Bytes(Cow::Borrowed(&b[..len.min(b.len())]))
            }
            SliceElems::Bytes(Cow::Owned(mut v)) => {
                v.truncate(len);
                SliceElems::Bytes(Cow::Owned(v))
            }
            SliceElems::Sparse { stored, len: declared } => SliceElems::Sparse {
                stored: match stored {
                    Cow::Borrowed(s) => {
                        Cow::Borrowed(&s[..len.min(s.len())])
                    }
                    Cow::Owned(mut v) => {
                        v.truncate(len);
                        Cow::Owned(v)
                    }
                },
                len: declared.min(len),
            },
        }
    }

    /// These elements after applying an element rewrite (the
    /// elided-store rescue, see
    /// `Interpreter::rescue_elided_snapshot`) to the element
    /// storage: borrowed storage is materialised so the
    /// rewrite has somewhere to land. Byte elements carry no
    /// uninitialised slots and pass through. A sparse
    /// sequence's stored prefix is rewritten; its virtual tail
    /// stays the uninitialised slots it denotes until a
    /// consumer materialises it (`slice_elements` rewrites the
    /// materialised tail the same way).
    fn with_rescue(self, rescue: impl Fn(&mut [Value])) -> Self {
        match self {
            SliceElems::Values(Cow::Borrowed(items)) => {
                let mut items = items.to_vec();
                rescue(&mut items);
                SliceElems::Values(Cow::Owned(items))
            }
            SliceElems::Values(Cow::Owned(mut items)) => {
                rescue(&mut items);
                SliceElems::Values(Cow::Owned(items))
            }
            SliceElems::Sparse { stored, len } => SliceElems::Sparse {
                stored: match stored {
                    Cow::Borrowed(items) => {
                        let mut items = items.to_vec();
                        rescue(&mut items);
                        Cow::Owned(items)
                    }
                    Cow::Owned(mut items) => {
                        rescue(&mut items);
                        Cow::Owned(items)
                    }
                },
                len,
            },
            bytes => bytes,
        }
    }

    /// The elements as an owned vector (what `slice_elements`
    /// returns): byte elements materialise as integers.
    pub(crate) fn into_vec(self) -> Vec<Value> {
        match self {
            SliceElems::Values(v) => v.into_owned(),
            SliceElems::Bytes(b) => {
                b.iter().map(|byte| Value::Uint(*byte as u128)).collect()
            }
            // Only reached at or under the materialisation
            // limit (see the guard in `slice_elements`): the
            // tail materialises as the uninitialised slots it
            // denotes.
            SliceElems::Sparse { stored, len } => {
                let mut v = stored.into_owned();
                v.resize(len, Value::Uninit);
                v
            }
        }
    }

    /// The snapshot value a range index over these elements
    /// denotes (what `index_range` stores as the sub-slice's
    /// base): the materialised elements of the range — or, when
    /// the range runs past a sparse sequence's stored elements,
    /// the sparse form over the stored part of the range, its
    /// remaining slots uninitialised (see `Value::SparseVec`).
    pub(crate) fn sub_snapshot(&self, start: usize, end: usize) -> Value {
        match self {
            SliceElems::Sparse { stored, .. } if end > stored.len() => {
                // The snapshot is a fresh value, not the
                // vector itself: it accounts exactly the
                // range it denotes, no capacity beyond it.
                let elems = stored[start.min(stored.len())..].to_vec();
                let len = (end - start) as u128;
                let cap = len.max(elems.len() as u128);
                Value::SparseVec { elems, len, cap }
            }
            _ => Value::Tuple((start..end).map(|i| self.at(i)).collect()),
        }
    }
}

// `io::Error` values are built only in the bitpacked `Repr`
// layout (`io_error_value` / `io_os_error_value` /
// `io_simple_error_value` above): that is the representation
// the guest's own converted `Error::kind` / `raw_os_error`
// bodies read, so every producer - the fs layer here and the
// process model alike - goes through those constructors.

/// Whether a projection enters the element it denotes
/// through wrapper steps after an earlier element step: an
/// element step, then field-shaped steps (a union's field, a
/// transparent wrapper's field, a downcast), then the
/// trailing element step. That is the spelling of a pointer
/// computed through a storage's wrapper layers to the first
/// element behind them (a boxed array's payload pointer
/// above all); a projection whose only element step is the
/// trailing one, or whose field steps precede any element
/// step, does not have the shape.
fn element_entered_through_wrappers(projection: &[RefProj]) -> bool {
    let Some((&RefProj::Index(_), head)) = projection.split_last() else {
        return false;
    };
    let mut seen_index = false;
    let mut entered = false;
    for step in head {
        match step {
            RefProj::Index(_) => seen_index = true,
            RefProj::Field(_)
            | RefProj::UnionField { .. }
            | RefProj::Downcast(_) => {
                entered = entered || seen_index;
            }
            _ => {}
        }
    }
    entered
}
