//! Pointer arithmetic: addresses, layouts and slot offsets.

use super::*;
use crate::error::{InterpError, InterpResult};

use crate::value::{RefProj, RefTarget, Value};



/// A reference target with its trailing byte displacements
/// removed, together with their sum. Pointer arithmetic whose
/// result does not coincide with a structural position carries
/// the displacement as a trailing [`RefProj::ByteOffset`] step,
/// and the position it denotes is the position the remaining
/// steps denote, moved by that many bytes -- so the target's
/// exposed address is its base target's address plus the
/// displacement, the relation the compiler's inserted alignment
/// checks (which key on the transmuted address) rely on. Only
/// trailing steps are priced this way: a displacement in the
/// middle of a projection (a field read through a byte-displaced
/// pointer) stays part of the target's identity, as it was
/// before addresses priced displacements at all.
fn split_trailing_byte_offsets(target: &RefTarget) -> (RefTarget, i128) {
    fn split(projection: &[RefProj]) -> (Vec<RefProj>, i128) {
        let mut end = projection.len();
        let mut total: i128 = 0;
        while end > 0 {
            match &projection[end - 1] {
                RefProj::ByteOffset(d) => {
                    total += d;
                    end -= 1;
                }
                _ => break,
            }
        }
        (projection[..end].to_vec(), total)
    }
    match target {
        RefTarget::Place {
            frame,
            local,
            projection,
        } => {
            let (projection, total) = split(projection);
            (
                RefTarget::Place {
                    frame: *frame,
                    local: *local,
                    projection,
                },
                total,
            )
        }
        RefTarget::Static { name, projection } => {
            let (projection, total) = split(projection);
            (
                RefTarget::Static {
                    name: name.clone(),
                    projection,
                },
                total,
            )
        }
        RefTarget::Alloc { id, projection } => {
            let (projection, total) = split(projection);
            (
                RefTarget::Alloc {
                    id: *id,
                    projection,
                },
                total,
            )
        }
        RefTarget::Value(base, projection) => {
            let (projection, total) = split(projection);
            (RefTarget::Value(base.clone(), projection), total)
        }
        RefTarget::Null | RefTarget::Address(_) => (target.clone(), 0),
    }
}

impl<'a> Interpreter<'a> {
    /// The byte offset a projection denotes from its root's
    /// base, walked with the type cursor and the stored-value
    /// cursor in parallel, each step denominated by whichever
    /// cursor can price it (the fallback the root arms end in
    /// after the pure type walk): the type walk knows the
    /// sizes of fields the value leaves uninitialised, and
    /// the value walk knows the shape of aggregates whose
    /// types the walk cannot resolve (associated-type fields,
    /// ambiguous bare ADT names). A step neither cursor can
    /// denominate ends the walk, as in the pure walks. An
    /// `Index(0)` step the type cursor cannot denominate
    /// keeps the type cursor: the step is the array-cast
    /// shape (`&*(alloc as *const [T; 1])`), whose element is
    /// the root itself, and its own displacement is zero
    /// whatever the element size.
    fn hybrid_projection_offset(
        &self,
        root_ty: Option<&Ty>,
        root: Option<&Value>,
        projection: &[RefProj],
        leaf_ty: Option<&Ty>,
    ) -> Option<i128> {
        let mut ty_cur: Option<WalkTy> = root_ty.map(|t| WalkTy::Ty(t.clone()));
        let mut val_cur: Option<Value> = root.cloned();
        let mut variant: u32 = 0;
        let mut offset: i128 = 0;
        // Whether the walk has passed a byte displacement
        // into byte storage (see the `ByteOffset` arm): the
        // position is then inside the storage's bytes, whose
        // elements are bytes by construction, and a sequence
        // step there denominates in bytes even though neither
        // cursor survives the displacement.
        let mut byte_position = false;
        // A step no cursor can denominate ends the walk
        // with no offset: answering with the denominable
        // prefix's offset would merge every position past
        // the step into the prefix's one address, and the
        // guest distinguishes those positions by address
        // (a sort copies between the elements of an array
        // this walk cannot denominate). The caller's
        // identity fall-back names the position instead.
        macro_rules! bail {
            () => {{
                return None;
            }};
        }
        // The value-side element size. A stored value's
        // storage size is a true stride only for the forms
        // whose model storage is their type's layout: a byte
        // string's elements are bytes, and a word-shaped
        // element (a reference, a fat reference) is stored at
        // its type's size. A string element's storage size
        // is its byte length, not the string type's size,
        // and an aggregate's storage sum omits the padding
        // its type's layout carries — denominating a step
        // from either misprices the position (an element of
        // a `String` array at the first element's byte
        // length, neither the element stride nor an aligned
        // address). The leaf type denominates when it names
        // a sized type; the type-erased unit pointee
        // denominates nothing, as in `vec_buffer_address`.
        let storage_stride = |value: &Value| -> Option<u64> {
            match value {
                Value::Ref(_) => Some(8),
                Value::FatRef { .. } | Value::DynRef { .. } => Some(16),
                _ => None,
            }
        };

        // The element size the type cursor denominates for
        // a sequence step the type side could not shape:
        // after a sequence step the cursor is that sequence's
        // element type (the convention the sequence arms
        // maintain), so its own size is the stride of a
        // further step over the same sequence. It outranks
        // the value-side size below, whose leaf fallback
        // denominates by the read's own type -- for a whole
        // array read over a window that is the array's size,
        // which would stride a nested window's step by the
        // array's length instead of the element's size.
        let cursor_elem_size = |ty_cur: &Option<WalkTy>| -> Option<u64> {
            match ty_cur {
                Some(WalkTy::Tag(tag)) => self
                    .layout_of(tag)
                    .and_then(|(size, _)| u64::try_from(size).ok()),
                Some(WalkTy::Ty(t)) => self.ty_size_full(t),
                None => None,
            }
        };
        let elem_size_of = |value: &Value| -> Option<u64> {
            let leaf_denom = match leaf_ty {
                Some(Ty::Unit) | None => None,
                Some(t) => self.ty_size_full(t),
            };
            match value {
                Value::Bytes(_) | Value::Str(_) => Some(1),
                Value::Tuple(items) => items
                    .first()
                    .and_then(storage_stride)
                    .or(leaf_denom),
                Value::SparseVec { elems, .. } => elems
                    .first()
                    .and_then(storage_stride)
                    .or(leaf_denom),
                // A fat pointer's elements are its base's:
                // a sequence step over the fat value
                // denominates as the same step over the
                // aggregate it points at (a window over a
                // slice constant's root is the shape a
                // subslice of the constant takes).
                Value::FatRef { base, .. } => match &**base {
                    Value::Bytes(_) | Value::Str(_) => Some(1),
                    Value::Tuple(items) => items
                        .first()
                        .and_then(storage_stride)
                        .or(leaf_denom),
                    Value::SparseVec { elems, .. } => elems
                        .first()
                        .and_then(storage_stride)
                        .or(leaf_denom),
                    _ => leaf_denom,
                },
                _ => None,
            }
        };
        fn element_at(value: &Value, idx: usize) -> Option<Value> {
            match value {
                Value::Bytes(b) => b
                    .get(idx)
                    .or_else(|| b.first())
                    .map(|b| Value::Uint(u128::from(*b))),
                Value::Str(t) => t
                    .as_bytes()
                    .get(idx)
                    .or_else(|| t.as_bytes().first())
                    .map(|b| Value::Uint(u128::from(*b))),
                Value::Tuple(items) => {
                    items.get(idx).or_else(|| items.first()).cloned()
                }
                Value::SparseVec { elems, .. } => {
                    elems.get(idx).or_else(|| elems.first()).cloned()
                }
                _ => None,
            }
        }
        // The window a `Subslice` step denotes in a
        // materialised sequence value: the sub-sequence
        // itself, so a step that follows the window -- a
        // second `Subslice` nested by a windowed base's
        // entry suffix, or an `Index` into the window --
        // denominates over the window's elements. The
        // window's first element alone cannot serve: it
        // sizes a following index step but not a following
        // window step over scalar elements. Forms with no
        // materialised window (a fat pointer's pointee is
        // not the value's own elements) keep the
        // first-element oracle.
        fn window_at(value: &Value, start: usize, len: usize) -> Option<Value> {
            let end = start.checked_add(len)?;
            match value {
                Value::Tuple(items) => items
                    .get(start..end)
                    .map(|s| Value::Tuple(s.to_vec())),
                Value::Bytes(b) => b
                    .get(start..end)
                    .map(|s| Value::Bytes(s.to_vec())),
                Value::Str(t) => t
                    .as_bytes()
                    .get(start..end)
                    .map(|s| Value::Bytes(s.to_vec())),
                Value::SparseVec { elems, .. } => elems
                    .get(start..end)
                    .map(|s| Value::SparseVec {
                        elems: s.to_vec(),
                        len: len as u128,
                        cap: len as u128,
                    }),
                _ => element_at(value, start),
            }
        }
        fn field_at(value: &Value, idx: usize) -> Option<Value> {
            match value {
                Value::Tuple(fields) | Value::Enum { fields, .. } => {
                    fields.get(idx).cloned()
                }
                Value::Bytes(b) => {
                    b.get(idx).map(|b| Value::Uint(u128::from(*b)))
                }
                _ => None,
            }
        }
        for step in projection {
            match step {
                RefProj::ByteOffset(d) => {
                    offset += d;
                    // A byte displacement into byte storage
                    // (a constant block, a byte string, a
                    // scalar's storage) leaves the walk at a
                    // byte position: an index step that
                    // follows selects the byte at the combined
                    // offset, as the value projection spells
                    // it (see `erased_block_displaced` in
                    // `interp/project.rs`), so the step
                    // denominates in bytes whatever the
                    // caller's leaf type claims.
                    if val_cur.as_ref().is_some_and(|v| {
                        matches!(
                            v,
                            Value::ErasedBlock { .. }
                                | Value::Str(_)
                                | Value::Bytes(_)
                                | Value::Uint(_)
                                | Value::Int(_)
                                | Value::Float(_)
                                | Value::Bool(_)
                        )
                    }) {
                        byte_position = true;
                    }
                    ty_cur = None;
                    val_cur = None;
                }
                RefProj::Field(idx) => {
                    let ty_off = ty_cur
                        .as_ref()
                        .and_then(|c| self.field_offset(c, variant, *idx));
                    match ty_off {
                        Some(off) => {
                            offset += i128::from(off);
                            ty_cur = ty_cur.as_ref().and_then(|c| {
                                self.field_walk_ty(c, variant, *idx)
                            });
                        }
                        None => {
                            let value = match val_cur.as_ref() {
                                Some(v) => v,
                                None => bail!(),
                            };
                            let mut at: usize = 0;
                            match value {
                                Value::Tuple(fields)
                                | Value::Enum { fields, .. } => {
                                    // Only a word-shaped field
                                    // (a reference, a fat
                                    // reference) is stored at
                                    // its type's size, so only
                                    // word-shaped predecessors
                                    // denominate a field step
                                    // from the value side; a
                                    // string predecessor's
                                    // storage size is its byte
                                    // length, and an aggregate's
                                    // omits its padding.
                                    for f in fields.iter().take(*idx) {
                                        match f {
                                            Value::Ref(_) => at += 8,
                                            Value::FatRef { .. }
                                            | Value::DynRef { .. } => {
                                                at += 16
                                            }
                                            _ => bail!(),
                                        }
                                    }
                                }
                                Value::Bytes(_) => {
                                    at = *idx;
                                }
                                _ => bail!(),
                            }
                            offset += i128::try_from(at).ok()?;
                            ty_cur = None;
                        }
                    }
                    val_cur = val_cur.as_ref().and_then(|v| field_at(v, *idx));
                }
                RefProj::Index(i) => {
                    let ty_step = ty_cur
                        .as_ref()
                        .and_then(|c| self.sequence_elem(c));
                    match ty_step {
                        Some((elem_size, elem_ty)) => {
                            let elem_size = match elem_size {
                                Some(sz) => sz,
                                None => bail!(),
                            };
                            offset += i128::try_from(*i).ok()?
                                * i128::from(elem_size);
                            ty_cur = Some(elem_ty);
                        }
                        None => {
                            // A zero index denominates nothing:
                            // its displacement is zero whatever
                            // the element size, so the step
                            // prices even when neither cursor
                            // can size the element.
                            if *i != 0 {
                                let elem = match val_cur.as_ref() {
                                    Some(v) => {
                                        match cursor_elem_size(&ty_cur) {
                                            Some(sz) => sz,
                                            None => match elem_size_of(v) {
                                                Some(sz) => sz,
                                                None => bail!(),
                                            },
                                        }
                                    }
                                    // A byte position (see the
                                    // `ByteOffset` arm) has no
                                    // value cursor left, but its
                                    // elements are bytes by
                                    // construction.
                                    None if byte_position => 1,
                                    None => bail!(),
                                };
                                offset += i128::try_from(*i).ok()?
                                    * i128::from(elem);
                                ty_cur = None;
                            }
                        }
                    }
                    val_cur = val_cur
                        .as_ref()
                        .and_then(|v| element_at(v, *i));
                }
                RefProj::Subslice {
                    offset: start,
                    len: sub_len,
                } => {
                    let ty_step = ty_cur
                        .as_ref()
                        .and_then(|c| self.sequence_elem(c));
                    match ty_step {
                        Some((elem_size, elem_ty)) => {
                            let elem_size = match elem_size {
                                Some(sz) => sz,
                                None => bail!(),
                            };
                            offset += i128::try_from(*start).ok()?
                                * i128::from(elem_size);
                            ty_cur = Some(elem_ty);
                        }
                        None => {
                            if *start != 0 {
                                let elem = match val_cur.as_ref() {
                                    Some(v) => {
                                        match cursor_elem_size(&ty_cur) {
                                            Some(sz) => sz,
                                            None => match elem_size_of(v) {
                                                Some(sz) => sz,
                                                None => bail!(),
                                            },
                                        }
                                    }
                                    // A byte position (see the
                                    // `ByteOffset` arm of the
                                    // index step): its elements
                                    // are bytes by construction.
                                    None if byte_position => 1,
                                    None => bail!(),
                                };
                                offset += i128::try_from(*start).ok()?
                                    * i128::from(elem);
                                ty_cur = None;
                            }
                        }
                    }
                    // The window itself is the shape oracle
                    // for the steps that follow (see
                    // `window_at`).
                    val_cur = val_cur
                        .as_ref()
                        .and_then(|v| window_at(v, *start, *sub_len));
                }
                RefProj::Downcast(v) => {
                    variant = *v;
                    if matches!(val_cur, Some(Value::Enum { .. })) {
                        // The stored enum already carries the
                        // active variant's fields.
                    } else if val_cur.is_some() {
                        bail!()
                    }
                }
                RefProj::UnionField { idx, .. } => {
                    // A union's fields all sit at its base.
                    ty_cur = None;
                    val_cur = val_cur.as_ref().and_then(|v| field_at(v, *idx));
                }
                RefProj::View(_) => {}
                _ => bail!(),
            }
        }
        Some(offset)
    }

}








/// Retention bound for the arithmetic model's frame bases
/// (see the `frame_info` field on the interpreter): one entry
/// per frame ever pushed made a long-running program's memory
/// and per-step cost grow with its total call count (issue
/// #399: a hash-table flood fill passed 4 GiB of retained
/// bases), so bases of frames that have returned are dropped
/// once the table passes this many entries.
const FRAME_INFO_LIMIT: usize = 16_384;

/// How far below the newest frame id the frame-base retention
/// window reaches (see [`Interpreter::evict_frame_bases`]):
/// bases of frames pushed within this many registrations of
/// the newest one are kept even when nothing live references
/// them, so a caller pricing a pointer into a callee that has
/// just returned still sees the arithmetic price.
const FRAME_INFO_RECENT: u64 = 4_096;

/// Retention bound for the M1-3 frame tables — the handle
/// table and the slot-owner table in `frame_mem`, both keyed
/// by frame id (see [`Interpreter::evict_frame_tables`]):
/// the same growth `FRAME_INFO_LIMIT` answers for frame
/// bases, one entry per frame ever pushed, unbounded in the
/// total call count. A call-heavy guest in the byte model
/// (a sort's comparison churn, an exhaustive checked-step
/// loop, a build recipe's process tree) grows the driver's
/// resident set past the runner's per-record cap while
/// doing no proportional guest work.
const FRAME_TABLE_LIMIT: usize = 16_384;

/// Slack kept above the first frame based in a stack
/// region, where past-end writes displaced past a local's
/// end land (see `stack_base_below`).
const STACK_TOP_SLACK: u64 = 64 * 1024;

/// The address of a zero-sized root: the type's alignment,
/// the canonical dangling address (`NonNull::dangling`, an
/// empty allocation's buffer pointer, a reference to a
/// zero-sized temporary).
fn dangling_address(align: u64) -> u64 {
    align.max(1)
}

/// The dangling address of a zero-sized root, displaced by
/// the projection's byte displacements: every structural
/// position inside a zero-sized tree sits at the root's
/// address (the canonical zero-sized normalisation), but a
/// byte displacement the guest computed (`wrapping_byte_add`
/// on a dangling pointer) moves the address exactly as it
/// does natively. A displacement that would leave the
/// positive range keeps the dangling address, as
/// `displaced` keeps the base.
fn dangling_displaced(align: u64, projection: &[RefProj]) -> u64 {
    let base = dangling_address(align);
    let mut sum: i128 = 0;
    for step in projection {
        if let RefProj::ByteOffset(d) = step {
            sum += d;
        }
    }
    displaced(base, sum).unwrap_or(base)
}

/// The byte offset of field `idx` of the aggregate at
/// field path `path`, from the field layouts conversion
/// recorded for the root local (see
/// `ir::Body::local_field_layouts`): the sibling fields'
/// (size, align) entries at that path, laid out in
/// declaration order with alignment padding, exactly as
/// [`Interpreter::tuple_layout`] lays out a tuple whose
/// field types it can size. `None` when any sibling's
/// layout was not recorded.
fn recorded_field_offset(
    layouts: &sparagmos_mir::FastMap<Vec<usize>, (u64, u64)>,
    path: &[usize],
    idx: usize,
) -> Option<u64> {
    let mut cursor: u128 = 0;
    for i in 0..idx {
        let mut key = path.to_vec();
        key.push(i);
        let &(size, align) = layouts.get(&key)?;
        cursor = align_up_u128(cursor, align) + u128::from(size);
    }
    let mut key = path.to_vec();
    key.push(idx);
    let &(_, align) = layouts.get(&key)?;
    u64::try_from(align_up_u128(cursor, align)).ok()
}

/// `value` rounded up to a multiple of `align` (a power of
/// two, at least one).
fn align_up_u128(value: u128, align: u64) -> u128 {
    let a = u128::from(align.max(1));
    (value + a - 1) / a * a
}

/// A base address displaced by a byte offset: `None` when
/// the displacement leaves the address space (a negative
/// displacement from a small base, or an overflow).
pub(crate) fn displaced(base: u64, offset: i128) -> Option<u64> {
    let p = i128::from(base) + offset;
    if p >= 0 && p < (1i128 << 64) {
        Some(p as u64)
    } else {
        None
    }
}

/// Round an address down to an alignment (a power of two).
fn align_down_u64(value: u64, align: u64) -> u64 {
    if align <= 1 {
        value
    } else {
        value & !(align - 1)
    }
}

/// One body's stack slot layout for the arithmetic address
/// model (see [`Interpreter::compute_slot_layout`]): the byte
/// offset of each local's slot within the frame — `None` for
/// a local the layout does not price (its declared size is
/// unknown) — and the frame's total extent in bytes.
pub(crate) struct SlotLayout {
    pub(crate) slots: Vec<Option<u64>>,
    pub(crate) extent: u64,
    /// The frame's alignment: the greatest alignment of any
    /// local it prices. A frame's base is aligned to it, as a
    /// native frame's is to its most-aligned local.
    pub(crate) align: u64,
    /// The declared (type, size) of each local, derived by
    /// the same fallback chain the layout's own size pass
    /// runs (the type walk's size, then a recorded element
    /// size for arrays, then the conversion-recorded sizes,
    /// skipped for `Vec` locals): the per-local declaration
    /// the frame accessors read on every load and store,
    /// derived once here instead of per access. `None` where
    /// the declared size is underivable — the same locals
    /// the layout does not price, which never have a slot.
    pub(crate) decls: Vec<Option<LocalDecl>>,
    /// Whether each local's slot is shared with another
    /// local of the body (the colouring's reuse): the slot
    /// ownership bookkeeping in `frame_mem` has work to do
    /// only for shared slots, and an unshared slot's access
    /// path skips it.
    pub(crate) shared: Vec<bool>,
}

/// One local's declaration as the slot layout derives it
/// (see the `decls` field of [`SlotLayout`]).
pub(crate) struct LocalDecl {
    pub(crate) ty: Ty,
    pub(crate) size: u64,
    /// Element `(offset, size)` pairs when `ty` is a
    /// tuple: the layout the codec's tuple arm re-derives
    /// on every access (its element sizes and alignments
    /// are the type walk's, which for the scalar elements
    /// the frame fast paths take agree with it), derived
    /// once here alongside the declaration.
    pub(crate) tuple_elems: Option<std::rc::Rc<Vec<(u64, u64)>>>,
}

/// The block successors the storage-liveness dataflow runs
/// over: the terminator's ordinary targets (the body's
/// unwind cleanup target is added by the caller).
fn block_successors(block: &BasicBlockData) -> Vec<usize> {
    let mut out = Vec::new();
    match &block.terminator {
        TerminatorKind::Goto { target } => out.push(target.0),
        TerminatorKind::SwitchInt {
            targets, otherwise, ..
        } => {
            for (_, t) in targets {
                out.push(t.0);
            }
            out.push(otherwise.0);
        }
        TerminatorKind::Call { target, .. }
        | TerminatorKind::CallIndirect { target, .. }
        | TerminatorKind::CallTrait { target, .. }
        | TerminatorKind::CallBuiltin { target, .. }
        | TerminatorKind::InlineAsm { target, .. } => {
            if let Some(t) = target {
                out.push(t.0);
            }
        }
        TerminatorKind::Drop { target, .. } => out.push(target.0),
        TerminatorKind::Assert { target, .. } => out.push(target.0),
        _ => {}
    }
    out
}

/// Record the live set `cur` at statement boundary `boundary`
/// of block `bi` into the per-local live-range hulls.
fn note_live_hull(
    cur: &[u64],
    boundary: usize,
    bi: usize,
    hulls: &mut [Vec<Option<(usize, usize)>>],
) {
    for (l, hull) in hulls.iter_mut().enumerate() {
        if cur[l / 64] >> (l % 64) & 1 == 1 {
            let e = &mut hull[bi];
            *e = Some(match *e {
                None => (boundary, boundary),
                Some((f, l)) => (f.min(boundary), l.max(boundary)),
            });
        }
    }
}

/// Set the bit for local `l` in a liveness bitset.
fn liveness_set(set: &mut [u64], l: usize, n: usize) {
    if l < n {
        set[l / 64] |= 1u64 << (l % 64);
    }
}

/// The locals a place's projection reads: a dynamic index
/// step names the local holding the index. A place's root is
/// counted by the caller; the projection's locals are uses
/// in their own right — while slots were addresses only, an
/// uncounted index local merely coloured wrong, but with
/// slots as the locals' storage it would share its slot
/// with the very value the indexed access reads alongside
/// it (an index argument landing on the value argument's
/// bytes).
fn place_projection_liveness(place: &Place, uses: &mut [u64], n: usize) {
    for elem in &place.projection {
        if let ProjectionElem::Index(local) = elem {
            liveness_set(uses, local.0, n);
        }
    }
}

/// The locals an operand reads: the root local of the place
/// it copies or moves (a projected place reads its root).
fn operand_liveness(op: &Operand, uses: &mut [u64], n: usize) {
    match op {
        Operand::Copy(p) | Operand::Move(p) => {
            liveness_set(uses, p.local.0, n);
            place_projection_liveness(p, uses, n);
        }
        Operand::Constant(_) => {}
    }
}

/// The locals an rvalue reads (see [`operand_liveness`]).
fn rvalue_liveness(rv: &Rvalue, uses: &mut [u64], n: usize) {
    match rv {
        Rvalue::Use(op)
        | Rvalue::UnaryOp(_, op)
        | Rvalue::Cast(op, _)
        | Rvalue::Unsize(op, _)
        | Rvalue::BoxDerefTransmute(op)
        | Rvalue::DataPtr(op)
        | Rvalue::Materialize(op, _)
        | Rvalue::PtrToInt(op)
        | Rvalue::FnPtrToPtr(op)
        | Rvalue::PtrField(op, _)
        | Rvalue::PtrFieldFirstElem(op, _)
        | Rvalue::PtrFirstElemField(op, _)
        | Rvalue::PtrCastUnits(op, _)
        | Rvalue::PtrFirstElem(op)
        | Rvalue::PtrArrayBase(op)
        | Rvalue::PtrFieldBase(op, _)
        | Rvalue::WrapArrayElems(op)
        | Rvalue::UnwrapArrayElems(op)
        | Rvalue::UnwrapSliceElems(op)
        | Rvalue::WrapSliceElems(op)
        | Rvalue::BytesToStr(op)
        | Rvalue::StrToBytes(op)
        | Rvalue::IntToPtr(op)
        | Rvalue::EnumToInt(op, ..)
        | Rvalue::EnumToPtr(op, ..)
        | Rvalue::IntToEnum(op, ..)
        | Rvalue::SliceEnumToInt(op, ..)
        | Rvalue::SliceIntToEnum(op, ..)
        | Rvalue::Reinterpret(op, ..)
        | Rvalue::IntToPtrWrapped { operand: op, .. }
        | Rvalue::ScalarToPtrWrapped { operand: op, .. }
        | Rvalue::EnumToPtrWrapped { operand: op, .. }
        | Rvalue::IntToEnumWrapped { operand: op, .. }
        | Rvalue::Repeat(op, _) => {
            operand_liveness(op, uses, n);
        }
        Rvalue::BinaryOp(_, pair) | Rvalue::CheckedBinaryOp(_, pair) => {
            operand_liveness(&pair.0, uses, n);
            operand_liveness(&pair.1, uses, n);
        }
        Rvalue::AggregateTuple(ops) | Rvalue::CoroutineAggregate(ops) => {
            for op in ops {
                operand_liveness(op, uses, n);
            }
        }
        Rvalue::AggregateAdt { operands, .. }
        | Rvalue::ClosureAggregate { operands, .. } => {
            for op in operands {
                operand_liveness(op, uses, n);
            }
        }
        Rvalue::RawPtrAggregate { data, meta } => {
            operand_liveness(data, uses, n);
            if let Some(meta) = meta {
                operand_liveness(meta, uses, n);
            }
        }
        Rvalue::PtrOffset(a, b, ..) => {
            operand_liveness(a, uses, n);
            operand_liveness(b, uses, n);
        }
        Rvalue::Ref(p)
        | Rvalue::Len(p)
        | Rvalue::Discriminant(p, ..)
        | Rvalue::CopyForDeref(p)
        | Rvalue::Reborrow(p)
        | Rvalue::ShapedLoad(p, ..) => {
            liveness_set(uses, p.local.0, n);
            place_projection_liveness(p, uses, n);
        }
        Rvalue::ThreadLocalRef(_) | Rvalue::Unsupported(_) => {}
    }
}

/// The locals a statement reads (`uses`) and the local it
/// wholly writes (`defs`): a projected assignment reads its
/// root (a partial write), an unprojected one defines it.
/// Whether a place reads through one of the `carriers`:
/// its root local is a carrier and its projection starts
/// with a dereference, so the access observes the storage
/// a carrier denotes rather than the carrier's own value.
fn place_derefs_carrier(
    place: &Place,
    carriers: &sparagmos_mir::FastSet<usize>,
) -> bool {
    carriers.contains(&place.local.0)
        && matches!(
            place.projection.first(),
            Some(ProjectionElem::Deref)
        )
}

fn operand_derefs_carrier(
    op: &Operand,
    carriers: &sparagmos_mir::FastSet<usize>,
) -> bool {
    match op {
        Operand::Copy(p) | Operand::Move(p) => {
            place_derefs_carrier(p, carriers)
        }
        Operand::Constant(_) => false,
    }
}

/// Whether an rvalue reads through one of the `carriers`
/// (see [`place_derefs_carrier`]); mirrors the operand
/// walk of [`rvalue_liveness`].
fn rvalue_derefs_carrier(
    rv: &Rvalue,
    carriers: &sparagmos_mir::FastSet<usize>,
) -> bool {
    match rv {
        Rvalue::Use(op)
        | Rvalue::UnaryOp(_, op)
        | Rvalue::Cast(op, _)
        | Rvalue::Unsize(op, _)
        | Rvalue::BoxDerefTransmute(op)
        | Rvalue::DataPtr(op)
        | Rvalue::Materialize(op, _)
        | Rvalue::PtrToInt(op)
        | Rvalue::FnPtrToPtr(op)
        | Rvalue::PtrField(op, _)
        | Rvalue::PtrFieldFirstElem(op, _)
        | Rvalue::PtrFirstElemField(op, _)
        | Rvalue::PtrCastUnits(op, _)
        | Rvalue::PtrFirstElem(op)
        | Rvalue::PtrArrayBase(op)
        | Rvalue::PtrFieldBase(op, _)
        | Rvalue::WrapArrayElems(op)
        | Rvalue::UnwrapArrayElems(op)
        | Rvalue::UnwrapSliceElems(op)
        | Rvalue::WrapSliceElems(op)
        | Rvalue::BytesToStr(op)
        | Rvalue::StrToBytes(op)
        | Rvalue::IntToPtr(op)
        | Rvalue::EnumToInt(op, ..)
        | Rvalue::EnumToPtr(op, ..)
        | Rvalue::IntToEnum(op, ..)
        | Rvalue::SliceEnumToInt(op, ..)
        | Rvalue::SliceIntToEnum(op, ..)
        | Rvalue::Reinterpret(op, ..)
        | Rvalue::IntToPtrWrapped { operand: op, .. }
        | Rvalue::ScalarToPtrWrapped { operand: op, .. }
        | Rvalue::EnumToPtrWrapped { operand: op, .. }
        | Rvalue::IntToEnumWrapped { operand: op, .. }
        | Rvalue::Repeat(op, _) => {
            operand_derefs_carrier(op, carriers)
        }
        Rvalue::BinaryOp(_, pair)
        | Rvalue::CheckedBinaryOp(_, pair) => {
            operand_derefs_carrier(&pair.0, carriers)
                || operand_derefs_carrier(&pair.1, carriers)
        }
        Rvalue::AggregateTuple(ops)
        | Rvalue::CoroutineAggregate(ops) => ops
            .iter()
            .any(|op| operand_derefs_carrier(op, carriers)),
        Rvalue::AggregateAdt { operands, .. }
        | Rvalue::ClosureAggregate { operands, .. } => operands
            .iter()
            .any(|op| operand_derefs_carrier(op, carriers)),
        Rvalue::RawPtrAggregate { data, meta } => {
            operand_derefs_carrier(data, carriers)
                || meta
                    .as_ref()
                    .is_some_and(|m| operand_derefs_carrier(m, carriers))
        }
        Rvalue::PtrOffset(a, b, ..) => {
            operand_derefs_carrier(a, carriers)
                || operand_derefs_carrier(b, carriers)
        }
        // A reference formed through a dereference
        // (`&*holder`, the raw-pointer formation) denotes
        // the taken storage but does not read it: the
        // formed reference is itself a denoting local, and
        // a later read through it is what the scan catches.
        Rvalue::Ref(_) | Rvalue::Reborrow(_) => false,
        Rvalue::Len(p)
        | Rvalue::Discriminant(p, ..)
        | Rvalue::CopyForDeref(p)
        | Rvalue::ShapedLoad(p, ..) => {
            place_derefs_carrier(p, carriers)
        }
        Rvalue::ThreadLocalRef(_) | Rvalue::Unsupported(_) => false,
    }
}

/// Whether a statement reads through one of the
/// `carriers` (see [`place_derefs_carrier`]); mirrors
/// [`statement_liveness`].
fn statement_derefs_carrier(
    kind: &StatementKind,
    carriers: &sparagmos_mir::FastSet<usize>,
) -> bool {
    match kind {
        StatementKind::Assign(place, rv) => {
            place_derefs_carrier(place, carriers)
                || rvalue_derefs_carrier(rv, carriers)
        }
        StatementKind::ShapedStore { place, value, .. } => {
            place_derefs_carrier(place, carriers)
                || operand_derefs_carrier(value, carriers)
        }
        StatementKind::SetDiscriminant { place, .. } => {
            place_derefs_carrier(place, carriers)
        }
        StatementKind::Assume(op) => {
            operand_derefs_carrier(op, carriers)
        }
        StatementKind::CopyNonOverlapping { src, dst, count } => {
            operand_derefs_carrier(src, carriers)
                || operand_derefs_carrier(dst, carriers)
                || operand_derefs_carrier(count, carriers)
        }
        StatementKind::StorageLive(_)
        | StatementKind::StorageDead(_)
        | StatementKind::Nop
        | StatementKind::Coverage(..)
        | StatementKind::Unsupported(_) => false,
    }
}

/// Whether a terminator reads through one of the
/// `carriers` (see [`place_derefs_carrier`]); mirrors
/// [`terminator_liveness`], which likewise does not model
/// an asm block's register steps as place reads.
fn terminator_derefs_carrier(
    kind: &TerminatorKind,
    carriers: &sparagmos_mir::FastSet<usize>,
) -> bool {
    match kind {
        TerminatorKind::SwitchInt { discr, .. } => {
            operand_derefs_carrier(discr, carriers)
        }
        TerminatorKind::Call {
            args, destination, ..
        } => {
            args.iter()
                .any(|op| operand_derefs_carrier(op, carriers))
                || place_derefs_carrier(destination, carriers)
        }
        TerminatorKind::CallIndirect {
            func,
            args,
            destination,
            ..
        } => {
            operand_derefs_carrier(func, carriers)
                || args
                    .iter()
                    .any(|op| operand_derefs_carrier(op, carriers))
                || place_derefs_carrier(destination, carriers)
        }
        TerminatorKind::CallTrait {
            receiver,
            args,
            stamp,
            destination,
            ..
        } => {
            operand_derefs_carrier(receiver, carriers)
                || operand_derefs_carrier(args, carriers)
                || stamp.as_ref().is_some_and(|s| {
                    operand_derefs_carrier(s, carriers)
                })
                || place_derefs_carrier(destination, carriers)
        }
        TerminatorKind::CallBuiltin {
            args, destination, ..
        } => {
            args.iter()
                .any(|op| operand_derefs_carrier(op, carriers))
                || place_derefs_carrier(destination, carriers)
        }
        TerminatorKind::Drop { place, .. } => {
            place_derefs_carrier(place, carriers)
        }
        TerminatorKind::Assert { cond, .. } => {
            operand_derefs_carrier(cond, carriers)
        }
        TerminatorKind::Goto { .. }
        | TerminatorKind::Resume
        | TerminatorKind::Abort
        | TerminatorKind::Return
        | TerminatorKind::Unreachable
        | TerminatorKind::InlineAsm { .. }
        | TerminatorKind::Unsupported(_) => false,
    }
}

/// The locals whose values may denote `taken`'s storage:
/// the direct holders of a reference to it (the locals
/// whose `carry` set names it) and, transitively, every
/// local a reference formed through one of those flows
/// into -- a raw pointer formed as `&*holder` denotes the
/// taken storage, not the holder's own, while the
/// one-step `carry` graph records it as holding the
/// holder.
fn denoting_locals(
    carry: &[sparagmos_mir::FastSet<usize>],
    taken: usize,
) -> sparagmos_mir::FastSet<usize> {
    let mut denoting: sparagmos_mir::FastSet<usize> =
        sparagmos_mir::FastSet::default();
    loop {
        let mut changed = false;
        for (h, held) in carry.iter().enumerate() {
            if h == taken || denoting.contains(&h) {
                continue;
            }
            if held.contains(&taken)
                || held.iter().any(|t| denoting.contains(t))
            {
                denoting.insert(h);
                changed = true;
            }
        }
        if !changed {
            return denoting;
        }
    }
}

/// Whether any statement or terminator of `body` reads
/// through one of the denoting locals of a taken storage.
/// Such a read observes the taken storage itself, so the
/// storage must stay distinct for as long as the denoting
/// graph reaches: the block-end extension of the
/// address-taken exposure in `compute_slot_layout` may
/// only be narrowed to the denoting locals' live range
/// when this is false.
fn body_derefs_carrier(
    body: &Body,
    denoting: &sparagmos_mir::FastSet<usize>,
) -> bool {
    let carriers = denoting;
    body.blocks.iter().any(|block| {
        block
            .statements
            .iter()
            .any(|stmt| statement_derefs_carrier(&stmt.kind, &carriers))
            || terminator_derefs_carrier(&block.terminator, &carriers)
    })
}

/// Whether an assignment's destination value denotes a
/// source local's storage: the statement forms a reference
/// to a place, extracts a pointer's address integer, or
/// copies / casts a pointer value onward. Only for these
/// does the destination coexist with the statement's
/// sources at the defining boundary (see the note in
/// `compute_slot_layout`); any other destination holds its
/// sources' values, and its interval starts after the
/// statement, so a source can die at the statement.
fn def_denotes_storage(kind: &StatementKind, body: &Body) -> bool {
    let StatementKind::Assign(_, rv) = kind else {
        return false;
    };
    match rv {
        Rvalue::Ref(_) | Rvalue::PtrToInt(_) => true,
        Rvalue::Use(op)
        | Rvalue::Cast(op, _)
        | Rvalue::DataPtr(op)
        | Rvalue::PtrField(op, _)
        | Rvalue::PtrFieldFirstElem(op, _)
        | Rvalue::PtrFirstElemField(op, _)
        | Rvalue::PtrCastUnits(op, _)
        | Rvalue::PtrFirstElem(op)
        | Rvalue::PtrArrayBase(op)
        | Rvalue::BoxDerefTransmute(op)
        | Rvalue::Materialize(op, _)
        | Rvalue::Unsize(op, _) => operand_is_pointer(op, body),
        _ => false,
    }
}

/// Whether a plain-place operand's declared type is a
/// pointer type (a reference or raw pointer -- the two
/// share one representation in this IR).
fn operand_is_pointer(op: &Operand, body: &Body) -> bool {
    match op {
        Operand::Copy(p) | Operand::Move(p) if p.projection.is_empty() => {
            matches!(body.local_tys.get(p.local.0), Some(Ty::Ref(_)))
        }
        _ => false,
    }
}

fn statement_liveness(
    kind: &StatementKind,
    uses: &mut [u64],
    defs: &mut [u64],
    n: usize,
) {
    match kind {
        StatementKind::Assign(place, rv) => {
            rvalue_liveness(rv, uses, n);
            if place.projection.is_empty() {
                liveness_set(defs, place.local.0, n);
            } else {
                liveness_set(uses, place.local.0, n);
            }
            place_projection_liveness(place, uses, n);
        }
        StatementKind::ShapedStore { place, value, .. } => {
            operand_liveness(value, uses, n);
            liveness_set(uses, place.local.0, n);
            place_projection_liveness(place, uses, n);
        }
        StatementKind::SetDiscriminant { place, .. } => {
            liveness_set(uses, place.local.0, n);
            place_projection_liveness(place, uses, n);
        }
        StatementKind::Assume(op) => operand_liveness(op, uses, n),
        StatementKind::CopyNonOverlapping { src, dst, count } => {
            operand_liveness(src, uses, n);
            operand_liveness(dst, uses, n);
            operand_liveness(count, uses, n);
        }
        StatementKind::StorageLive(_)
        | StatementKind::StorageDead(_)
        | StatementKind::Nop
        | StatementKind::Coverage(..)
        | StatementKind::Unsupported(_) => {}
    }
}

/// The locals a terminator reads and the local its call
/// destination wholly writes (see [`statement_liveness`]).
fn terminator_liveness(
    kind: &TerminatorKind,
    uses: &mut [u64],
    defs: &mut [u64],
    n: usize,
) {
    fn dest_liveness(
        place: &Place,
        uses: &mut [u64],
        defs: &mut [u64],
        n: usize,
    ) {
        if place.projection.is_empty() {
            liveness_set(defs, place.local.0, n);
        } else {
            liveness_set(uses, place.local.0, n);
        }
        place_projection_liveness(place, uses, n);
    }
    match kind {
        TerminatorKind::SwitchInt { discr, .. } => {
            operand_liveness(discr, uses, n);
        }
        TerminatorKind::Call {
            args, destination, ..
        } => {
            for op in args {
                operand_liveness(op, uses, n);
            }
            dest_liveness(destination, uses, defs, n);
        }
        TerminatorKind::CallIndirect {
            func,
            args,
            destination,
            ..
        } => {
            operand_liveness(func, uses, n);
            for op in args {
                operand_liveness(op, uses, n);
            }
            dest_liveness(destination, uses, defs, n);
        }
        TerminatorKind::CallTrait {
            receiver,
            args,
            stamp,
            destination,
            ..
        } => {
            operand_liveness(receiver, uses, n);
            operand_liveness(args, uses, n);
            if let Some(stamp) = stamp {
                operand_liveness(stamp, uses, n);
            }
            dest_liveness(destination, uses, defs, n);
        }
        TerminatorKind::CallBuiltin {
            args, destination, ..
        } => {
            for op in args {
                operand_liveness(op, uses, n);
            }
            dest_liveness(destination, uses, defs, n);
        }
        TerminatorKind::Drop { place, .. } => {
            liveness_set(uses, place.local.0, n);
            place_projection_liveness(place, uses, n);
        }
        TerminatorKind::Assert { cond, .. } => {
            operand_liveness(cond, uses, n);
        }
        TerminatorKind::Return => {
            // The return terminator reads the return place.
            liveness_set(uses, 0, n);
        }
        TerminatorKind::InlineAsm {
            regs,
            ret,
            arg_seeds,
            ..
        } => {
            // The block reads its operands' input values and
            // its argument seeds' locals, and writes its
            // operands' write-back places (and, for a naked
            // shape, the return place). While slots were
            // addresses only, an uncounted asm block coloured
            // two simultaneously-live locals onto one address
            // and the value store masked it; with slots as
            // the locals' storage the same sharing overwrites
            // a live operand with its neighbour, so the
            // block's reads and writes count here in full.
            for reg in regs {
                if let Some(op) = &reg.init {
                    operand_liveness(op, uses, n);
                }
                if let Some(dest) = &reg.dest {
                    dest_liveness(dest, uses, defs, n);
                }
            }
            for seed in arg_seeds {
                liveness_set(uses, seed.local as usize, n);
            }
            if ret.is_some() {
                liveness_set(defs, 0, n);
            }
        }
        TerminatorKind::Goto { .. }
        | TerminatorKind::Resume
        | TerminatorKind::Abort
        | TerminatorKind::Unreachable
        | TerminatorKind::Unsupported(_) => {}
    }
}

/// The byte size of `value`'s storage, when it is known
/// from the value's shape alone: pointer-shaped leaves have
/// the model's pointer widths, aggregates sum their fields,
/// and byte/string data is its length. Scalar leaves carry
/// no width in the value and answer `None`.
fn value_storage_size(value: &Value) -> Option<usize> {
    match value {
        Value::Ref(_) => Some(8),
        Value::FatRef { .. } | Value::DynRef { .. } => Some(16),
        Value::Tuple(fields) => fields.iter().map(value_storage_size).sum(),
        Value::Enum { fields, .. } => fields.iter().map(value_storage_size).sum(),
        Value::Bytes(bytes) => Some(bytes.len()),
        Value::Str(text) => Some(text.len()),
        _ => None,
    }
}

/// The byte offset of each field of an aggregate constant
/// (plus the total size as the last entry), when every
/// field's byte size is known (see [`value_storage_size`]).
/// Byte data is one field per byte.
fn aggregate_field_offsets(value: &Value) -> Option<Vec<usize>> {
    let sizes: Vec<usize> = match value {
        Value::Tuple(fields) | Value::Enum { fields, .. } => fields
            .iter()
            .map(value_storage_size)
            .collect::<Option<Vec<_>>>()?,
        Value::Bytes(bytes) => vec![1; bytes.len()],
        _ => return None,
    };
    let mut offsets = Vec::with_capacity(sizes.len() + 1);
    let mut at = 0usize;
    for size in sizes {
        offsets.push(at);
        at += size;
    }
    offsets.push(at);
    Some(offsets)
}

/// A type in the middle of a projection walk (see
/// [`Interpreter::canonical_projection`]): either an IR type, or
/// a rendered type tag — the form an ADT field's type takes in
/// the program's debug-shape table, and the form a generic
/// argument of a rendered ADT name takes.
#[derive(Clone)]
enum WalkTy {
    Ty(Ty),
    Tag(String),
}

/// The order of two pointers into the same target, from the
/// positions they denote in it: `None` for pointers into
/// different targets, and for same-target positions whose order
/// the projections do not determine. An ordering the guest
/// computes between two positions of one allocation — the
/// `offset_from` precondition checks (`self >= origin`), the
/// pointer pairs of the slice iterators — is answered here,
/// from the positions themselves: two spellings of one
/// position (an index step, a byte displacement) denote the
/// same place, and only the projection walk says where each
/// position sits.
pub(crate) fn positional_order(a: &RefTarget, b: &RefTarget) -> Option<std::cmp::Ordering> {

    match (a, b) {
        (
            RefTarget::Place {
                frame: fa,
                local: la,
                projection: pa,
            },
            RefTarget::Place {
                frame: fb,
                local: lb,
                projection: pb,
            },
        ) if fa == fb && la == lb => compare_projections(pa, pb),
        (
            RefTarget::Static {
                name: na,
                projection: pa,
            },
            RefTarget::Static {
                name: nb,
                projection: pb,
            },
        ) if na == nb => compare_projections(pa, pb),
        (
            RefTarget::Alloc {
                id: ia,
                projection: pa,
            },
            RefTarget::Alloc {
                id: ib,
                projection: pb,
            },
        ) if ia == ib => compare_projections(pa, pb),
        (RefTarget::Value(va, pa), RefTarget::Value(vb, pb)) if va == vb => {
            compare_projections(pa, pb)
        }
        _ => None,
    }
}

/// The order of two positions in one target's storage, from
/// their projections: the first step where they differ decides
/// when both steps are positions of the same kind (`Index` into
/// a tuple-stored sequence, `Field` into an enum-stored one —
/// in both spellings the step number is the element order —
/// a byte displacement, or a sub-slice window's start). A
/// projection that is a prefix of the other denotes the base
/// position itself, which is the longer projection's position
/// exactly when every remaining step enters element 0. Any
/// other shape of difference is left undecided.
fn compare_projections(a: &[RefProj], b: &[RefProj]) -> Option<std::cmp::Ordering> {
    use std::cmp::Ordering;
    let mut i = 0;
    loop {
        match (a.get(i), b.get(i)) {
            (None, None) => return Some(Ordering::Equal),
            (None, Some(_)) | (Some(_), None) => {
                let rest = if a.len() < b.len() { &b[i..] } else { &a[i..] };
                if rest
                    .iter()
                    .all(|step| matches!(step, RefProj::Index(0) | RefProj::Field(0)))
                {
                    return Some(Ordering::Equal);
                }
                return None;
            }
            (Some(x), Some(y)) => {
                if x == y {
                    i += 1;
                    continue;
                }
                return match (x, y) {
                    (RefProj::Index(m), RefProj::Index(n)) => Some(m.cmp(n)),
                    (RefProj::Field(m), RefProj::Field(n)) => Some(m.cmp(n)),
                    (RefProj::ByteOffset(m), RefProj::ByteOffset(n)) => Some(m.cmp(n)),
                    // A byte displacement against a zero index
                    // step: the index step is the sequence
                    // position itself -- its displacement is
                    // zero in every denomination, the same zero
                    // step the prefix rule above recognises --
                    // so the displacement's sign against zero
                    // decides, and a zero displacement is the
                    // same position, priced by the steps that
                    // follow. The two spellings are the ones the
                    // pointer formations themselves produce: a
                    // fat pointer's data pointer enters its
                    // first element (an index step), while a
                    // pointer advance over the same base is
                    // carried as a byte displacement (the end
                    // pointer of a slice iterator built over a
                    // counted handle's unsized pointee, above
                    // all) -- and the positions' own pricing
                    // cannot always denominate the steps they
                    // share (a handle-held allocation records
                    // neither a root type nor a layout), so the
                    // order must be decidable from the steps
                    // alone, as here.
                    (RefProj::ByteOffset(d), RefProj::Index(0)) => {
                        if *d == 0 {
                            i += 1;
                            continue;
                        }
                        Some(d.cmp(&0))
                    }
                    (RefProj::Index(0), RefProj::ByteOffset(d)) => {
                        if *d == 0 {
                            i += 1;
                            continue;
                        }
                        Some(0.cmp(d))
                    }
                    (
                        RefProj::Subslice { offset: m, .. },
                        RefProj::Subslice { offset: n, .. },
                    ) => {
                        if m != n {
                            Some(m.cmp(n))
                        } else {
                            i += 1;
                            continue;
                        }
                    }
                    _ => None,
                };
            }
        }
    }
}




#[test]
fn positional_order_decides_byte_displacement_against_zero_index() {
    // The two spellings of a sequence position the pointer
    // formations produce -- a fat pointer's data pointer
    // entering its first element (an index step) and a
    // pointer advance over the same base carried as a byte
    // displacement -- must order against each other from the
    // steps alone: a zero index step is the position itself,
    // zero displacement in every denomination, so the
    // displacement's sign decides. (The positions' shared
    // prefix cannot always be priced instead: the counted
    // handle's allocation this pair is taken from records
    // neither a root type nor a layout, and its count-cell
    // fields carry no width in the value.)
    use std::cmp::Ordering;
    let alloc = |projection: Vec<RefProj>| RefTarget::Alloc {
        id: 7,
        projection,
    };
    let start = alloc(vec![RefProj::Field(2), RefProj::Index(0)]);
    let end = alloc(vec![RefProj::Field(2), RefProj::ByteOffset(5)]);
    assert_eq!(
        positional_order(&end, &start),
        Some(Ordering::Greater),
        "the displaced end orders after the first element"
    );
    assert_eq!(
        positional_order(&start, &end),
        Some(Ordering::Less),
        "the first element orders before the displaced end"
    );
    let back = alloc(vec![RefProj::Field(2), RefProj::ByteOffset(-2)]);
    assert_eq!(
        positional_order(&back, &start),
        Some(Ordering::Less),
        "a negative displacement orders before the first element"
    );
    // A zero displacement is the same position as the zero
    // index step: the steps that follow decide.
    let zero_then_one = alloc(vec![
        RefProj::Field(2),
        RefProj::ByteOffset(0),
        RefProj::Index(1),
    ]);
    let index_then_one = alloc(vec![
        RefProj::Field(2),
        RefProj::Index(0),
        RefProj::Index(1),
    ]);
    assert_eq!(
        positional_order(&zero_then_one, &index_then_one),
        Some(Ordering::Equal),
        "a zero displacement over the zero index step is the same position"
    );
    // A nonzero index step against a byte displacement is
    // not decidable from the steps alone (the element size
    // is the missing denomination) and stays undecided.
    let third = alloc(vec![RefProj::Field(2), RefProj::Index(3)]);
    assert_eq!(
        positional_order(&third, &end),
        None,
        "a nonzero index step against a byte displacement stays undecided"
    );
}


#[test]
fn pointer_addresses_do_not_collide_at_scale() {
    // A few thousand distinct allocation targets (a realistic
    // live-allocation count for one program) must all receive
    // distinct addresses: a guest that keys a map by pointer
    // address or asserts address distinctness observes any
    // collision as two live objects sharing an address.
    let program = Program::new();
    let interp = Interpreter::new(&program);
    let mut seen = sparagmos_mir::FastSet::default();
    for id in 0..3000u64 {
        let v = Value::Ref(RefTarget::Alloc {
            id,
            projection: Vec::new(),
        });
        let addr = interp.pointer_address(&[], &v, None).expect("address");
        assert!(seen.insert(addr), "collision at allocation {id}");
    }
}

#[test]
fn pointer_address_of_bare_string_data_is_content_keyed() {
    // Bare string/byte data interns in the const region keyed
    // by content: equal contents share one address (as pooled
    // constants do natively), distinct contents differ.
    let program = Program::new();
    let interp = Interpreter::new(&program);
    let a = Value::Str("probe::file.rs".to_string());
    let b = Value::Str("probe::file.rs".to_string());
    let c = Value::Str("probe::other.rs".to_string());
    let addr = interp.pointer_address(&[], &a, None).expect("bare str address");
    assert_eq!(interp.pointer_address(&[], &b, None), Some(addr));
    assert_ne!(interp.pointer_address(&[], &c, None), Some(addr));
    assert_ne!(addr, 0);
    let bytes = Value::Bytes(b"probe".to_vec());
    assert!(interp.pointer_address(&[], &bytes, None).is_some());
    assert_ne!(
        interp.pointer_address(&[], &bytes, None),
        interp.pointer_address(&[], &Value::Str("probe".to_string()), None)
    );
}

#[test]
fn pointer_address_moves_with_trailing_byte_displacement() {
    let program = Program::new();
    let interp = Interpreter::new(&program);
    let id = interp.alloc_insert(Value::Tuple(vec![
        Value::Uint(0),
        Value::Uint(0),
        Value::Uint(0),
        Value::Uint(0),
    ]));
    interp.record_alloc_layout(id, 32, 8);
    let base = Value::Ref(RefTarget::Alloc {
        id,
        projection: Vec::new(),
    });
    let base_addr = interp.pointer_address(&[], &base, None).expect("address");
    let displaced = |d: i128| {
        Value::Ref(RefTarget::Alloc {
            id,
            projection: vec![RefProj::ByteOffset(d)],
        })
    };
    // A byte-displaced pointer's address is the base target's
    // address plus the displacement -- the relation the
    // compiler's inserted alignment checks key on.
    assert_eq!(
        interp.pointer_address(&[], &displaced(1), None),
        Some(base_addr + 1)
    );
    assert_eq!(
        interp.pointer_address(&[], &displaced(-8), None),
        Some(base_addr - 8)
    );
    // Consecutive trailing displacements accumulate.
    let twice = Value::Ref(RefTarget::Alloc {
        id,
        projection: vec![RefProj::ByteOffset(3), RefProj::ByteOffset(4)],
    });
    assert_eq!(
        interp.pointer_address(&[], &twice, None),
        Some(base_addr + 7)
    );
    // A first-field step after a byte displacement prices
    // exactly: the field sits at offset 0 of the displaced
    // position, so the address is the displaced base — where
    // the old hash model gave the position an identity slot
    // of its own, unrelated to the base.
    let middle = Value::Ref(RefTarget::Alloc {
        id,
        projection: vec![RefProj::ByteOffset(1), RefProj::Field(0)],
    });
    assert_eq!(
        interp.pointer_address(&[], &middle, None),
        Some(base_addr + 1)
    );
}

#[test]
fn pointer_address_of_block_byte_position_is_leaf_independent() {
    // A position inside a constant block reached by a byte
    // displacement followed by an index step is a byte
    // position: the index selects the byte at the combined
    // offset. Its address must not depend on the leaf type
    // the asking call site declares — a `*const ()` caller
    // (the erased form the compiler's ub-check helpers pass)
    // denominates the step as zero-sized where the byte
    // slice's own caller denominates it in bytes, and the
    // two spellings priced one position at two addresses.
    // That split is what aborted `slice::align_to`'s
    // precondition on formatted output whose pieces live in
    // a constant block: the check priced the displaced
    // pointer at the block root plus the byte displacement
    // alone and saw a misaligned address.
    let program = Program::new();
    let interp = Interpreter::new(&program);
    let block = Value::ErasedBlock {
        bytes: (0..16u8).map(Some).collect(),
        relocs: Vec::new(),
    };
    let root = interp
        .pointer_address(
            &[],
            &Value::Ref(RefTarget::Value(Box::new(block.clone()), Vec::new())),
            None,
        )
        .expect("block root address");
    let position = Value::Ref(RefTarget::Value(
        Box::new(block),
        vec![RefProj::ByteOffset(7), RefProj::Index(1)],
    ));
    for leaf in [
        None,
        Some(Ty::Unit),
        Some(Ty::Uint(UintTy::U8)),
        Some(Ty::Tuple(vec![
            Ty::Uint(UintTy::Usize),
            Ty::Uint(UintTy::Usize),
        ])),
    ] {
        assert_eq!(
            interp.pointer_address(&[], &position, leaf.as_ref()),
            Some(root + 8),
            "leaf {leaf:?} must price the byte position at root + 8"
        );
    }
}

#[test]
fn pointer_address_of_string_index_is_leaf_independent() {
    // An index step over a string value denominates from
    // the value (its elements are bytes), not from the
    // caller's leaf type: under a `()` leaf the step priced
    // as zero displacement, and under no leaf it fell back
    // to an identity carve of the whole reference value —
    // three addresses for one position.
    let program = Program::new();
    let interp = Interpreter::new(&program);
    let text = Value::Str("ff".to_string());
    let root = interp
        .pointer_address(
            &[],
            &Value::Ref(RefTarget::Value(Box::new(text.clone()), Vec::new())),
            None,
        )
        .expect("string root address");
    let position = Value::Ref(RefTarget::Value(
        Box::new(text),
        vec![RefProj::Index(2)],
    ));
    for leaf in [None, Some(Ty::Unit), Some(Ty::Uint(UintTy::U8))] {
        assert_eq!(
            interp.pointer_address(&[], &position, leaf.as_ref()),
            Some(root + 2),
            "leaf {leaf:?} must price the index at root + 2"
        );
    }
}

#[test]
fn fat_pointer_address_is_leaf_independent_over_a_value_slice() {
    // A fat pointer over a value-rooted slice: the canonical
    // form's trailing index step denominates from the base
    // value (a string's elements are bytes) even when the
    // caller's slice element type cannot denominate it, so
    // the data address is the base address plus the index —
    // the same address the thin spelling of the position
    // prices.
    let program = Program::new();
    let interp = Interpreter::new(&program);
    let text = Value::Str("hello".to_string());
    let root = interp
        .pointer_address(
            &[],
            &Value::Ref(RefTarget::Value(Box::new(text.clone()), Vec::new())),
            None,
        )
        .expect("string root address");
    let fat = Value::FatRef {
        base: Box::new(Value::Ref(RefTarget::Value(
            Box::new(text),
            vec![RefProj::Index(1)],
        ))),
        len: 4,
    };
    for leaf in [
        None,
        Some(Ty::Slice(Box::new(Ty::Uint(UintTy::U8)))),
        Some(Ty::Slice(Box::new(Ty::Tuple(vec![
            Ty::Uint(UintTy::Usize),
            Ty::Uint(UintTy::Usize),
        ])))),
    ] {
        assert_eq!(
            interp.pointer_address(&[], &fat, leaf.as_ref()),
            Some(root + 1),
            "leaf {leaf:?} must price the fat data address at root + 1"
        );
    }
}

impl<'a> Interpreter<'a> {
    /// The size in bytes of an IR type whose layout is fixed by
    /// the type alone or by the program's ADT layout table:
    /// scalars, arrays of such types, pointers (fat when the
    /// pointee is unsized), and the ADT instances the driver
    /// recorded a layout for. Anything else — multi-element
    /// tuples (their field layout is the compiler's choice),
    /// slices, `str`, closures — yields `None`.
    pub(crate) fn ty_size(&self, ty: &Ty) -> Option<u64> {
        Some(match ty {
            Ty::Unit => 0,
            Ty::Bool => 1,
            Ty::Int(t) => u64::from(t.bits() / 8),
            Ty::Uint(t) => u64::from(t.bits() / 8),
            Ty::Float(t) => u64::from(t.bits() / 8),
            Ty::Adt(name) => self.program().adt_layouts.get(name).map(|&(size, _)| size)?,
            Ty::Ref(pointee) => {
                if self.ty_is_unsized(pointee) {
                    16
                } else {
                    8
                }
            }
            Ty::Array(elem, n) => n.checked_mul(self.ty_size(elem)?)?,
            Ty::Tuple(ts) if ts.len() <= 1 => match ts.first() {
                Some(t) => self.ty_size(t)?,
                None => 0,
            },
            Ty::FnPtr => 8,
            Ty::FnDef(_) => 0,
            _ => return None,
        })
    }

    /// The element size of a pointer offset whose size conversion
    /// could not bake: derived from the executing body's declared
    /// type of the pointer operand, when the operand is a plain
    /// local of pointer type.
    pub(crate) fn offset_elem_size_of(&self, body: &Body, op: &Operand) -> Option<u64> {
        let place = match op {
            Operand::Copy(place) | Operand::Move(place) => place,
            Operand::Constant(_) => return None,
        };
        if !place.projection.is_empty() {
            return None;
        }
        match body.local_tys.get(place.local.0)? {
            Ty::Ref(pointee) => self.ty_size_full(pointee),
            _ => None,
        }
    }

    /// The pointee type an offset operand's declared type
    /// names (the type [`Self::offset_elem_size_of`] prices
    /// to a size): the denomination an absorbed offset over
    /// an element block records beside the width, so the
    /// block's untyped whole-sequence readers can price
    /// its elements at the type the guest's own pointer
    /// arithmetic denominated them in.
    pub(crate) fn offset_elem_ty_of(&self, body: &Body, op: &Operand) -> Option<Ty> {
        let place = match op {
            Operand::Copy(place) | Operand::Move(place) => place,
            Operand::Constant(_) => return None,
        };
        if !place.projection.is_empty() {
            return None;
        }
        match body.local_tys.get(place.local.0)? {
            Ty::Ref(pointee) => Some((**pointee).clone()),
            _ => None,
        }
    }

    /// The canonical address of a pointer value: the address
    /// is the pointer's identity for every address purpose in
    /// the model — pointer-to-integer casts produce it,
    /// equality and ordering compare it, alignment checks
    /// read it (migration increment M1-2: pointers are
    /// addresses in the guest memory substrate, see the
    /// `memory` field). The address is derived from the
    /// storage the value denotes: a place at its frame base
    /// plus its stack slot plus the projection's byte
    /// displacement, a static at its statics-region address,
    /// an allocation at its heap-region address, a bare value
    /// root at its interned const-region address, a function
    /// at its code-range slot, a zero-sized root at its
    /// alignment. Element positions are normalised first (see
    /// [`Self::canonical_target`]): a zero-sized element
    /// position is the sequence's base, and a denominated
    /// trailing element step converts to the byte displacement
    /// it denotes, so the spellings of one position share one
    /// address. `None` where the model cannot derive an
    /// address (a place in a frame whose base was evicted, a
    /// projection whose displacement is not derivable).
    /// `leaf_ty` is the declared pointee type of the operand
    /// the value was read from, when the caller knows it: it
    /// denominates the normalisation of targets whose root
    /// type the interpreter does not record (allocations,
    /// constant aggregates).
    pub(crate) fn pointer_address(
        &self,
        frames: &[Frame],
        value: &Value,
        leaf_ty: Option<&Ty>,
    ) -> Option<u64> {
        self.pointer_address_impl(frames, value, leaf_ty)
    }

    fn pointer_address_impl(
        &self,
        frames: &[Frame],
        value: &Value,
        leaf_ty: Option<&Ty>,
    ) -> Option<u64> {
        match value {
            Value::Ref(RefTarget::Address(addr)) => Some(self.address_word(*addr)),
            Value::Ref(RefTarget::Null) => Some(0),
            Value::Ref(target) => match target {
                // A value root keeps one part of its canonical
                // form: the identity substitution a materialised
                // constant block's typed view carries (the view
                // denotes the block, see `note_mat_origin`), so
                // the base is substituted before pricing. The
                // projection is priced as spelled, like every
                // other root: the canonicalisation's backward
                // walk would absorb a trailing `Index(0)` step
                // into the root, losing the first-element shape
                // `target_address`'s empty-fat-value rule keys
                // on.
                RefTarget::Value(base, projection) => {
                    let base = match self
                        .mat_origins
                        .borrow()
                        .get(&format!("{base:?}"))
                    {
                        Some(origin) => origin.clone(),
                        None => (**base).clone(),
                    };
                    let target = RefTarget::Value(
                        Box::new(base),
                        projection.clone(),
                    );
                    let (target, offset) =
                        split_trailing_byte_offsets(&target);
                    let base_addr = self
                        .target_address(frames, &target, leaf_ty)
                        .or_else(|| {
                        self.intern_value_address(value, self.demand_align(leaf_ty))
                    })?;
                    displaced(base_addr, offset)
                }
                // Place, static and allocation roots price
                // from the target as spelled: the projection
                // walk in `target_address` denominates every
                // step it can (an element step is index x
                // element size from the root's own types,
                // exactly the canonical form's displacement),
                // and the first-element shapes the vec-buffer
                // and empty-sequence rules key on reach them
                // verbatim — the canonicalisation absorbs an
                // `Index(0)` step into the root, which would
                // lose the distinction between a sequence's
                // first element and the sequence value itself.
                //
                // A target the walk cannot denominate at all
                // (a local with no recorded slot, a step no
                // denomination covers) still needs the address
                // the guest's own address-observing machinery
                // asks for — std's ub-checks and pointer-to-
                // integer casts are defined for every pointer
                // value. The reference value itself is interned
                // in the const region, keyed by its rendered
                // form: the address is a real carve in the guest
                // address space, stable for the target, distinct
                // from every other target's, and it resolves
                // back to the value through the const ranges.
                // Dereferences never use it — they resolve
                // through the legacy stores, as every deref in
                // this increment does.
                _ => self
                    .target_address(frames, target, leaf_ty)
                    .or_else(|| self.intern_value_address(value, self.demand_align(leaf_ty))),
            }
            // A fat pointer's data address is its base's: the
            // metadata word is not part of the address.
            Value::FatRef { base, .. } => {
                // A materialised view in fat form (see
                // `note_value_origin`): its data address is
                // the position it denotes in its parent, not
                // a fresh carve for the view value.
                if self.has_value_origin(value) {
                    let target = RefTarget::Value(
                        Box::new(value.clone()),
                        Vec::new(),
                    );
                    if let Some(addr) =
                        self.target_address(frames, &target, leaf_ty)
                    {
                        return Some(addr);
                    }
                }
                let elem = match leaf_ty {
                    Some(Ty::Slice(elem)) => Some(&**elem),
                    _ => None,
                };
                let base = self.canonical_base_value(frames, base, elem);
                self.pointer_address(frames, &base, leaf_ty)
                    .or_else(|| {
                        // A fat pointer over a bare aggregate
                        // value (a constant slice's element
                        // tuple above all): the aggregate has
                        // no address of its own in the match
                        // above, but its data address is the
                        // one the value-rooted reference to
                        // the same aggregate prices -- the
                        // aggregate's interned address, the
                        // root every window over the slice
                        // denominates from. Interning the
                        // fat value itself instead carved the
                        // whole and its windows into unrelated
                        // constants, and pointer differences
                        // between them (serde_json's string
                        // scanner over a constant string's
                        // bytes) read as unrelated allocations.
                        match &base {
                            Value::Tuple(_)
                            | Value::Enum { .. }
                            | Value::SparseVec { .. }
                            | Value::Repeated { .. } => self.pointer_address(
                                frames,
                                &Value::Ref(RefTarget::value(base.clone())),
                                leaf_ty,
                            ),
                            _ => None,
                        }
                    })
                    .or_else(|| self.intern_value_address(value, self.demand_align(leaf_ty)))
            }
            Value::DynRef { base, .. } => match base.as_ref() {
                // A trait object's data pointer over a bare
                // value (a `&dyn` formed on an inline payload):
                // the payload's address is its interned
                // const-region address, as a reference to the
                // same value prices.
                Value::Ref(_) | Value::FatRef { .. } | Value::DynRef { .. } => {
                    self.pointer_address(frames, base, None)
                }
                _ => self.pointer_address(
                    frames,
                    &Value::Ref(crate::value::RefTarget::value(
                        (**base).clone(),
                    )),
                    None,
                ),
            },
            // A one-field wrapper around a pointer (a
            // `NonNull`, a one-variant wrapper enum) is the
            // pointer it wraps for address purposes, the same
            // transparency `FnPtr::from_ptr`'s unwrapping
            // applies.
            Value::Enum { fields, .. } if fields.len() == 1 => {
                self.pointer_address(frames, &fields[0], leaf_ty)
            }
            Value::Tuple(items) if items.len() == 1 => {
                self.pointer_address(frames, &items[0], leaf_ty)
            }
            Value::FnPtr(addr) => Some(*addr),
            Value::Closure { def, env } if env.is_empty() => {
                Some(self.fn_address(def))
            }
            // A bare string or byte value is the data itself
            // in this model (see `deref_value` in
            // `interp/memory.rs`): a `&str` materialised as
            // bare string data, such as a caller-location
            // stamp's file string, reaches the pointer-address
            // machinery as the data value, not as a reference
            // to it. Its address is its interned const-region
            // address, keyed by its contents, as pooled
            // constants share one address natively. A
            // capturing closure interns the same way.
            Value::Str(_) | Value::Bytes(_) | Value::Closure { .. } => {
                self.intern_value_address(value, self.demand_align(leaf_ty))
            }
            _ => None,
        }
    }

    /// A raw address word's canonical form: a word naming a
    /// vtable identity (the form a converted vtable constant
    /// still carries in this increment) denotes the vtable's
    /// real address in the const region; every other word is
    /// already an address and passes through.
    pub(crate) fn address_word(&self, addr: u64) -> u64 {
        if self.program().vtable_identities.contains_key(&addr) {
            self.vtable_address_for(addr)
        } else {
            addr
        }
    }

    /// Record the stack base of a freshly pushed frame (see
    /// the `frame_info` field): the new frame's slot area
    /// sits one frame extent below the nearest registered
    /// caller's base in the current thread's guest stack
    /// region; the entry frame's sits one extent below the
    /// region's top. A frame id that already has a base keeps
    /// it. A body whose slot layout is unknown still advances
    /// the chain by a minimal extent, so its callees' frames
    /// address normally. A descent that would cross the
    /// region's base starts a fresh region instead (see
    /// [`Self::carve_stack_region`]).
    pub(crate) fn register_frame_base(&self, frames: &[Frame], id: u64, func: &str) -> u64 {
        if let Some((_, base)) = self.frame_info.borrow().get(&id) {
            return *base;
        }
        // The caller is the nearest registered frame of the
        // *current thread's* segment (see `thread_stack_base`):
        // frames below the segment belong to other threads --
        // the spawner whose stack this thread's activation sits
        // on, or a thread this one is driving -- and their
        // bases are in those threads' stack regions. Descending
        // from one of them would base this thread's frames in
        // the other thread's region, interleaved with its live
        // frames; a later descent of either thread can then be
        // based over the other's live slot area, and the fresh
        // frame's `mark_uninit` below destroys that frame's
        // initialisation state (its locals read back as
        // uninitialised when it resumes). With no registered
        // frame in the segment, the frame is based at the
        // current thread's own region top instead.
        let segment = self.thread_stack_base.get().min(frames.len());
        let caller_base = frames[segment..].iter().rev().find_map(|f| {
            self.frame_info
                .borrow()
                .get(&f.id)
                .map(|(_, b)| *b)
        });
        let (extent, align) = match self.slot_layout(func) {
            Some(l) => {
                (l.extent, l.align.max(16))
            }
            None => (16, 16),
        };
        // The frame's footprint on the stack is its slot
        // extent plus one word past it: the return-address
        // slot, where the native return address sits and a
        // smashed stack rewrites it (see
        // `smashed_return_target`). The word belongs to no
        // local and to no caller's slot: the descent and the
        // retained range account for it, the slot layout
        // does not.
        let footprint = extent + 8;
        let parked = self.parked_extents();
        let base = self.stack_base_below(caller_base, footprint, align, &parked);
        let mut info = self.frame_info.borrow_mut();
        info.insert(id, (func.to_string(), base));
        self.stack_ranges.borrow_mut().insert(base, (id, footprint));
        if base < self.stack_lo.get() {
            self.stack_lo.set(base);
        }
        if info.len() > FRAME_INFO_LIMIT {
            self.evict_frame_bases(&mut info, frames, id);
        }
        drop(info);
        self.evict_frame_tables(frames, id);
        // A fresh frame's slot area starts uninitialised: the
        // bytes there are whatever a previous occupant left
        // (a dead frame's bytes stay observable through raw
        // pointers until overwritten), but the init map must
        // not let the new frame's loads mistake them for its
        // own writes.
        if footprint > 0 {
            let _ = self.memory.borrow_mut().mark_uninit(base, footprint);
        }
        base
    }

    /// The (base, extent) slot areas of frames parked in
    /// thread segments — suspended coroutines and parked
    /// thread stacks. A fresh frame must not be based inside
    /// one: natively a suspended frame's stack is its own
    /// allocation, disjoint from the running stack, and the
    /// parked frame's slot bytes and init state must survive
    /// until it resumes. Empty when the thread table is
    /// momentarily borrowed (registration then proceeds
    /// without the avoidance, as eviction defers too).
    fn parked_extents(&self) -> Vec<(u64, u64)> {
        let Ok(threads) = self.threads.try_borrow() else {
            return Vec::new();
        };
        let mut ids = sparagmos_mir::FastSet::default();
        for slot in threads.values() {
            if let Some(parked) = &slot.parked {
                ids.extend(parked.frames.iter().map(|f| f.id));
                ids.extend(parked.below.iter().copied());
            }
        }
        if ids.is_empty() {
            return Vec::new();
        }
        self.stack_ranges
            .borrow()
            .iter()
            .filter(|(_, (id, _))| ids.contains(id))
            .map(|(base, (_, extent))| (*base, *extent))
            .collect()
    }

    /// The base for a frame of `extent` bytes and alignment
    /// `align` descending from `caller_base` in the current
    /// thread's stack region (from the region's top when
    /// there is no caller), starting a fresh region when the
    /// descent would cross the current region's base.
    fn stack_base_below(
        &self,
        caller_base: Option<u64>,
        extent: u64,
        align: u64,
        parked: &[(u64, u64)],
    ) -> u64 {
        let tid = self.current_thread_id();
        let top = self.thread_stack_top(tid);
        // A frame based at a region's top keeps slack above
        // it: natively the entry frame's caller has its own
        // frame there, and a write displaced past a local's
        // end (the stack-protector shape) denotes that stack
        // above the frame, not the region's edge. The slack
        // is stack no local addresses, so past-end writes
        // land there undisturbed and read back.
        let mut candidate = match caller_base {
            Some(cb) if cb >= extent => align_down_u64(cb - extent, align),
            _ => align_down_u64(top - extent - STACK_TOP_SLACK, align),
        };
        let region_base = self
            .stack_regions
            .borrow()
            .get(&tid)
            .and_then(|regions| regions.last().copied());
        if matches!(region_base, Some(rb) if candidate < rb) {
            let top = self.carve_stack_region(tid, extent);
            return align_down_u64(top - extent - STACK_TOP_SLACK, align);
        }
        // Descend past any parked frame's slot area the
        // candidate would overlap (see `parked_extents`); a
        // descent that crosses the region's base starts a
        // fresh region instead, as an ordinary overflow of
        // the region does. A fresh region is a disjoint
        // reservation, so its top candidate cannot overlap
        // a parked extent.
        loop {
            let Some(&(pb, _)) = parked
                .iter()
                .find(|&&(pb, pe)| candidate < pb + pe && pb < candidate + extent)
            else {
                return candidate;
            };
            if pb < extent {
                let top = self.carve_stack_region(tid, extent);
                return align_down_u64(top - extent - STACK_TOP_SLACK, align);
            }
            candidate = align_down_u64(pb - extent, align);
            if matches!(region_base, Some(rb) if candidate < rb) {
                let top = self.carve_stack_region(tid, extent);
                return align_down_u64(top - extent - STACK_TOP_SLACK, align);
            }
        }
    }

    /// The top of the current stack region of thread `tid`,
    /// carving the thread's first region when it has none.
    fn thread_stack_top(&self, tid: u64) -> u64 {
        if let Some(base) = self
            .stack_regions
            .borrow()
            .get(&tid)
            .and_then(|regions| regions.last().copied())
        {
            let len = self
                .memory
                .borrow()
                .classify(base)
                .map(|info| info.len)
                .unwrap_or(0);
            return base + len;
        }
        self.carve_stack_region(tid, 0)
    }

    /// Carve a fresh guest stack region for thread `tid` and
    /// return its top. The region is sized from the thread's
    /// configured stack budget (see `InterpConfig`): the
    /// substrate commits lazily on Unix, so the reservation
    /// costs address space, not pages.
    fn carve_stack_region(&self, tid: u64, min_len: u64) -> u64 {
        let budget = if tid == 1 {
            self.config.main_stack_size
        } else {
            self.config.thread_stack_size
        };
        // The caller's minimum is the frame footprint it
        // must fit; the region also owes the headroom the
        // top-of-stack placement subtracts before the first
        // frame's base (STACK_TOP_SLACK plus alignment), or
        // a frame that exactly fills its region would land
        // its base below the region's start.
        let len = (budget as u64)
            .saturating_mul(2)
            .max(1 << 22)
            .max(min_len.saturating_add(STACK_TOP_SLACK).saturating_add(4096));
        let base = self
            .memory
            .borrow_mut()
            .add_stack(len)
            .expect("guest stack region reservation");
        // The region is one extent in the guest memory's
        // allocation table, uninitialised throughout: frame
        // slots address into it, and the codec's reads and
        // writes find their containing allocation here.
        let _ = self.memory.borrow_mut().register_extent(
            base,
            len,
            1,
            DefaultState::Uninit,
            Some("guest stack region".to_string()),
        );
        self.stack_regions
            .borrow_mut()
            .entry(tid)
            .or_default()
            .push(base);
        base + len
    }

    /// Drop retained frame bases (see the `frame_info` field)
    /// down to half the retention limit, oldest first. A base
    /// is only ever dropped for a frame that has returned, is
    /// outside the recent window below `newest`, and is not
    /// referenced by any parked thread segment: the executing
    /// stack in `frames`, every parked segment's own frames and
    /// the frames below them they reference all keep theirs, so
    /// a place priced while its frame can still be named keeps
    /// its address. A pointer into a frame whose base was
    /// dropped has no derivable address, the model's standing
    /// answer where it cannot derive one. If the thread table
    /// is momentarily borrowed, eviction is deferred to a later
    /// registration rather than risk dropping a parked frame's
    /// base.
    fn evict_frame_bases(
        &self,
        info: &mut sparagmos_mir::FastMap<u64, (String, u64)>,
        frames: &[Frame],
        newest: u64,
    ) {
        let mut protected: sparagmos_mir::FastSet<u64> =
            frames.iter().map(|f| f.id).collect();
        protected.insert(newest);
        match self.threads.try_borrow() {
            Ok(threads) => {
                for slot in threads.values() {
                    if let Some(parked) = &slot.parked {
                        protected.extend(parked.frames.iter().map(|f| f.id));
                        protected.extend(parked.below.iter().copied());
                    }
                }
            }
            Err(_) => return,
        }
        let floor = newest.saturating_sub(FRAME_INFO_RECENT);
        let target = FRAME_INFO_LIMIT / 2;
        let mut evictable: Vec<u64> = info
            .keys()
            .copied()
            .filter(|i| *i < floor && !protected.contains(i))
            .collect();
        evictable.sort_unstable();
        for id in evictable {
            if info.len() <= target {
                break;
            }
            if let Some((_, base)) = info.remove(&id) {
                self.stack_ranges.borrow_mut().remove(&base);
            }
        }
    }

    /// Drop handle-table and slot-owner entries of frames
    /// that have returned (see the `local_handles` and
    /// `local_slot_owners` fields): the frame-base eviction
    /// above bounds `frame_info`, but the two M1-3 tables are
    /// keyed by frame id too and grew without any bound —
    /// one entry per frame ever pushed, retained for the
    /// whole run, so a long-running program's memory grew
    /// with its total call count (the issue #399 failure,
    /// reintroduced by the byte model's per-frame tables).
    /// The protection discipline is `evict_frame_bases`' own:
    /// the executing stack in `frames`, every parked
    /// segment's frames and the frames below them they
    /// reference, and the recent window below `newest` keep
    /// their entries — an entry is only ever read while its
    /// frame can still be named, exactly the reachability
    /// the base eviction relies on. If the thread table is
    /// momentarily borrowed, the sweep defers to a later
    /// registration, as the base eviction does.
    fn evict_frame_tables(&self, frames: &[Frame], newest: u64) {
        if self.local_handles.borrow().len() <= FRAME_TABLE_LIMIT
            && self.local_slot_owners.borrow().len() <= FRAME_TABLE_LIMIT
        {
            return;
        }
        let mut protected: sparagmos_mir::FastSet<u64> =
            frames.iter().map(|f| f.id).collect();
        protected.insert(newest);
        match self.threads.try_borrow() {
            Ok(threads) => {
                for slot in threads.values() {
                    if let Some(parked) = &slot.parked {
                        protected.extend(parked.frames.iter().map(|f| f.id));
                        protected.extend(parked.below.iter().copied());
                    }
                }
            }
            Err(_) => return,
        }
        let floor = newest.saturating_sub(FRAME_INFO_RECENT);
        let keep = |fid: u64| fid >= floor || protected.contains(&fid);
        self.local_handles
            .borrow_mut()
            .retain(|(fid, _), _| keep(*fid));
        self.local_slot_owners
            .borrow_mut()
            .retain(|(fid, _), _| keep(*fid));
    }

    /// The alignment of a type, mirroring [`Self::ty_size`].
    pub(crate) fn ty_align(&self, ty: &Ty) -> Option<u64> {
        Some(match ty {
            Ty::Unit => 1,
            Ty::Bool => 1,
            Ty::Int(t) => u64::from(t.bits() / 8),
            Ty::Uint(t) => u64::from(t.bits() / 8),
            Ty::Float(t) => u64::from(t.bits() / 8),
            Ty::Adt(name) => {
                let program = self.program();
                program
                    .adt_layouts
                    .get(name)
                    .map(|&(_, align)| align)
                    .or_else(|| {
                        let key = self.adt_instance_key(name)?;
                        program.adt_layouts.get(&key).map(|&(_, align)| align)
                    })?
            }
            Ty::Ref(_) => 8,
            Ty::Array(elem, _) => self.ty_align(elem)?,
            Ty::Slice(elem) => self.ty_align(elem)?,
            Ty::Str => 1,
            Ty::Tuple(ts) => ts
                .iter()
                .map(|t| self.ty_align(t))
                .collect::<Option<Vec<_>>>()?
                .into_iter()
                .max()
                .unwrap_or(1),
            Ty::FnPtr => 8,
            Ty::FnDef(_) => 1,
            _ => return None,
        })
    }

    /// [`Self::ty_size`], extended with the one composite the
    /// base table does not fold: a tuple's size from its
    /// fields' declaration-order layout.
    pub(crate) fn ty_size_full(&self, ty: &Ty) -> Option<u64> {
        if let Some(size) = self.ty_size(ty) {
            return Some(size);
        }
        match ty {
            Ty::Tuple(ts) => {
                let (_, size) = self.tuple_layout(ts)?;
                Some(size)
            }
            // An array of elements only the full walk can
            // size (tuples, instance-resolved ADTs): the
            // array is the element count times the element
            // size, as `ty_size` computes for the elements
            // it sizes directly.
            Ty::Array(elem, n) => n.checked_mul(self.ty_size_full(elem)?),
            // A bare ADT name (the IR types drop generic
            // arguments) resolves to the one recorded
            // instance, as the field-layout lookups resolve
            // it.
            Ty::Adt(name) => {
                let key = self.adt_instance_key(name)?;
                self.program()
                    .adt_layouts
                    .get(&key)
                    .map(|&(size, _)| size)
            }
            _ => None,
        }
    }

    /// The (offset, size) of each field of a tuple type
    /// and the tuple's total size: the compiler's recorded
    /// layout when conversion collected one (see
    /// `ir::Program::tuple_layouts`), the declaration-order
    /// layout the value model stores tuples in otherwise.
    pub(crate) fn tuple_layout(&self, ts: &[Ty]) -> Option<(Vec<(u64, u64)>, u64)> {
        if let Some((total, spans)) = self.program().tuple_layouts.get(ts) {
            return Some((spans.clone(), *total));
        }
        let mut offsets = Vec::with_capacity(ts.len());
        let mut cursor: u128 = 0;
        let mut max_align = 1u64;
        for t in ts {
            let size = self.ty_size_full(t)?;
            let align = self.ty_align(t)?;
            max_align = max_align.max(align);
            cursor = align_up_u128(cursor, align);
            offsets.push((u64::try_from(cursor).ok()?, size));
            cursor += u128::from(size);
        }
        let total = u64::try_from(align_up_u128(cursor, max_align)).ok()?;
        Some((offsets, total))
    }

    /// The slot layout of the body named `func`, computed
    /// once and cached (see the `body_slots` field).
    pub(crate) fn slot_layout(&self, func: &str) -> Option<std::rc::Rc<SlotLayout>> {
        if let Some(hit) = self.body_slots.borrow().get(func) {
            return hit.clone();
        }
        let layout = self
            .program()
            .get(func)
            .and_then(|body| self.compute_slot_layout(body))
            .map(std::rc::Rc::new);
        self.body_slots
            .borrow_mut()
            .insert(func.to_string(), layout.clone());
        layout
    }

    /// Compute a body's stack slot layout from its storage
    /// statements: two locals may share a slot exactly when
    /// their storage lifetimes never overlap — the sharing
    /// the compiler's stack colouring performs, which is
    /// what makes two sequential scoped temporaries of one
    /// function share an address natively. Locals the body
    /// never names in a storage statement are live for the
    /// whole body (arguments, the return place, and every
    /// local of a body the compiler emitted no storage
    /// statements for: such a body shares nothing). A local
    /// whose declared size is unknown gets no slot.
    fn compute_slot_layout(&self, body: &Body) -> Option<SlotLayout> {
        let n = body.local_tys.len();
        let total_stmts: usize =
            body.blocks.iter().map(|b| b.statements.len()).sum();
        if n > 2048 || body.blocks.len() > 8192 || total_stmts > 65536 {
            return None;
        }
        let sizes: Vec<Option<u64>> = body
            .local_tys
            .iter()
            .enumerate()
            .map(|(i, t)| {
                self.ty_size_full(t).or_else(|| {
                    // An array local whose element the type
                    // walk cannot size (the element type
                    // mentions an ADT whose bare name denotes
                    // several recorded instances): conversion
                    // recorded the element size while the
                    // generic arguments were at hand (see
                    // `ir::Body::local_elem_sizes`), and the
                    // array's size is the count times it.
                    match t {
                        Ty::Array(_, n) => body
                            .local_elem_sizes
                            .get(i)
                            .copied()
                            .flatten()
                            .and_then(|elem| n.checked_mul(elem)),
                        _ => None,
                    }
                })
            })
            .collect();
        // A local whose declared size the type walk cannot
        // recover (a bare ADT name denoting several recorded
        // instances, or a composite of them): conversion
        // recorded the size while the generic arguments were
        // at hand (see `ir::Body::local_sizes`, and the root
        // entry of `ir::Body::local_field_layouts`).
        let sizes: Vec<Option<u64>> = sizes
            .into_iter()
            .enumerate()
            .map(|(i, size)| {
                // A `Vec` local takes no slot from the
                // recorded sizes: its positions are
                // denominated in the buffer and identity
                // domains (see `vec_buffer_address`), and a
                // slot would re-denominate its root — the
                // spelling the vector's data pointers
                // carry, as the base of the slice fat
                // references over it — as stack storage,
                // walking buffer-sized ranges over
                // neighbouring slots.
                let vec_local = matches!(
                    body.local_tys.get(i),
                    Some(Ty::Adt(name))
                        if name.as_str() == "std::vec::Vec"
                            || name.as_str() == "alloc::vec::Vec"
                );
                if vec_local {
                    size
                } else {
                    size.or_else(|| body.local_sizes.get(i).copied().flatten())
                        .or_else(|| {
                            body.local_field_layouts
                                .get(i)
                                .and_then(|m| m.get(&Vec::new()))
                                .map(|&(size, _)| size)
                        })
                }
            })
            .collect();
        let aligns: Vec<u64> = body
            .local_tys
            .iter()
            .enumerate()
            .map(|(i, t)| {
                self.ty_align(t)
                    .or_else(|| {
                        body.local_field_layouts
                            .get(i)
                            .and_then(|m| m.get(&Vec::new()))
                            .map(|&(_, align)| align)
                    })
                    .unwrap_or(1)
            })
            .collect();
        let mut managed = vec![false; n];
        let mut any_storage = false;
        for block in &body.blocks {
            for stmt in &block.statements {
                match stmt.kind {
                    StatementKind::StorageLive(l)
                    | StatementKind::StorageDead(l) => {
                        any_storage = true;
                        if l.0 < n {
                            managed[l.0] = true;
                        }
                    }
                    _ => {}
                }
            }
        }
        // Live ranges of the managed locals, as per-block
        // hulls over statement boundaries (boundary `i` sits
        // before statement `i`; boundary `len` after the
        // last): `hulls[local][block]` is the first and last
        // boundary the local is live at in that block.
        let mut hulls: Vec<Vec<Option<(usize, usize)>>> =
            vec![vec![None; body.blocks.len()]; n];
        let succs: Vec<Vec<usize>> = body
            .blocks
            .iter()
            .enumerate()
            .map(|(bi, b)| {
                let mut s = block_successors(b);
                if let UnwindAction::Cleanup(t) = body.unwind_action(bi) {
                    s.push(t.0);
                }
                s
            })
            .collect();
        if any_storage {
            let words = n.div_ceil(64).max(1);
            let mut live_in: Vec<Vec<u64>> =
                vec![vec![0; words]; body.blocks.len()];
            loop {
                let mut changed = false;
                for bi in (0..body.blocks.len()).rev() {
                    let mut cur = vec![0u64; words];
                    for &s in &succs[bi] {
                        if s < body.blocks.len() {
                            for w in 0..words {
                                cur[w] |= live_in[s][w];
                            }
                        }
                    }
                    for stmt in body.blocks[bi].statements.iter().rev() {
                        match stmt.kind {
                            StatementKind::StorageLive(l) if l.0 < n => {
                                cur[l.0 / 64] &= !(1u64 << (l.0 % 64));
                            }
                            StatementKind::StorageDead(l) if l.0 < n => {
                                cur[l.0 / 64] |= 1u64 << (l.0 % 64);
                            }
                            _ => {}
                        }
                    }
                    if cur != live_in[bi] {
                        live_in[bi] = cur;
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
            for (bi, block) in body.blocks.iter().enumerate() {
                let mut cur = live_in[bi].clone();
                note_live_hull(&cur, 0, bi, &mut hulls);
                for (si, stmt) in block.statements.iter().enumerate() {
                    match stmt.kind {
                        StatementKind::StorageLive(l) if l.0 < n => {
                            cur[l.0 / 64] |= 1u64 << (l.0 % 64);
                        }
                        StatementKind::StorageDead(l) if l.0 < n => {
                            cur[l.0 / 64] &= !(1u64 << (l.0 % 64));
                        }
                        _ => {}
                    }
                    note_live_hull(&cur, si + 1, bi, &mut hulls);
                }
            }
        }
        // Live ranges of the unmanaged locals (no storage
        // statement names them — optimised MIR drops the
        // markers wholesale), from a def/use liveness at the
        // same statement precision as the storage ranges:
        // the hulls of a backward walk per block, seeded
        // with the block-level live-out. These are the
        // ranges native stack colouring derives from an
        // alloca's uses when no lifetime markers remain.
        // The exact live boundaries of the unmanaged
        // locals, per (local, block): a hull would fill the
        // gap between two disjoint live segments in one
        // block (a local the optimiser reused for two
        // temporaries), and the filled gap is exactly what
        // would block their slot sharing.
        let mut live_points: sparagmos_mir::FastMap<
            (usize, usize),
            Vec<usize>,
        > = sparagmos_mir::FastMap::default();
        let mut liveness_computed = false;
        if (0..n).any(|l| !managed[l] && sizes[l].is_some()) {
            liveness_computed = true;
            let words = n.div_ceil(64).max(1);
            let mut uses: Vec<Vec<u64>> =
                vec![vec![0; words]; body.blocks.len()];
            let mut defs: Vec<Vec<u64>> =
                vec![vec![0; words]; body.blocks.len()];
            for (bi, block) in body.blocks.iter().enumerate() {
                // Upward-exposed uses only: a read of a local
                // the block itself has already defined reads
                // the block's own value, so it must not make
                // the local live into the block. The raw
                // union of a block's reads would mark a local
                // defined and read in a later block (the
                // second block-scoped `v`, read by its
                // borrow) live at every boundary of every
                // predecessor block, where it interferes
                // with the first `v` whose range it is
                // actually disjoint from.
                let mut defined = vec![0u64; words];
                for stmt in &block.statements {
                    let mut su = vec![0u64; words];
                    let mut sd = vec![0u64; words];
                    statement_liveness(&stmt.kind, &mut su, &mut sd, n);
                    for w in 0..words {
                        uses[bi][w] |= su[w] & !defined[w];
                        defs[bi][w] |= sd[w];
                        defined[w] |= sd[w];
                    }
                }
                let mut tu = vec![0u64; words];
                let mut td = vec![0u64; words];
                terminator_liveness(&block.terminator, &mut tu, &mut td, n);
                for w in 0..words {
                    uses[bi][w] |= tu[w] & !defined[w];
                    defs[bi][w] |= td[w];
                }
            }
            let mut live_in: Vec<Vec<u64>> =
                vec![vec![0; words]; body.blocks.len()];
            let mut live_out: Vec<Vec<u64>> =
                vec![vec![0; words]; body.blocks.len()];
            loop {
                let mut changed = false;
                for bi in (0..body.blocks.len()).rev() {
                    let mut out = vec![0u64; words];
                    for &s in &succs[bi] {
                        if s < body.blocks.len() {
                            for w in 0..words {
                                out[w] |= live_in[s][w];
                            }
                        }
                    }
                    let mut inn = vec![0u64; words];
                    for w in 0..words {
                        inn[w] = uses[bi][w] | (out[w] & !defs[bi][w]);
                    }
                    if inn != live_in[bi] || out != live_out[bi] {
                        live_in[bi] = inn;
                        live_out[bi] = out;
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
            // Backward walk per block: at each statement
            // boundary, the set of locals live there; a
            // statement's uses join the set and its def
            // leaves it, walking against execution order.
            // Only unmanaged locals are noted: a managed
            // local's hull stays exactly its storage range.
            for (bi, block) in body.blocks.iter().enumerate() {
                let mut cur = live_out[bi].clone();
                let mut tu = vec![0u64; words];
                let mut td = vec![0u64; words];
                terminator_liveness(&block.terminator, &mut tu, &mut td, n);
                for w in 0..words {
                    cur[w] = tu[w] | (cur[w] & !td[w]);
                }
                // A destination is also noted at its defining
                // boundary: the destination's storage is
                // written while the statement reads its
                // sources, so the two coexist at that
                // boundary. Without the note, a local's
                // interval starts one boundary after the
                // statement that creates it, and the
                // temporaries of its own initializer -- whose
                // ranges end at that statement -- read as
                // disjoint from it: the address integer of
                // `let a = &v as *const _ as usize` would
                // share a slot with `v`, and `a`, live across
                // the second scope, would then block the
                // second `v` from that slot (the
                // equal-pointers-unequal shape).
                for l in 0..n {
                    if (cur[l / 64] >> (l % 64) & 1 == 1
                        || td[l / 64] >> (l % 64) & 1 == 1)
                        && !managed[l]
                    {
                        live_points
                            .entry((l, bi))
                            .or_default()
                            .push(block.statements.len());
                    }
                }
                for (si, stmt) in block.statements.iter().enumerate().rev() {
                    let mut su = vec![0u64; words];
                    let mut sd = vec![0u64; words];
                    statement_liveness(&stmt.kind, &mut su, &mut sd, n);
                    for w in 0..words {
                        cur[w] = su[w] | (cur[w] & !sd[w]);
                    }
                    // The defining-boundary note (see the
                    // terminator boundary above) applies to a
                    // statement's destination only when its
                    // value denotes a source local's storage:
                    // a plain value copy's destination holds
                    // the source's value, not its storage, and
                    // noting it at the boundary would make it
                    // interfere with the source it merely
                    // copies -- the source's slot could then
                    // be neither squatted in nor displaced
                    // into by the source's successor (the
                    // displaced-blocker shape).
                    let note_def = def_denotes_storage(&stmt.kind, body);
                    for l in 0..n {
                        if (cur[l / 64] >> (l % 64) & 1 == 1
                            || (note_def
                                && sd[l / 64] >> (l % 64) & 1 == 1))
                            && !managed[l]
                        {
                            live_points.entry((l, bi)).or_default().push(si);
                        }
                    }
                }
            }
        }
        // Strong escapes (populated by the exposure scan
        // below): taken locals a holder of whose reference
        // is live outside the block that takes it, or whose
        // reference escapes the holder graph altogether
        // (stored through a dereference). Such a local's
        // storage can be observed -- and, through a raw
        // pointer formed from the reference, displaced from
        // and written past its end -- at points in the
        // frame's later blocks, where the frame's own
        // temporaries are being stored. A write through
        // such a pointer at a position past the local's end
        // denotes the frame's stack above the local, so the
        // slot assignment keeps a strongly escaping local
        // above every local that does not strongly escape:
        // any other local placed above it would have its
        // own stores land in the escaped local's past-end
        // bytes (and the escaped local's past-end reads
        // would answer with them), where the native layout
        // the past-end and stack-protector shapes encode
        // has only the saved return address and the
        // caller's frame above an escaped local. A taken
        // local whose holders all die inside the take's
        // block (a reference consumed by a scalar-returning
        // call, above all) is not strong: nothing can
        // observe its storage afterwards, and it keeps the
        // ordinary colouring.
        let mut strong_escapes: sparagmos_mir::FastSet<usize> =
            sparagmos_mir::FastSet::default();
        // Address-taken exposure: def/use liveness ends a
        // local's range at the statement that borrows it, but
        // the borrow keeps the storage alive for as long as
        // the reference lives -- the derefs flow through the
        // holder local's value, invisible to def/use. A
        // borrowed local (the cast temporary of `&(a as
        // i32)`) whose range ends at the borrow would share
        // its slot with the very local it must stay distinct
        // from. Extend each unmanaged address-taken local's
        // live points: from just after the take to the end of
        // its block, and -- when the reference escapes the
        // block's holder graph (stored through a
        // dereference) or a holder is live in another block
        // -- every boundary of every block.
        if liveness_computed {
            use std::collections::HashSet;
            // carry[h]: the locals whose storage a reference
            // held in `h` may denote.
            let mut carry: Vec<sparagmos_mir::FastSet<usize>> =
                vec![sparagmos_mir::FastSet::default(); n];
            let mut escapes: sparagmos_mir::FastSet<usize> = sparagmos_mir::FastSet::default();
            let mut takes: Vec<(usize, usize, usize)> = Vec::new();
            fn plain_src(op: &Operand) -> Option<usize> {
                match op {
                    Operand::Copy(p) | Operand::Move(p)
                        if p.projection.is_empty() =>
                    {
                        Some(p.local.0)
                    }
                    _ => None,
                }
            }
            for (bi, block) in body.blocks.iter().enumerate() {
                for (si, stmt) in block.statements.iter().enumerate() {
                    let StatementKind::Assign(dest, rv) = &stmt.kind
                    else {
                        continue;
                    };
                    let dest_deref = dest.projection.iter().any(|s| {
                        matches!(s, ProjectionElem::Deref)
                    });
                    if let Rvalue::Ref(place) = rv {
                        let taken = place.local.0;
                        if taken < n {
                            takes.push((taken, bi, si + 1));
                            if dest_deref {
                                escapes.insert(taken);
                            } else if dest.local.0 < n {
                                carry[dest.local.0].insert(taken);
                            }
                        }
                    }
                    if dest_deref {
                        // A carried reference stored through a
                        // dereference leaves the frame's
                        // holder graph.
                        if let Rvalue::Use(op) = rv {
                            if let Some(s) = plain_src(op) {
                                for &t in &carry[s] {
                                    escapes.insert(t);
                                }
                            }
                        }
                    }
                }
            }
            // Holder propagation to a fixpoint: copies,
            // aggregate fields and call returns carry the
            // references their sources hold.
            loop {
                let mut changed = false;
                for block in &body.blocks {
                    let mut absorb_pairs: Vec<(usize, usize)> =
                        Vec::new();
                    for stmt in &block.statements {
                        let StatementKind::Assign(dest, rv) =
                            &stmt.kind
                        else {
                            continue;
                        };
                        if !dest.projection.is_empty() {
                            continue;
                        }
                        let dest = dest.local.0;
                        match rv {
                            Rvalue::Use(op) => {
                                if let Some(s) = plain_src(op) {
                                    absorb_pairs.push((dest, s));
                                }
                            }
                            Rvalue::AggregateTuple(ops)
                            | Rvalue::ClosureAggregate {
                                operands: ops,
                                ..
                            } => {
                                for op in ops {
                                    if let Some(s) = plain_src(op) {
                                        absorb_pairs.push((dest, s));
                                    }
                                }
                            }
                            Rvalue::AggregateAdt {
                                operands, ..
                            } => {
                                for op in operands {
                                    if let Some(s) = plain_src(op) {
                                        absorb_pairs.push((dest, s));
                                    }
                                }
                            }
                            // A reference formed through a
                            // dereference of another local
                            // (`&*holder`, the raw-pointer
                            // formation over a held reference)
                            // denotes the storage the root
                            // local's value denotes, not the
                            // root's own storage: the
                            // destination carries whatever the
                            // root carries. (A reference to
                            // the root itself is the takes
                            // scan's own record, above.)
                            Rvalue::Ref(place)
                            | Rvalue::Reborrow(place)
                                if place.projection.iter().any(|s| {
                                    matches!(
                                        s,
                                        ProjectionElem::Deref
                                    )
                                }) =>
                            {
                                absorb_pairs.push((dest, place.local.0));
                            }
                            // The transmute family, the
                            // unsizing coercion (the
                            // destination is the operand's
                            // pointer with metadata attached:
                            // the same storage, fattened), the
                            // first-element retargets (an
                            // array pointer re-aimed at its
                            // first element denotes storage
                            // inside the operand's storage),
                            // and the pointer-arithmetic form
                            // are bit-preserving derivations
                            // (`PtrToInt` / `IntToPtr` are
                            // excluded: conversion spells the
                            // plain `as` casts with them too,
                            // and a cast through an integer
                            // keeps the provenance-stripping
                            // reading, so only the forms a
                            // cast never takes -- the enum /
                            // wrapped / reinterpret forms --
                            // carry): the
                            // destination holds the source's
                            // bits (a pointer as an integer,
                            // an integer as a pointer, a
                            // displaced pointer), so whatever
                            // storage the source denoted, the
                            // destination may denote again --
                            // a `transmute` pair through a
                            // `usize` resurfaces the pointer
                            // exactly as the direct holder
                            // would. A plain `as` cast is
                            // not in this family: it is the
                            // provenance-stripping conversion
                            // (see the call exception below),
                            // except between two pointer
                            // types, where it re-types the
                            // same pointer.
                            Rvalue::Materialize(op, _)
                            | Rvalue::PtrField(op, _)
                            | Rvalue::PtrCastUnits(op, _)
                            | Rvalue::PtrFieldBase(op, _)
                            | Rvalue::Unsize(op, _)
                            | Rvalue::PtrFirstElem(op)
                            | Rvalue::PtrFieldFirstElem(op, _)
                            | Rvalue::PtrFirstElemField(op, _)
                            | Rvalue::WrapArrayElems(op)
                            | Rvalue::UnwrapArrayElems(op)
                            | Rvalue::BytesToStr(op)
                            | Rvalue::StrToBytes(op)
                            | Rvalue::EnumToInt(op, ..)
                            | Rvalue::IntToEnum(op, ..)
                            | Rvalue::SliceEnumToInt(op, ..)
                            | Rvalue::SliceIntToEnum(op, ..)
                            | Rvalue::Reinterpret(op, ..)
                            | Rvalue::PtrOffset(op, ..) => {
                                if let Some(s) = plain_src(op) {
                                    absorb_pairs.push((dest, s));
                                }
                            }
                            Rvalue::IntToPtrWrapped {
                                operand: op, ..
                            }
                            | Rvalue::ScalarToPtrWrapped {
                                operand: op, ..
                            }
                            | Rvalue::EnumToPtrWrapped {
                                operand: op, ..
                            }
                            | Rvalue::IntToEnumWrapped {
                                operand: op, ..
                            } => {
                                if let Some(s) = plain_src(op) {
                                    absorb_pairs.push((dest, s));
                                }
                            }
                            Rvalue::Cast(op, ty)
                                if matches!(ty, Ty::Ref(_)) =>
                            {
                                if let Some(s) = plain_src(op) {
                                    absorb_pairs.push((dest, s));
                                }
                            }
                            _ => {}
                        }
                    }
                    // Every call form's destination may
                    // carry the references its arguments held:
                    // a modelled builtin embeds its argument
                    // in the value it returns (a formatting
                    // argument wraps the reference it was
                    // built from) exactly as a collected body
                    // may, so the builtin and trait forms
                    // propagate like the direct call.
                    let call_parts: Option<(Vec<&Operand>, &Place)> =
                        match &block.terminator {
                            TerminatorKind::Call {
                                args,
                                destination,
                                ..
                            }
                            | TerminatorKind::CallBuiltin {
                                args,
                                destination,
                                ..
                            }
                            | TerminatorKind::CallIndirect {
                                args,
                                destination,
                                ..
                            } => Some((
                                args.iter().collect(),
                                destination,
                            )),
                            TerminatorKind::CallTrait {
                                receiver,
                                args,
                                destination,
                                ..
                            } => Some((
                                vec![receiver, args],
                                destination,
                            )),
                            _ => None,
                        };
                    if let Some((args, destination)) = call_parts {
                        if destination.projection.is_empty() {
                            let dest = destination.local.0;
                            // A call whose return type is a
                            // plain scalar does not carry the
                            // reference it consumed: `addr()` /
                            // `expose_provenance()` turn a
                            // pointer into a `usize`, and the
                            // integer that lands in the
                            // destination cannot be dereferenced
                            // back into the taken storage, so
                            // the storage is not kept alive by
                            // the destination's own (possibly
                            // very long) range.
                            let carries = !matches!(
                                body.local_tys.get(dest),
                                Some(
                                    Ty::Unit
                                        | Ty::Bool
                                        | Ty::Int(_)
                                        | Ty::Uint(_)
                                        | Ty::Float(_)
                                        | Ty::Never
                                )
                            );
                            if carries {
                                for op in args {
                                    if let Some(s) = plain_src(op) {
                                        absorb_pairs.push((dest, s));
                                    }
                                }
                            }
                        }
                    }
                    for (dest, s) in absorb_pairs {
                        if dest < n && s < n && dest != s {
                            let adds: Vec<usize> =
                                carry[s].iter().copied().collect();
                            for t in adds {
                                changed |= carry[dest].insert(t);
                            }
                        }
                    }
                }
                if !changed {
                    break;
                }
            }
            // Strong escapes: the deref-stored set,
            // joined in the extension loop below by every
            // taken local a holder of whose reference is
            // live outside the take's block.
            strong_escapes.extend(escapes.iter().copied());
            // The holders' live points as computed from
            // def/use alone, snapshotted before any taken
            // local's extension is added: a taken local's
            // extension is the union of its holders' ranges,
            // and reading the extensions of other taken
            // locals into it would widen it past what any
            // holder actually spans.
            let base_points = live_points.clone();
            for (taken, bi, from) in takes {
                if managed[taken] {
                    continue;
                }
                // The taken storage stays alive exactly as
                // long as a holder of the reference does.
                // A holder in another block used to widen
                // the extension to every boundary of every
                // block, which made two block-scoped locals
                // whose references flow through a call chain
                // (`ptr::from_ref(&v).addr()`: the pointer
                // temporary is live into the next block)
                // interfere with everything -- including
                // each other -- so they could never share a
                // slot. The holders' exact live points are
                // already known, so extend by those instead.
                // Only a reference that escapes the holder
                // graph altogether (stored through a
                // dereference), or one held by a managed
                // local whose storage hull reaches another
                // block (managed ranges are hulls, not exact
                // points), keeps the widen-everywhere
                // reading.
                let mut wide = escapes.contains(&taken);
                let mut holder_points: Vec<(usize, usize)> = Vec::new();
                if !wide {
                    for h in 0..n {
                        if h == taken || !carry[h].contains(&taken) {
                            continue;
                        }
                        if managed[h] {
                            if hulls[h]
                                .iter()
                                .enumerate()
                                .any(|(b, hull)| b != bi && hull.is_some())
                            {
                                wide = true;
                                break;
                            }
                        } else {
                            for (&(l, b), pts) in &base_points {
                                if l == h {
                                    for &pt in pts {
                                        holder_points.push((b, pt));
                                    }
                                }
                            }
                        }
                    }
                }
                if wide || holder_points.iter().any(|&(b, _)| b != bi) {
                    strong_escapes.insert(taken);
                }
                if wide {
                    for (bj, block) in body.blocks.iter().enumerate() {
                        let pts = live_points
                            .entry((taken, bj))
                            .or_default();
                        for b in 0..=block.statements.len() {
                            if !pts.contains(&b) {
                                pts.push(b);
                            }
                        }
                    }
                } else {
                    let block_len = body.blocks[bi].statements.len();
                    // The extension within the take block does
                    // not always have to run to the block's
                    // end: the storage only needs to stay
                    // distinct while a holder can still
                    // observe it. When every holder is an
                    // unmanaged local whose exact live points
                    // are known (a managed holder's range is a
                    // hull, not points) and no holder ever
                    // dereferences the taken storage, the
                    // holders' last live point in this block
                    // is the storage's real horizon -- past it
                    // the reference survives only as an
                    // integer or not at all, and extending
                    // further would scatter a later
                    // block-scoped local whose scope is
                    // disjoint (the `&v as *const _ as usize`
                    // scopes, whose holders die at the cast
                    // mid-block and whose second scope must
                    // be free to take the slot).
                    let mut cap = block_len;
                    {
                        // The denoting locals of this storage:
                        // its direct holders and everything a
                        // reference formed through one of them
                        // flows into. The cap may only use
                        // their points when none of them is
                        // managed (a managed range is a hull,
                        // not points) and nothing ever
                        // dereferences the storage through one
                        // of them.
                        let denoting = denoting_locals(&carry, taken);
                        if !denoting.iter().any(|&h| managed[h])
                            && !body_derefs_carrier(body, &denoting)
                        {
                            let last = base_points
                                .iter()
                                .filter(|((l, b), _)| {
                                    *b == bi && denoting.contains(l)
                                })
                                .flat_map(|(_, pts)| pts.iter().copied())
                                .max();
                            if let Some(last) = last {
                                cap = last.max(from);
                            }
                        }
                    }
                    let pts =
                        live_points.entry((taken, bi)).or_default();
                    for b in from..=cap {
                        if !pts.contains(&b) {
                            pts.push(b);
                        }
                    }
                    for (b, pt) in holder_points {
                        let pts =
                            live_points.entry((taken, b)).or_default();
                        if !pts.contains(&pt) {
                            pts.push(pt);
                        }
                    }
                }
            }
        }
        // Two locals interfere when some block has both live
        // at a common boundary. An unmanaged local whose
        // liveness was not computed (no sized unmanaged
        // local exists to price) keeps the live-throughout
        // reading and interferes with every other.
        let interferes = |a: usize, b: usize| -> bool {
            if (!managed[a] && !liveness_computed)
                || (!managed[b] && !liveness_computed)
            {
                return true;
            }
            if managed[a] && managed[b] {
                for bi in 0..body.blocks.len() {
                    if let (Some((f1, l1)), Some((f2, l2))) =
                        (hulls[a][bi], hulls[b][bi])
                    {
                        if f1 <= l2 && f2 <= l1 {
                            return true;
                        }
                    }
                }
                return false;
            }
            // Any pair involving an unmanaged local compares
            // its exact live boundaries against the other
            // side: another unmanaged local's boundaries, or
            // a managed local's (continuous) storage hull.
            let (u, other) = if !managed[a] { (a, b) } else { (b, a) };
            for (&(l, bi), pts) in &live_points {
                if l != u {
                    continue;
                }
                if !managed[other] {
                    if let Some(opts) = live_points.get(&(other, bi)) {
                        if pts.iter().any(|p| opts.contains(p)) {
                            return true;
                        }
                    }
                } else if let Some((f, last)) = hulls[other][bi] {
                    if pts.iter().any(|p| f <= *p && *p <= last) {
                        return true;
                    }
                }
            }
            false
        };
        // Slot assignment in local order: the order the
        // compiler creates a function's allocas and lays out
        // its frame. A local takes the lowest existing slot
        // that holds it and whose occupants it does not
        // interfere with; failing that, it opens a slot of
        // its own size at the current extent. Stack colouring
        // then shows up only as this reuse rule: two
        // sequential temporaries of a size class land in the
        // same slot, the second finding the first's slot
        // free, so addresses the compiler makes coincide do
        // coincide here.
        // Two other orders misprice real shapes. Placing
        // largest-first with best fit let a small temporary
        // squat inside a larger local's slot -- one whose
        // range had not even begun -- and its same-sized
        // successor, which does interfere with the larger
        // local, was scattered to a different slot. Placing
        // in live-range start order let the swarm of
        // entry-block temporaries claim every low offset
        // first and pushed a large long-lived local to an
        // offset with an arbitrary alignment residue, which
        // address arithmetic on packed fields observes.
        let order: Vec<usize> = (0..n)
            .filter(|&l| {
                sizes[l].is_some() && !strong_escapes.contains(&l)
            })
            .chain((0..n).filter(|&l| {
                sizes[l].is_some() && strong_escapes.contains(&l)
            }))
            .collect();
        let mut slots: Vec<Option<u64>> = vec![None; n];
        let mut placed: Vec<(u64, u64, Vec<usize>)> = Vec::new();
        let mut extent: u64 = 0;
        for l in order {
            let size = sizes[l].unwrap_or(0);
            let align = aligns[l].max(1);
            // A strongly escaping local shares a slot only
            // with other strong escapes, and no other local
            // shares a strong escape's slot: the two groups
            // occupy disjoint bands of the frame, the strong
            // band above the plain band (strong locals are
            // placed last, and a fresh slot opens at the
            // current extent).
            let strong_l = strong_escapes.contains(&l);
            // First fit in offset order: the lowest slot
            // that holds the local and whose occupants it
            // does not interfere with. Slots are created in
            // offset order, so the scan is in offset order.
            // Among the slots a plain first fit could take,
            // prefer one already holding a local of this
            // local's own size: sequential temporaries of a
            // size class land together, which is the slot
            // the size class's colouring reuses. A larger
            // slot that merely fits (a pointer temporary's
            // slot, say) is only the fallback.
            let mut first_fit: Option<usize> = None;
            let mut first_fit_same_size: Option<usize> = None;
            for (si, (off, ssize, occupants)) in placed.iter().enumerate() {
                if *ssize >= size
                    && *off % align == 0
                    && occupants.iter().all(|&o| {
                        !interferes(l, o)
                            && strong_escapes.contains(&o) == strong_l
                    })
                {
                    if first_fit.is_none() {
                        first_fit = Some(si);
                    }
                    if occupants.iter().any(|&o| sizes[o] == Some(size)) {
                        first_fit_same_size = Some(si);
                        break;
                    }
                }
            }
            let mut chosen: Option<usize> = first_fit_same_size;
            // Displacement: a slot that holds the local but
            // is blocked only by some of its occupants --
            // the classic case is a short-lived temporary
            // squatting in a long-lived local's slot, which
            // then blocks the temporary's own successor
            // (the two block-scoped `v`s of the
            // equal-pointers-unequal family: the first `v`
            // shares the slot of the `usize` its address is
            // stored into, and the second `v`, whose range
            // overlaps that `usize`, is scattered to a
            // different slot, so two addresses the
            // compiler's stack colouring makes coincide
            // come out unequal). Move the blockers -- which
            // pairwise do not interfere, as they shared the
            // slot -- to a fresh slot of their own and give
            // this local the contested slot. The blockers
            // keep a slot of their size class; only their
            // offset changes. A placement displaces at
            // most once and each local is placed once, so
            // the assignment terminates even though a
            // blocker may itself be displaced again by a
            // later placement.
            if chosen.is_none() && !strong_l {
                // Among the slots that hold the local, prefer
                // the one already holding the most non-blocking
                // occupants, and among those the one with the
                // fewest blockers: the local then joins the
                // slot of its disjoint-range predecessors in
                // its size class (the two `v`s above) rather
                // than an unrelated slot that merely fits.
                let mut best: Option<(usize, Vec<usize>)> = None;
                for si in 0..placed.len() {
                    let (off, ssize, occupants) =
                        (placed[si].0, placed[si].1, placed[si].2.clone());
                    if ssize < size || off % align != 0 {
                        continue;
                    }
                    let blockers: Vec<usize> = occupants
                        .iter()
                        .copied()
                        .filter(|&o| interferes(l, o))
                        .collect();
                    if blockers.is_empty() {
                        continue;
                    }
                    let better = match &best {
                        None => true,
                        Some((bsi, bb)) => {
                            let free = occupants.len() - blockers.len();
                            let bfree = placed[*bsi].2.len() - bb.len();
                            free > bfree || (free == bfree && blockers.len() < bb.len())
                        }
                    };
                    if better {
                        best = Some((si, blockers));
                    }
                }
                if let Some((si, blockers)) = best {
                    // Displacement preempts a plain first fit
                    // only when the contested slot holds a
                    // non-blocking occupant of this local's
                    // own size -- a disjoint predecessor in
                    // its size class (the first block-scoped
                    // `v` for the second, behind the long-lived
                    // `usize` that took its address) -- since
                    // that is the slot the colouring reuses
                    // for the size class, ahead of an
                    // unrelated larger slot that merely fits
                    // (the `ptr::from_ref` temporary's slot in
                    // the provenance shapes of the same
                    // family). With no first fit at all,
                    // displacement is the only reuse and runs
                    // as before.
                    let preempt = first_fit.is_none()
                        || placed[si].2.iter().any(|&o| {
                            !blockers.contains(&o)
                                && sizes[o] == Some(size)
                        });
                    if preempt {
                    let fsize = blockers
                        .iter()
                        .map(|&b| sizes[b].unwrap_or(0))
                        .max()
                        .unwrap_or(0);
                    let falign = blockers
                        .iter()
                        .map(|&b| aligns[b].max(1))
                        .max()
                        .unwrap_or(1);
                    if let Ok(foff) = u64::try_from(align_up_u128(
                        u128::from(extent),
                        falign,
                    )) {
                        placed[si].2.retain(|o| !blockers.contains(o));
                        for &b in &blockers {
                            slots[b] = Some(foff);
                        }
                        placed.push((foff, fsize, blockers));
                        if let Some(e) = foff.checked_add(fsize) {
                            extent = e;
                        }
                        chosen = Some(si);
                    }
                    }
                }
                if chosen.is_none() {
                    chosen = first_fit;
                }
            }
            match chosen {
                Some(si) => {
                    slots[l] = Some(placed[si].0);
                    placed[si].2.push(l);
                }
                None => {
                    let off =
                        u64::try_from(align_up_u128(u128::from(extent), align))
                            .ok()?;
                    slots[l] = Some(off);
                    extent = off.checked_add(size)?;
                    placed.push((off, size, vec![l]));
                }
            }
        }
        // A frame always occupies some stack (the return
        // address and saved registers natively), so a callee's
        // slots never coincide with its caller's: the extent
        // is at least one slot of the frame alignment.
        let extent = u64::try_from(align_up_u128(u128::from(extent), 16).max(16))
            .ok()?;
        // The per-local declarations, from the size pass
        // above (its chain is the declaration derivation's:
        // see the `decls` field), and the sharing map: an
        // offset held by two or more locals is a shared slot.
        let decls: Vec<Option<LocalDecl>> = sizes
            .iter()
            .enumerate()
            .map(|(i, size)| {
                size.map(|size| {
                    let ty = body.local_tys[i].clone();
                    let tuple_elems = match &ty {
                        Ty::Tuple(ts) => self
                            .tuple_layout(ts)
                            .map(|(elems, _)| std::rc::Rc::new(elems)),
                        _ => None,
                    };
                    LocalDecl {
                        ty,
                        size,
                        tuple_elems,
                    }
                })
            })
            .collect();
        let mut offset_counts: sparagmos_mir::FastMap<u64, u32> =
            sparagmos_mir::FastMap::default();
        for off in slots.iter().flatten() {
            *offset_counts.entry(*off).or_insert(0) += 1;
        }
        let shared: Vec<bool> = slots
            .iter()
            .map(|slot| {
                slot.is_some_and(|off| {
                    offset_counts.get(&off).copied().unwrap_or(0) > 1
                })
            })
            .collect();
        Some(SlotLayout {
            slots,
            extent,
            align: aligns.iter().copied().max().unwrap_or(1),
            decls,
            shared,
        })
    }


    /// The address of the storage a target denotes (see
    /// [`Self::pointer_address`]).
    pub(crate) fn target_address(
        &self,
        frames: &[Frame],
        target: &RefTarget,
        leaf_ty: Option<&Ty>,
    ) -> Option<u64> {
        match target {
            RefTarget::Place {
                frame,
                local,
                projection,
            } => {
                let (func, base) = self
                    .frame_info
                    .borrow()
                    .get(frame)
                    .map(|(f, b)| (f.clone(), *b))?;
                let body = self.program().get(&func)?;
                let root_ty = body.local_tys.get(*local)?;
                if self.ty_size_full(root_ty) == Some(0) {
                    let align = self.ty_align(root_ty)?;
                    return Some(dangling_displaced(align, projection));
                }
                let root_elem_size = body
                    .local_elem_sizes
                    .get(*local)
                    .copied()
                    .flatten();
                let root_elem_align = body
                    .local_elem_aligns
                    .get(*local)
                    .copied()
                    .flatten();
                // An element position in a `Vec` value held
                // in this local denotes the vector's data
                // buffer — a heap allocation in the guest's
                // semantics, not the local's own storage — so
                // it addresses from the buffer's own base (see
                // `vec_buffer_address`), not from the local's
                // slot: the slot is sized by the `Vec` value's
                // footprint, and walking a buffer-sized
                // element space from it addresses the buffer's
                // positions over every neighbouring storage.
                // Only the frame-carrying entry points can
                // see the root's current value.
                if let Some(addr) = self.vec_buffer_address(
                    frames,
                    *frame,
                    *local,
                    projection,
                    root_ty,
                    root_elem_size,
                    root_elem_align,
                    leaf_ty,
                ) {
                    return Some(addr);
                }
                // A first-element position in an empty
                // sequence value denotes a buffer the value
                // does not have: its address is the element
                // type's dangling address (see
                // `empty_sequence_address`). Only the
                // frame-carrying entry points can see the
                // root's current value.
                if let Some(addr) = self.empty_sequence_address(
                    frames, *frame, *local, projection, root_ty,
                ) {
                    return Some(addr);
                }
                let layout = self.slot_layout(&func)?;
                let slot = layout.slots.get(*local).copied()??;
                let root_field_layouts = body.local_field_layouts.get(*local);
                let offset = self
                    .projection_offset_with_root_layout(
                        Some(root_ty),
                        projection,
                        leaf_ty,
                        root_elem_size,
                        root_field_layouts,
                    )
                    .or_else(|| {
                        let root = frames
                            .iter()
                            .find(|f| f.id == *frame)
                            .and_then(|f| self.local_value_opt(f, *local));
                        self.hybrid_projection_offset(
                            Some(root_ty),
                            root.as_ref(),
                            projection,
                            leaf_ty,
                        )
                    })?;
                // The address is about to escape as a
                // pointer: a value for this local that lives
                // only in the handle table has no byte image
                // at the address, so promote it into the slot
                // first (see `promote_local_to_slot`).
                self.promote_local_to_slot(frames, *frame, *local);
                displaced(base.checked_add(slot)?, offset)
            }
            RefTarget::Static { name, projection } => {
                // The type tables are keyed by the static's
                // own name; a thread-local's key names its
                // owning thread first (see `static_address`).
                let base_name = name
                    .strip_prefix("\u{1}tls\u{1}")
                    .and_then(|rest| rest.split_once('\u{1}').map(|(_, n)| n))
                    .unwrap_or(name);
                let root_ty = self.program().static_tys.get(base_name);
                let offset = self
                    .projection_offset(root_ty, projection, leaf_ty)
                    .or_else(|| {
                        self.projection_offset(None, projection, leaf_ty)
                    })
                    .or_else(|| {
                        let stored = self.static_value(name).ok();
                        self.hybrid_projection_offset(
                            root_ty,
                            stored.as_ref(),
                            projection,
                            leaf_ty,
                        )
                    })?;
                displaced(self.static_address(name), offset)
            }
            RefTarget::Alloc { id, projection } => {
                if let Some((size, align)) = self.alloc_layout(*id) {
                    if size == 0 {
                        return Some(dangling_displaced(align, projection));
                    }
                } else if let Some(Ty::Slice(elem)) = self.alloc_ty(*id) {
                    // No layout on record because the pointee
                    // is unsized: a slice allocation with no
                    // recorded layout is a zero-length slice
                    // box, whose buffer is the element type's
                    // dangling address. (The stored value
                    // cannot decide this: a freshly allocated
                    // real buffer also stores a scalar-free
                    // placeholder until it is written.)
                    if let Some(align) = self.ty_align(&elem) {
                        return Some(dangling_displaced(align, projection));
                    }
                }
                let root_ty = self.alloc_ty(*id);
                // An element block's recorded type is its
                // ELEMENT type (the denomination the
                // sequence accesses record, see
                // `read_seq_at_with_elem`): the walk root
                // must be the sequence of those elements,
                // not the element itself. Walked as the
                // element, a reference element's `Index`
                // step denominates through the reference
                // (a `&u8` element's step priced at the
                // `u8` target's one byte), and every
                // address over the block -- a `Vec<&T>`
                // buffer above all -- misprices by the
                // target's size instead of the pointer's.
                let root_ty = match &root_ty {
                    Some(t)
                        if self.is_elem_block(*id)
                            && !matches!(t, Ty::Array(..) | Ty::Slice(..)) =>
                    {
                        Some(Ty::Slice(Box::new(t.clone())))
                    }
                    _ => root_ty,
                };
                // An element block's positions price in the
                // block's own denomination -- the translation
                // the read and write paths apply (see
                // `elem_block_projection`), walked from the
                // block's element sequence: the recorded type
                // where one is on record, else a sequence of
                // the recorded element width. The generic
                // walks below denominate an element step from
                // the leaf type alone, and a type-erased
                // (unit) leaf denominates nothing, so a
                // position formed as an element step plus a
                // byte displacement -- the end of a path's
                // file stem, whose address `set_extension`
                // subtracts from the buffer's start --
                // collapses onto the displacement alone.
                // A projection the translation leaves
                // structural (field steps into an element)
                // declines here and keeps the generic walks.
                // One structural form is still a position
                // this branch owns: a projection whose
                // every step denotes position zero -- an
                // element-0 step, the field-0 entries of
                // the pointee's wrapper chain -- is the
                // block's base itself, the pointer a
                // buffer's stored data pointer carries.
                // The generic walks denominate a field
                // step from the element type alone, and a
                // byte element has no fields, so the bare
                // base declined whole and its callers fell
                // back to interning the pointer value --
                // an address in a different space from the
                // same block's displaced positions, which
                // is what a stem-end-minus-start
                // subtraction in `set_extension` reads as
                // the buffer's full length (or worse).
                // A lone byte offset over an element block
                // denotes the block's byte position of that
                // offset (see `elem_block_projection`): the
                // translation below folds it into an element
                // index for the sequence walks, but priced
                // against the block's recorded element type
                // the fold re-denominates a byte position in
                // the block's elements -- a raw table's
                // control pointer, byte arithmetic over the
                // table's base, priced in bucket elements
                // once the bucket copy recorded the bucket
                // type as the block's own, lands outside the
                // allocation altogether. The address walk
                // prices the form as spelled: in bytes.
                if self.is_elem_block(*id) {
                    if let [RefProj::ByteOffset(d)] =
                        projection.as_slice()
                    {
                        return displaced(
                            self.alloc_address(*id)?,
                            *d,
                        );
                    }
                    let block_root = root_ty.clone().or_else(|| {
                        self.elem_block_width(*id).and_then(|width| {
                            let elem = match width {
                                1 => Ty::Uint(UintTy::U8),
                                2 => Ty::Uint(UintTy::U16),
                                4 => Ty::Uint(UintTy::U32),
                                8 => Ty::Uint(UintTy::U64),
                                16 => Ty::Uint(UintTy::U128),
                                _ => return None,
                            };
                            Some(Ty::Slice(Box::new(elem)))
                        })
                    });
                    if let Some(block_root) = block_root {
                        let translated =
                            self.elem_block_projection(*id, projection);
                        if !translated.is_empty()
                            && translated.iter().all(|step| {
                                matches!(
                                    step,
                                    RefProj::Index(0) | RefProj::Field(0)
                                )
                            })
                        {
                            return displaced(
                                self.alloc_address(*id)?,
                                0,
                            );
                        }
                        if let Some(offset) = self.projection_offset(
                            Some(&block_root),
                            &translated,
                            leaf_ty,
                        ) {
                            return displaced(
                                self.alloc_address(*id)?,
                                offset,
                            );
                        }
                    }
                }
                let offset = self
                    .projection_offset(root_ty.as_ref(), projection, leaf_ty)
                    .or_else(|| {
                        let stored = self.alloc_value(*id);
                        self.hybrid_projection_offset(
                            root_ty.as_ref(),
                            stored.as_ref(),
                            projection,
                            leaf_ty,
                        )
                    })?;
                displaced(self.alloc_address(*id)?, offset)
            }
            RefTarget::Value(base, projection) => {
                // A materialised view of a value tree (see
                // `note_value_origin`) prices as the position
                // it denotes in its parent, not as the fresh
                // value it was materialised as: substitute the
                // parent, with the recorded steps prepended to
                // the target's own projection.
                let (base_owned, projection_owned) =
                    self.denominated_value_target(base, projection);
                let base = &base_owned;
                let projection = &projection_owned;
                // A fat pointer's element positions are
                // positions in its pointee, not slots of the
                // fat value (see the FatRef arm of
                // `project_value`): the root position -- the
                // empty projection a data pointer extracted
                // from the fat value arrives with, byte
                // displacements included once the caller has
                // split them off -- and every element step
                // (an index, a byte displacement, a subslice)
                // address as the base pointer addresses plus
                // the step's own displacement, so a data
                // pointer extracted from a slice constant
                // compares equal to the pointer its windows
                // denominate from, and an element reference
                // into it lands at the element. (The shape
                // was first recorded for empty slice
                // constants and their dangling pointers; the
                // position is the base at any length.)
                // Rooting the position at the fat value's own
                // interned address instead split it from the
                // base's root by the fat value's footprint.
                // A base that is a bare aggregate value has
                // no address of its own in the pointer walk,
                // so it prices as the value-rooted reference
                // to the same aggregate -- the root every
                // window over the slice denominates from.
                if let Value::FatRef { base: inner, .. } = base {
                    let element_position = projection.iter().all(|step| {
                        matches!(
                            step,
                            RefProj::Index(_)
                                | RefProj::ByteOffset(_)
                                | RefProj::Subslice { .. }
                        )
                    });
                    if element_position {
                        if let Some(root) = self
                            .pointer_address(frames, inner, leaf_ty)
                            .or_else(|| {
                                self.pointer_address(
                                    frames,
                                    &Value::Ref(RefTarget::value(
                                        (**inner).clone(),
                                    )),
                                    leaf_ty,
                                )
                            })
                        {
                            if projection.is_empty() {
                                return Some(root);
                            }
                            if let Some(offset) = self
                                .hybrid_projection_offset(
                                    None,
                                    Some(base),
                                    projection,
                                    leaf_ty,
                                )
                                .or_else(|| {
                                    self.projection_offset(
                                        None, projection, leaf_ty,
                                    )
                                })
                            {
                                return displaced(root, offset);
                            }
                        }
                    }
                }
                // A scalar-free value tree is zero-sized
                // storage: every position in it — the root
                // included — is the dangling address of the
                // pointee's alignment, as a reference to a
                // zero-sized constant temporary (a `&()`, a
                // zero-sized struct value, an empty array
                // constant) is natively.
                if !value_tree_has_scalar(base) {
                    if let Some(align) =
                        leaf_ty.and_then(|t| self.ty_align(t))
                    {
                        return Some(dangling_displaced(align, projection));
                    }
                }
                // The root addresses as the bare value itself
                // does (its interned const-region address);
                // the projection's displacement is arithmetic
                // where derivable.
                let root =
                    self.intern_value_address(base, self.demand_align(leaf_ty))?;
                if projection.is_empty() {
                    return Some(root);
                }
                // The base value denominates its own
                // positions first (the hybrid walk, as the
                // other root arms end in): a byte string's
                // elements are bytes and a constant block's
                // displaced positions are byte positions,
                // whatever the caller's declared pointee type
                // claims. The backward walk's leaf
                // denomination remains for the positions the
                // value itself cannot denominate. Pricing a
                // sequence step from the caller's leaf alone
                // splits one position into two addresses (a
                // `*const ()` caller denominates a byte
                // position as zero-sized; the byte slice's own
                // caller denominates it in bytes).
                let offset = self
                    .hybrid_projection_offset(
                        None,
                        Some(base),
                        projection,
                        leaf_ty,
                    )
                    .or_else(|| {
                        self.projection_offset(None, projection, leaf_ty)
                    })?;
                displaced(root, offset)
            }
            RefTarget::Address(addr) => Some(self.address_word(*addr)),
            RefTarget::Null => Some(0),
        }
    }

    /// The real address of a static storage's base, carved
    /// from the statics region of the guest address space:
    /// at load for every static the program's tables name
    /// (see [`Self::init_address_space`]), or on first demand
    /// for a name the load pass did not cover. Each static
    /// occupies at least its alignment's worth of the region,
    /// so distinct statics — zero-sized ones included — never
    /// share an address, and none lands on the dangling
    /// address its alignment would name.
    pub(crate) fn static_address(&self, name: &str) -> u64 {
        if let Some(a) = self.static_addrs.borrow().get(name) {
            return *a;
        }
        // A thread-local storage's key names its owning thread
        // before the static's own name (see `tls_store_key`); the
        // program's tables are keyed by the static's name alone.
        let base_name = name
            .strip_prefix("\u{1}tls\u{1}")
            .and_then(|rest| rest.split_once('\u{1}').map(|(_, n)| n))
            .unwrap_or(name);
        let (size, align) = match self.program().static_tys.get(base_name) {
            Some(ty) => (
                self.ty_size_full(ty).unwrap_or(0),
                self.ty_align(ty).unwrap_or(8),
            ),
            None => (0, 8),
        };
        // A foreign static whose seed is a whole-static
        // reference to another static (the in-session
        // definition its import binds to, see the driver's
        // `foreign_static_seed`) denotes that definition's
        // storage: its address is the definition's address,
        // not a slot of its own.
        if let Some(Constant::StaticRef {
            name: other,
            projection,
            len: None,
        }) = self.program().static_seeds.get(base_name)
        {
            if other != base_name && projection.is_empty() {
                let addr = self.static_address(other);
                self.static_addrs
                    .borrow_mut()
                    .insert(name.to_string(), addr);
                return addr;
            }
        }
        // The alignment the static's own attributes demand can
        // exceed its type's (`#[rustc_align_static(N)]`): a
        // native linker places the storage at the greater
        // alignment, and a guest that checks the address of such
        // a static (or of a foreign declaration bound to its
        // storage) observes exactly that.
        let align = match self.program().static_aligns.get(base_name) {
            Some(declared) => align.max(*declared),
            None => align,
        };
        let extent = size.max(align).max(1);
        let addr = {
            let mut mem = self.memory.borrow_mut();
            mem.alloc_static(extent, align)
                .or_else(|| mem.alloc(extent, align))
                .expect("guest address space exhausted for a static")
        };
        self.static_addrs
            .borrow_mut()
            .insert(name.to_string(), addr);
        self.static_ranges
            .borrow_mut()
            .entry(addr)
            .or_insert_with(|| (base_name.to_string(), extent));
        addr
    }

    /// The (size, align) an allocation was created with,
    /// from whichever record in its GuestMemory table entry
    /// covers it: the raw layout the allocator builtins
    /// recorded, the box builtins' pointee layout, or the
    /// recorded pointee type.
    pub(crate) fn alloc_layout(&self, id: u64) -> Option<(u64, u64)> {
        let info = self.alloc_entry(id)?;
        if let Some(l) = info.layout {
            return Some(l);
        }
        if let Some(l) = info.box_layout {
            return Some(l);
        }
        let ty = info.ty?;
        Some((self.ty_size_full(&ty)?, self.ty_align(&ty)?))
    }

    /// The (size, align) an allocation was created with, from
    /// the creation records only: the raw layout the allocator
    /// builtins recorded, or the box builtins' pointee layout.
    /// Unlike [`Self::alloc_layout`] this never falls back to
    /// the recorded type: a creation layout spans the whole
    /// block, while a recorded type may name only its element
    /// (see `elem_block_byte_view_ty`).
    pub(crate) fn alloc_creation_layout(&self, id: u64) -> Option<(u64, u64)> {
        let info = self.alloc_entry(id)?;
        info.layout.or(info.box_layout)
    }

    /// Record the layout a raw allocation was created with,
    /// in its GuestMemory table entry. The record is the
    /// creation's own size truth: when it exceeds the carve
    /// (in extent, or in the alignment the carve must
    /// satisfy) and the allocation's address has not been
    /// exposed yet, the carve is re-carved to the recorded
    /// layout (a creation that inserts a value first and
    /// records its size afterwards — the flat byte
    /// inserts — must not leave the storage smaller than
    /// the content, nor under-aligned for it).
    pub(crate) fn record_alloc_layout(&self, id: u64, size: u64, align: u64) {
        let Some(addr) = self.alloc_addrs.borrow().get(&id).copied() else {
            return;
        };
        self.memory
            .borrow_mut()
            .set_entry_layout(addr, Some((size, align)));
        let needed = size.max(align).max(1);
        let (extent, carve_align) = self
            .heap_ranges
            .borrow()
            .get(&addr)
            .map(|&(_, e, a)| (e, a))
            .unwrap_or((0, 1));
        if (needed != extent || align > carve_align)
            && !self.alloc_exposed.borrow().contains(&id)
        {
            self.recarve_alloc(id, needed, align);
        }
    }

    /// The real address of an allocation's base (see the
    /// `alloc_addrs` field): the allocation was carved from
    /// the heap region of the guest address space at
    /// creation (see `alloc_insert`), occupying its layout's
    /// extent (at least its alignment's worth, so two live
    /// allocations never share an address), and a freed
    /// allocation's range returns to the allocator exactly
    /// as a native free returns it. Demanding the address
    /// marks the allocation exposed: its carve can no
    /// longer move. `None` only when the id names no live
    /// allocation.
    pub(crate) fn alloc_address(&self, id: u64) -> Option<u64> {
        if let Some(a) = self.alloc_addrs.borrow().get(&id).copied() {
            self.alloc_exposed.borrow_mut().insert(id);
            return Some(a);
        }
        // Allocations are carved at creation; an id with no
        // address names no live allocation.
        None
    }

    /// The address of an element position in the data buffer
    /// of a `Vec` value held in a frame local (see
    /// [`Self::target_address`]): the buffer's base in the
    /// heap region plus the projection's byte displacement,
    /// so one buffer has one address base and its positions sit
    /// at exact element steps from it. `None` when the root
    /// is not a `Vec` place holding a vector value, the
    /// projection does not step into the buffer (its first
    /// structural step is not an element step — a position
    /// in the `Vec` value's own fields denotes the local's
    /// storage, not the buffer), or the element size cannot
    /// be priced. A zero-capacity vector has no buffer: every
    /// element position prices from the element type's
    /// dangling address displaced by the projection's
    /// offset, so an empty buffer has the one price domain
    /// too.
    fn vec_buffer_address(
        &self,
        frames: &[Frame],
        frame_id: u64,
        local: usize,
        projection: &[RefProj],
        root_ty: &Ty,
        root_elem_size: Option<u64>,
        root_elem_align: Option<u64>,
        leaf_ty: Option<&Ty>,
    ) -> Option<u64> {
        let Ty::Adt(name) = root_ty else {
            return None;
        };
        if name.as_str() != "std::vec::Vec" && name.as_str() != "alloc::vec::Vec" {
            return None;
        }
        match projection.first() {
            Some(RefProj::Index(_)) | Some(RefProj::Subslice { .. }) => {}
            None => {
                // The bare `Vec` place, priced as a pointer
                // to the vector's element storage: the data
                // pointer of a slice the guest formed by
                // deref-coercing the vector itself (`&*vec`,
                // and the thin pointer `as_ptr` extracts from
                // that fat pointer). It denotes the buffer's
                // first element, not the vector value's own
                // storage -- pricing it from the local's slot
                // would put the buffer's span over the slot
                // space, where a neighbouring local's slot
                // can fall inside it (two live vectors
                // coloured one vector-width apart read as
                // overlapping ranges to the
                // `copy_nonoverlapping` precondition). The
                // leaves that denote the element storage are
                // the element type itself and the slice of
                // it (a fat pointer's own pricing). A bare
                // place priced with any other leaf -- the
                // `Vec` type itself, a field type, the
                // type-erased unit pointee of the `*const ()`
                // a core precondition capture prices
                // through -- keeps the slot price below: the
                // erased capture names the pointer's own
                // target object (the vector header, for this
                // place), not its buffer, and pricing it as
                // the buffer would read two distinct
                // vectors' header ranges over their buffers'
                // dense carve domain, where the buffers sit
                // a few bytes apart and a header-sized range
                // over each reads as overlapping.
                let leaf = leaf_ty?;
                let (_, elem_ty) = self.sequence_elem(&WalkTy::Ty(root_ty.clone()))?;
                let denotes_elements = match (&elem_ty, leaf) {
                    (WalkTy::Ty(elem), _) => {
                        leaf == elem
                            || matches!(leaf, Ty::Slice(inner) if &**inner == elem)
                    }
                    _ => false,
                };
                if !denotes_elements {
                    return None;
                }
            }
            _ => return None,
        }
        let frame = frames.iter().find(|f| f.id == frame_id)?;
        // The storage extent the held vector value accounts
        // (its capacity), in either of the value model's two
        // vector forms — the dense aggregate form, whose
        // extent is its element list, and the sparse form,
        // which records it. This is the capacity every other
        // capacity question in the model answers with (see
        // `vec_stored_len`).
        let cap = crate::builtins::vec_stored_len(&self.local_value_opt(frame, local)?)?;
        // The element denomination: the root type's own
        // walk first (it resolves through the one recorded
        // instance of the `Vec` type), then the element size
        // and alignment conversions recorded for the local
        // (the records that exist precisely because the IR
        // root type drops the generic arguments), then the
        // operand's declared pointee type. A program holding
        // several `Vec` instances denominates through the
        // fallbacks: the bare root name alone is ambiguous
        // there. The pointee leaf denominates only when it
        // names a type: the type-erased unit pointee the
        // core pointer helpers price through (`*const ()`)
        // denominates nothing -- its size 0 and alignment 1
        // are not the element's, and pricing an empty
        // buffer's dangling address with them reports the
        // buffer of a `Vec<usize>` at address 1, which the
        // guest's own alignment precondition checks reject.
        let seq = self.sequence_elem(&WalkTy::Ty(root_ty.clone()));
        let leaf_denom = match leaf_ty {
            Some(Ty::Unit) | None => None,
            Some(t) => Some(t),
        };
        let elem_size = seq
            .as_ref()
            .and_then(|(size, _)| *size)
            .or(root_elem_size)
            .or_else(|| leaf_denom.and_then(|t| self.ty_size_full(t)))?;
        let align = seq
            .as_ref()
            .and_then(|(_, elem_ty)| match elem_ty {
                WalkTy::Ty(t) => self.ty_align(t),
                WalkTy::Tag(tag) => {
                    u64::try_from(self.layout_of(tag)?.1).ok()
                }
            })
            .or(root_elem_align)
            .or_else(|| leaf_denom.and_then(|t| self.ty_align(t)))?;
        let offset = self.projection_offset_with_root_elem(
            Some(root_ty),
            projection,
            leaf_ty,
            root_elem_size,
        )?;
        if cap == 0 {
            return displaced(dangling_address(align), offset);
        }
        let base = self.buffer_address(frame_id, local, cap, elem_size, align);
        displaced(base, offset)
    }

    /// The real address of the data buffer of the `Vec`
    /// value held in the (`frame`, `local`) place, carved
    /// from the heap region of the guest address space on
    /// first pricing: each buffer reserves its capacity's
    /// extent (`cap x elem_size` — the extent the guest can
    /// observe the buffer spanning), so two live buffers'
    /// ranges never overlap, and a buffer's positions
    /// address at exact element steps from the one base for
    /// as long as the value stays in its local. A buffer
    /// keeps the base and the extent it was first priced
    /// with; a growth past that extent after first pricing
    /// is the one approximation, of the same kind
    /// [`Self::alloc_address`] documents for an allocation
    /// whose layout is unknown.
    fn buffer_address(
        &self,
        frame: u64,
        local: usize,
        cap: u128,
        elem_size: u64,
        elem_align: u64,
    ) -> u64 {
        if let Some(a) = self.buffer_addrs.borrow().get(&(frame, local)) {
            return *a;
        }
        let align = elem_align.max(1);
        let extent = u64::try_from(
            u128::from(elem_size)
                .saturating_mul(cap)
                .max(u128::from(align))
                .max(1),
        )
        .unwrap_or(u64::MAX);
        let addr = {
            let from_heap = self.memory.borrow().alloc(extent, align);
            match from_heap {
                Some(addr) => addr,
                None => self
                    .memory
                    .borrow_mut()
                    .alloc_const(extent, align)
                    .expect("guest address space exhausted for a Vec buffer"),
            }
        };
        self.buffer_addrs
            .borrow_mut()
            .insert((frame, local), addr);
        addr
    }

    /// The guest address of the byte at `pos` from the
    /// storage start of frame local `local`: the local's
    /// slot address, or — for a local with no slot, a `Vec`
    /// local whose root address is its buffer's (see
    /// `vec_buffer_address`) — the buffer address, carved on
    /// the same terms the buffer's own pricing carves it.
    pub(crate) fn past_end_addr(&self, frame: &Frame, local: usize, pos: usize) -> Option<u64> {
        let pos = u64::try_from(pos).ok()?;
        if let Some(slot) = self.local_slot_addr(frame, local) {
            return slot.checked_add(pos);
        }
        if let Some(base) = self.buffer_addrs.borrow().get(&(frame.id, local)) {
            return base.checked_add(pos);
        }
        let value = self.local_value_opt(frame, local)?;
        let cap = crate::builtins::vec_stored_len(&value)? as u128;
        let body = self.program().get(&frame.func)?;
        let root_ty = body.local_ty(crate::ir::Local(local))?;
        let (size, elem_ty) = self.sequence_elem(&WalkTy::Ty(root_ty.clone()))?;
        let elem_size = size.or(body
            .local_elem_sizes
            .get(local)
            .copied()
            .flatten())?;
        let elem_align = match &elem_ty {
            WalkTy::Ty(t) => self.ty_align(t),
            WalkTy::Tag(tag) => u64::try_from(self.layout_of(tag)?.1).ok(),
        }?;
        let base = self.buffer_address(frame.id, local, cap, elem_size, elem_align);
        base.checked_add(pos)
    }


    /// The price of a first-element position in an empty
    /// sequence value: the position denotes the sequence's
    /// buffer, and an empty sequence has no buffer storage
    /// in this model — its buffer pointer is the element
    /// type's dangling address, as an empty `Vec`'s data
    /// pointer is natively. `None` when the projection is
    /// not the first-element shape (`[Index(0)]` plus any
    /// trailing byte displacements), the root's current
    /// value is not an empty sequence aggregate, or the
    /// root type does not denote a sequence.
    fn empty_sequence_address(
        &self,
        frames: &[Frame],
        frame_id: u64,
        local: usize,
        projection: &[RefProj],
        root_ty: &Ty,
    ) -> Option<u64> {
        let mut end = projection.len();
        let mut byte_offset: i128 = 0;
        while end > 0 {
            match &projection[end - 1] {
                RefProj::ByteOffset(d) => {
                    byte_offset += d;
                    end -= 1;
                }
                _ => break,
            }
        }
        if end != 1 || !matches!(projection[0], RefProj::Index(0)) {
            return None;
        }
        let frame = frames.iter().find(|f| f.id == frame_id)?;
        let value = self.local_value_opt(frame, local)?;
        let empty = match &value {
            Value::SparseVec { len, .. } => *len == 0,
            Value::Tuple(items) => items.is_empty(),
            Value::Enum { fields, .. } => fields.is_empty(),
            _ => false,
        };
        if !empty {
            return None;
        }
        let (_, elem_ty) =
            self.sequence_elem(&WalkTy::Ty(root_ty.clone()))?;
        let align = match &elem_ty {
            WalkTy::Ty(t) => self.ty_align(t)?,
            WalkTy::Tag(tag) => {
                u64::try_from(self.layout_of(tag)?.1).ok()?
            }
        };
        displaced(dangling_address(align), byte_offset)
    }

    /// The byte displacement a projection denotes from its
    /// root's base, computed from the program's layout
    /// tables — the arithmetic the synthetic-hash model
    /// cannot do: a field sits at its layout offset, an
    /// element at index × element size. `root_ty` is the
    /// root's declared type when the interpreter records
    /// it; without one, only the sequence positions a leaf
    /// type denominates from the end (a heap buffer's
    /// element positions) are priced. `None` when any step's
    /// displacement is not derivable — the caller derives
    /// no address for the whole target.
    pub(crate) fn projection_offset(
        &self,
        root_ty: Option<&Ty>,
        projection: &[RefProj],
        leaf_ty: Option<&Ty>,
    ) -> Option<i128> {
        self.projection_offset_with_root_elem(root_ty, projection, leaf_ty, None)
    }

    /// [`Self::projection_offset`] with the element size
    /// conversion recorded for the root local (see
    /// `ir::Body::local_elem_sizes`): the IR root type drops
    /// the generic arguments the size is computed from, so
    /// where the walk cannot size the root sequence's element
    /// from the type alone (an element mentioning an ADT
    /// whose bare name denotes several recorded instances),
    /// the recorded size denominates the root step. Only the
    /// root step is denominated this way; deeper steps walk
    /// the types as before.
    fn projection_offset_with_root_elem(
        &self,
        root_ty: Option<&Ty>,
        projection: &[RefProj],
        leaf_ty: Option<&Ty>,
        root_elem_size: Option<u64>,
    ) -> Option<i128> {
        self.projection_offset_with_root_layout(
            root_ty,
            projection,
            leaf_ty,
            root_elem_size,
            None,
        )
    }

    /// [`Self::projection_offset_with_root_elem`] with the
    /// field layouts conversion recorded for the root local
    /// (see `ir::Body::local_field_layouts`): where the walk
    /// cannot price a field step from the IR types (a field
    /// whose type is a bare ADT name denoting several
    /// recorded instances), the recorded (size, align) of
    /// the step's sibling fields prices it in declaration
    /// order, the order the value model stores aggregates
    /// in.
    fn projection_offset_with_root_layout(
        &self,
        root_ty: Option<&Ty>,
        projection: &[RefProj],
        leaf_ty: Option<&Ty>,
        root_elem_size: Option<u64>,
        root_field_layouts: Option<
            &sparagmos_mir::FastMap<Vec<usize>, (u64, u64)>,
        >,
    ) -> Option<i128> {
        match root_ty {
            Some(root) => self.projection_offset_forward(
                root,
                projection,
                root_elem_size,
                root_field_layouts,
            ),
            None => self.projection_offset_backward(projection, leaf_ty),
        }
    }

    /// [`Self::projection_offset`] with a known root type:
    /// walk the projection with the walk-type cursor the
    /// canonicalisation walk uses.
    fn projection_offset_forward(
        &self,
        root: &Ty,
        projection: &[RefProj],
        root_elem_size: Option<u64>,
        root_field_layouts: Option<
            &sparagmos_mir::FastMap<Vec<usize>, (u64, u64)>,
        >,
    ) -> Option<i128> {
        let mut offset: i128 = 0;
        let mut cur = Some(WalkTy::Ty(root.clone()));
        let mut variant: u32 = 0;
        // The field-index path from the root, valid while
        // every step so far was a field step: the recorded
        // field layouts are keyed by it.
        let mut path: Vec<usize> = Vec::new();
        let mut path_valid = true;
        for (step_idx, step) in projection.iter().enumerate() {
            match step {
                RefProj::Field(idx) => {
                    let typed = cur
                        .as_ref()
                        .and_then(|c| self.field_offset(c, variant, *idx));
                    let off = match typed {
                        Some(off) => off,
                        None => {
                            if !path_valid {
                                return None;
                            }
                            recorded_field_offset(
                                root_field_layouts?,
                                &path,
                                *idx,
                            )?
                        }
                    };
                    offset += i128::from(off);
                    if path_valid {
                        path.push(*idx);
                    }
                    cur = cur.as_ref().and_then(|c| {
                        self.field_walk_ty(c, variant, *idx)
                    });
                }
                RefProj::Index(i) => {
                    path_valid = false;
                    let c = cur.as_ref()?;
                    let Some((elem_size, elem_ty)) = self.sequence_elem(c)
                    else {
                        // The walk cannot denominate the root
                        // step (a bare ADT name denoting
                        // several recorded instances): the
                        // recorded root element size prices
                        // this step, and the walk cannot
                        // continue past it — the same
                        // fall-back a byte displacement makes.
                        let size = if step_idx == 0 {
                            root_elem_size?
                        } else {
                            return None;
                        };
                        offset +=
                            i128::try_from(*i).ok()? * i128::from(size);
                        cur = None;
                        continue;
                    };
                    let elem_size = elem_size
                        .or(if step_idx == 0 { root_elem_size } else { None })?;
                    offset +=
                        i128::try_from(*i).ok()? * i128::from(elem_size);
                    cur = Some(elem_ty);
                }
                RefProj::Subslice { offset: o, .. } => {
                    path_valid = false;
                    let c = cur.as_ref()?;
                    let Some((elem_size, _)) = self.sequence_elem(c) else {
                        // See the `Index` arm: the recorded
                        // root element size prices the root
                        // step the walk cannot denominate.
                        let size = if step_idx == 0 {
                            root_elem_size?
                        } else {
                            return None;
                        };
                        offset +=
                            i128::try_from(*o).ok()? * i128::from(size);
                        cur = None;
                        continue;
                    };
                    let elem_size = elem_size
                        .or(if step_idx == 0 { root_elem_size } else { None })?;
                    offset +=
                        i128::try_from(*o).ok()? * i128::from(elem_size);
                }
                RefProj::Downcast(v) => {
                    path_valid = false;
                    variant = *v;
                }
                RefProj::UnionField { .. } => {
                    path_valid = false;
                    // Every field of a union sits at its base;
                    // the position's type is not tracked past
                    // it, so a further structural step falls
                    // back.
                    cur = None;
                }
                RefProj::ByteOffset(d) => {
                    path_valid = false;
                    offset += *d;
                    // The position a byte displacement denotes
                    // has no tracked type: a further structural
                    // step falls back.
                    cur = None;
                }
                RefProj::View(view) => {
                    path_valid = false;
                    // The recorded denomination (see
                    // `RefProj::View`) does not move the
                    // position; it denominates the steps
                    // after it.
                    cur = Some(WalkTy::Ty(view.clone()));
                    variant = 0;
                }
                RefProj::VecLen => return None,
            }
        }
        Some(offset)
    }

    /// The value of a reference (or raw pointer) formed over a
    /// place whose resolution crosses a dereference of a
    /// storage-less pointer -- a null pointer, or an address no
    /// allocation owns (the dangling address of a zero-sized
    /// allocation, an integer cast to a pointer). The pointee
    /// has no storage in the model, so no resolved place denotes
    /// it; but forming the pointer is still meaningful, and its
    /// value is the address the projection denotes: the
    /// pointer's own address displaced by the structural offset
    /// of the steps past the dereference, carrying the fat
    /// metadata the source pointer (or the destination type)
    /// gives it. The shapes are `&*p` for a `p` built from an
    /// integer, and `&raw const (*p).field` in address-of code
    /// that never reads through the result. `None` when the
    /// place does not have this shape -- no dereference, a
    /// pointer that denotes storage, a step the offset walk
    /// cannot price -- leaving the caller's original resolution
    /// error in place.
    pub(crate) fn resolve_place_as_address(
        &self,
        frames: &[Frame],
        body: &Body,
        place: &Place,
        dest_ty: Option<&Ty>,
    ) -> Option<Value> {
        let deref_pos = place
            .projection
            .iter()
            .position(|s| matches!(s, ProjectionElem::Deref))?;
        let prefix = Place {
            local: place.local,
            projection: place.projection[..deref_pos].to_vec(),
        };
        let pointer = self.read_place(frames, body, &prefix).ok()?;
        let (base, mut fat_len) = match &pointer {
            Value::Ref(RefTarget::Null) => (0i128, None),
            Value::Ref(RefTarget::Address(addr))
                if !self.address_has_storage(*addr) =>
            {
                (i128::from(*addr), None)
            }
            Value::FatRef { base, len } => {
                let base = match &**base {
                    Value::Ref(RefTarget::Null) => 0i128,
                    Value::Ref(RefTarget::Address(addr))
                        if !self.address_has_storage(*addr) =>
                    {
                        i128::from(*addr)
                    }
                    _ => return None,
                };
                (base, Some(*len))
            }
            _ => return None,
        };
        let pointee_ty = self.place_pointee_ty(body, &prefix)?;
        // The length of the sequence the dereference denotes,
        // where a step counts back from its end: the fat
        // pointer's own metadata, or the array pointee's length.
        let seq_len = fat_len.or(match &pointee_ty {
            Ty::Array(_, n) => Some(u128::from(*n)),
            _ => None,
        });
        let mut steps: Vec<RefProj> = Vec::new();
        for step in &place.projection[deref_pos + 1..] {
            match step {
                ProjectionElem::Field(idx) => {
                    steps.push(RefProj::Field(*idx))
                }
                ProjectionElem::UnionField { idx, table } => {
                    steps.push(RefProj::UnionField {
                        idx: *idx,
                        table: *table,
                    })
                }
                ProjectionElem::Downcast(v) => {
                    steps.push(RefProj::Downcast(*v))
                }
                ProjectionElem::Index(local) => {
                    let idx = self
                        .read_index_local(frames, body, *local, place)
                        .ok()?;
                    steps.push(RefProj::Index(idx));
                }
                ProjectionElem::ConstantIndex { offset, from_end } => {
                    if *from_end {
                        let len = seq_len?;
                        let idx = len.checked_sub(1 + u128::from(*offset))?;
                        steps.push(RefProj::Index(usize::try_from(idx).ok()?));
                    } else {
                        steps.push(RefProj::Index(
                            usize::try_from(*offset).ok()?,
                        ));
                    }
                }
                ProjectionElem::Subslice { from, to, from_end } => {
                    let (off, len) = if *from_end {
                        let total = seq_len?;
                        let end = total.checked_sub(u128::from(*to))?;
                        let start = u128::from(*from);
                        (start, end.checked_sub(start)?)
                    } else {
                        (
                            u128::from(*from),
                            u128::from(*to).checked_sub(u128::from(*from))?,
                        )
                    };
                    steps.push(RefProj::Subslice {
                        offset: usize::try_from(off).ok()?,
                        len: usize::try_from(len).ok()?,
                    });
                    fat_len = Some(len);
                }
                ProjectionElem::Deref => return None,
            }
        }
        let offset = self.projection_offset_forward(&pointee_ty, &steps, None, None)?;
        let addr = base.checked_add(offset)?;
        let thin = Value::Ref(RefTarget::Address(u64::try_from(addr).ok()?));
        // A pointer to an unsized pointee is fat: it carries the
        // length the source pointer (or the array pointee, or a
        // sub-slice step) determines.
        let dest_inner = match dest_ty {
            Some(Ty::Ref(inner)) => Some(&**inner),
            _ => None,
        };
        match dest_inner {
            Some(Ty::Slice(_)) | Some(Ty::Str) => {
                let len = fat_len.or(seq_len)?;
                Some(Value::FatRef {
                    base: Box::new(thin),
                    len,
                })
            }
            _ => Some(thin),
        }
    }

    /// The pointee type of the pointer a place holds: the
    /// place's declared type walked across its projection at
    /// the type level, then one reference step in. `None` when
    /// any step's type is not recorded, or the place does not
    /// hold a pointer.
    fn place_pointee_ty(&self, body: &Body, place: &Place) -> Option<Ty> {
        let mut ty = body.local_ty(place.local)?.clone();
        let mut variant = 0usize;
        for step in &place.projection {
            ty = match step {
                ProjectionElem::Field(idx) => {
                    let next = self.adt_field_ty(&ty, variant, *idx)?;
                    variant = 0;
                    next
                }
                ProjectionElem::UnionField { idx, .. } => {
                    let next = self.adt_field_ty(&ty, 0, *idx)?;
                    variant = 0;
                    next
                }
                ProjectionElem::Downcast(v) => {
                    variant = *v as usize;
                    ty
                }
                ProjectionElem::Deref => {
                    variant = 0;
                    match ty {
                        Ty::Ref(inner) => (*inner).clone(),
                        _ => return None,
                    }
                }
                ProjectionElem::Index(_)
                | ProjectionElem::ConstantIndex { .. } => match ty {
                    Ty::Array(elem, _) | Ty::Slice(elem) => (*elem).clone(),
                    _ => return None,
                },
                ProjectionElem::Subslice { .. } => ty,
            };
        }
        match ty {
            Ty::Ref(inner) => Some((*inner).clone()),
            _ => None,
        }
    }

    /// [`Self::projection_offset`] without a root type: only
    /// a single sequence step (denominated by the leaf type)
    /// among byte displacements is derivable.
    fn projection_offset_backward(
        &self,
        projection: &[RefProj],
        leaf_ty: Option<&Ty>,
    ) -> Option<i128> {
        let mut offset: i128 = 0;
        let mut sequence_step = false;
        for step in projection {
            match step {
                RefProj::ByteOffset(d) => offset += d,
                // The first field of an aggregate sits at
                // offset 0 in the model's declaration-order
                // layout, so the step denominates exactly,
                // whatever the aggregate's type.
                RefProj::Field(0) => {}
                RefProj::Index(i) => {
                    if sequence_step {
                        return None;
                    }
                    sequence_step = true;
                    let elem = self.ty_size_full(leaf_ty?)?;
                    offset += i128::try_from(*i).ok()? * i128::from(elem);
                }
                RefProj::Subslice { offset: o, .. } => {
                    if sequence_step {
                        return None;
                    }
                    sequence_step = true;
                    let elem = self.backward_elem_size(leaf_ty?)?;
                    offset += i128::try_from(*o).ok()? * i128::from(elem);
                }
                _ => return None,
            }
        }
        Some(offset)
    }

    /// The element size of the sequence a leaf type denotes,
    /// for the backward offset walk: the leaf is the
    /// sub-sequence itself, so its element is one level in.
    fn backward_elem_size(&self, leaf: &Ty) -> Option<u64> {
        match leaf {
            Ty::Slice(elem) | Ty::Array(elem, _) => self.ty_size_full(elem),
            Ty::Ref(inner) => self.backward_elem_size(inner),
            _ => None,
        }
    }

    /// The byte offset of field `idx` of the value a walk
    /// type denotes, from the program's recorded field
    /// layouts (an ADT instance) or the computed tuple
    /// layout.
    fn field_offset(
        &self,
        cur: &WalkTy,
        variant: u32,
        idx: usize,
    ) -> Option<u64> {
        match cur {
            WalkTy::Ty(Ty::Tuple(ts)) => {
                self.tuple_layout(ts)?.0.get(idx).map(|&(off, _)| off)
            }
            WalkTy::Ty(Ty::Adt(name)) => {
                let sized = self.adt_instance_key(name).and_then(|key| {
                    self.program()
                        .adt_field_layouts
                        .get(&key)?
                        .get(variant as usize)?
                        .get(idx)
                        .map(|&(off, _)| off)
                });
                // An unsized instance has no field layout
                // entry: its tail field's offset is the
                // recorded DST descriptor's judgement (see
                // `dst_field_offset`).
                sized.or_else(|| self.dst_field_offset(name, variant, idx))
            }
            WalkTy::Tag(tag) => {
                let tag = tag.trim();
                let variants = self
                    .program()
                    .adt_field_layouts
                    .get(tag)
                    .or_else(|| {
                        let key = self.adt_instance_key(tag)?;
                        self.program().adt_field_layouts.get(&key)
                    });
                if let Some(variants) = variants {
                    return variants
                        .get(variant as usize)?
                        .get(idx)
                        .map(|&(off, _)| off);
                }
                if let Some(off) = self.dst_field_offset(tag, variant, idx) {
                    return Some(off);
                }
                // A tuple's rendered tag: compute the layout
                // from the parts' recorded layouts.
                if tag.starts_with('(') && tag.ends_with(')') {
                    let parts = split_top_level_str(&tag[1..tag.len() - 1]);
                    let mut cursor: u128 = 0;
                    for (i, part) in parts.iter().enumerate() {
                        let (size, align) = self.layout_of(part.trim())?;
                        cursor = align_up_u128(
                            cursor,
                            u64::try_from(align).ok()?,
                        );
                        if i == idx {
                            return u64::try_from(cursor).ok();
                        }
                        cursor += size;
                    }
                }
                None
            }
            _ => None,
        }
    }


    /// The byte offset of field `idx` of a dynamically
    /// sized ADT instance, judged from the program's
    /// recorded DST descriptors (see `mir::AdtDstLayout`)
    /// when the sized field layouts do not answer: the
    /// descriptor records the sized prefix only as a
    /// whole, so the fields it prices are field 0 (the
    /// base, as in every layout) and the one unsized tail
    /// field, which sits at the prefix's end rounded up
    /// to the tail's effective alignment. `name` may be
    /// a full instance key or a bare ADT name (the IR's
    /// ADT types drop the generic arguments): a bare name
    /// prices only on consensus -- every recorded
    /// instance of the ADT, sized ones through their
    /// field layouts and unsized ones through their
    /// descriptors, must have the field and price it at
    /// the same offset, the same agreement the instance
    /// resolution itself requires before it names one
    /// instance for a bare name. An instance without the
    /// field, or one whose offset the descriptor cannot
    /// price, declines the whole judgement.
    pub(crate) fn dst_field_offset(
        &self,
        name: &str,
        variant: u32,
        idx: usize,
    ) -> Option<u64> {
        if variant != 0 {
            return None;
        }
        let program = self.program();
        let mut offset: Option<u64> = None;
        let mut judged = false;
        for (key, variants) in program.adt_field_layouts.iter() {
            if key != name
                && key.split('<').next().unwrap_or(key.as_str()) != name
            {
                continue;
            }
            let off = variants
                .get(variant as usize)?
                .get(idx)
                .map(|&(off, _)| off)?;
            match offset {
                None => offset = Some(off),
                Some(prev) if prev != off => return None,
                _ => {}
            }
            judged = true;
        }
        for (key, desc) in program.adt_dst_layouts.iter() {
            if key != name
                && key.split('<').next().unwrap_or(key.as_str()) != name
            {
                continue;
            }
            let off = self.dst_desc_field_offset(desc, idx)?;
            match offset {
                None => offset = Some(off),
                Some(prev) if prev != off => return None,
                _ => {}
            }
            judged = true;
        }
        if judged {
            offset
        } else {
            None
        }
    }

    /// One DST descriptor's judgement of a field offset
    /// (see [`Self::dst_field_offset`]).
    pub(crate) fn dst_desc_field_offset(
        &self,
        desc: &sparagmos_mir::AdtDstLayout,
        idx: usize,
    ) -> Option<u64> {
        if desc.union {
            // A union's fields all share the base.
            return Some(0);
        }
        if idx == 0 {
            return Some(0);
        }
        if idx != desc.tail_field as usize {
            // The descriptor records the sized prefix
            // only as a whole: a prefix field past field
            // 0 has no recorded offset.
            return None;
        }
        let tail_align = self.dst_tail_align(&desc.tail_ty)?;
        let eff_align = match desc.pack {
            Some(pack) => tail_align.min(pack),
            None => tail_align,
        };
        let off = align_up_u128(u128::from(desc.prefix_end), eff_align);
        u64::try_from(off).ok()
    }

    /// The static alignment of a DST tail field's type,
    /// from its rendered tag: a string's alignment is 1,
    /// a slice's is its element type's, and a sized
    /// type's is its recorded layout's. A trait object's
    /// alignment is dynamic (it is the pointee's own,
    /// carried in the vtable) and prices nothing.
    fn dst_tail_align(&self, tag: &str) -> Option<u64> {
        let tag = tag.trim();
        if tag == "str" {
            return Some(1);
        }
        if tag.starts_with("dyn ") {
            return None;
        }
        if tag.starts_with('[') && tag.ends_with(']') {
            // A slice tag (an array tag carries its
            // length at the bracket's own depth and is
            // sized, so the layout table below prices
            // it): the alignment is the element's.
            let inner = &tag[1..tag.len() - 1];
            let mut depth = 0i32;
            let mut prev = '\0';
            let mut is_array = false;
            for c in inner.chars() {
                match c {
                    '<' | '(' | '[' => depth += 1,
                    '>' if prev == '-' => {}
                    '>' | ')' | ']' => depth -= 1,
                    ';' if depth == 0 => is_array = true,
                    _ => {}
                }
                prev = c;
            }
            if !is_array {
                let elem = inner.trim();
                return self
                    .layout_of(elem)
                    .map(|(_, align)| u64::try_from(align).ok())
                    .and_then(|align| align);
            }
        }
        self.layout_of(tag)
            .map(|(_, align)| u64::try_from(align).ok())
            .and_then(|align| align)
    }

    /// A fat pointer's base value with its target normalised
    /// (see [`Self::canonical_target`]); a non-reference base
    /// passes through unchanged.
    fn canonical_base_value(
        &self,
        frames: &[Frame],
        base: &Value,
        leaf_ty: Option<&Ty>,
    ) -> Value {
        match base {
            Value::Ref(target) => Value::Ref(self.canonical_target(frames, target, leaf_ty)),
            _ => base.clone(),
        }
    }

    /// The instance key (the rendered name the program's layout
    /// and debug-shape tables are keyed by) of the ADT instance
    /// a bare ADT name denotes in this program: the name itself
    /// when it is a key, else the one table key with that base
    /// name when exactly one exists. The IR's ADT types carry
    /// only the definition's name — the generic arguments live
    /// only in the instance tables — and the driver records a
    /// layout and a debug shape for every ADT instance a
    /// converted body mentions, so a bare name with exactly one
    /// recorded instance can only denote that instance. Two or
    /// more recorded instances make the name ambiguous here and
    /// resolve to `None`, as does an unrecorded name.
    ///
    /// The spelling a recorded ADT key and a body's instance
    /// name share once the function-type ABI qualifiers are
    /// dropped: the layout recording renders a closure's
    /// function type with its `extern "RustCall"` qualifier,
    /// the body's own rendering drops it, and the two
    /// spellings name one instance.
    fn adt_key_spelling(name: &str) -> String {
        let mut out = String::with_capacity(name.len());
        let mut rest = name;
        while let Some(at) = rest.find("extern \"") {
            out.push_str(&rest[..at]);
            let after = &rest[at + "extern \"".len()..];
            match after.find("\" ") {
                Some(end) => {
                    rest = &after[end + 2..];
                }
                None => {
                    rest = "";
                    break;
                }
            }
        }
        out.push_str(rest);
        out
    }
    /// The recorded layout key for an instance name the
    /// evidence spells differently: a body's own instance
    /// names and the layout recording render one type
    /// through two spellings (a closure's function type
    /// carries its `extern "RustCall"` qualifier in the
    /// layout recording and drops it in the body's
    /// rendering). The name itself when a layout table
    /// already records it; else the one recorded key the
    /// qualifier-free spelling names uniquely; `None`
    /// when no key, or more than one, matches.
    pub(crate) fn adt_canonical_key(&self, name: &str) -> Option<String> {
        let program = self.program();
        if program.adt_field_layouts.contains_key(name)
            || program.adt_layouts.contains_key(name)
        {
            return Some(name.to_string());
        }
        let want = Self::adt_key_spelling(name);
        let mut found: Option<String> = None;
        for key in program
            .adt_field_layouts
            .keys()
            .chain(program.adt_layouts.keys())
        {
            if Self::adt_key_spelling(key) == want {
                match &found {
                    None => found = Some(key.clone()),
                    Some(prev) if *prev != *key => return None,
                    _ => {}
                }
            }
        }
        found
    }

    pub(crate) fn adt_instance_key(&self, name: &str) -> Option<String> {
        if let Some(hit) = self.adt_instance_keys.borrow().get(name) {
            return hit.clone();
        }
        let program = self.program();
        let resolved = if program.adt_layouts.contains_key(name)
            || program.adt_debug_shapes.contains_key(name)
        {
            Some(name.to_string())
        } else {
            let mut found: Option<String> = None;
            let mut ambiguous = false;
            for key in program
                .adt_layouts
                .keys()
                .chain(program.adt_debug_shapes.keys())
            {
                let base = key.split('<').next().unwrap_or(key.as_str());
                if base == name {
                    match &found {
                        None => found = Some(key.clone()),
                        Some(prev) if *prev != *key => ambiguous = true,
                        _ => {}
                    }
                }
            }
            if ambiguous {
                None
            } else if let Some(found) = found {
                Some(found)
            } else {
                // The recorded keys and a body's own
                // instance names render one type through
                // two spellings: a closure's function type
                // carries its `extern "RustCall"` qualifier
                // in the layout recording and drops it in
                // the body's rendering. A unique match
                // under the qualifier-free spelling resolves
                // the recorded key.
                let want = Self::adt_key_spelling(name);
                let mut found: Option<String> = None;
                let mut ambiguous = false;
                for key in program
                    .adt_layouts
                    .keys()
                    .chain(program.adt_debug_shapes.keys())
                {
                    if Self::adt_key_spelling(key) == want {
                        match &found {
                            None => found = Some(key.clone()),
                            Some(prev) if *prev != *key => ambiguous = true,
                            _ => {}
                        }
                    }
                }
                if ambiguous {
                    None
                } else {
                    found
                }
            }
        };
        self.adt_instance_keys
            .borrow_mut()
            .insert(name.to_string(), resolved.clone());
        resolved
    }

    /// The element size a trailing element step is denominated
    /// in, from the type of the value at the step's position
    /// (the operand's declared pointee type): the element type
    /// itself for a thin pointer, the element of an array or
    /// slice pointee. An ADT element's size comes from the
    /// layout of the one instance the name denotes in this
    /// program (see [`Self::adt_instance_key`]).
    fn leaf_elem_size(&self, leaf: &Ty) -> Option<u64> {
        match leaf {
            Ty::Array(elem, _) | Ty::Slice(elem) => self.ty_size(elem),
            Ty::Adt(name) => self
                .adt_instance_key(name)
                .and_then(|key| self.program().adt_layouts.get(&key).map(|&(size, _)| size)),
            other => self.ty_size(other),
        }
    }

    /// The one recorded instance of the ADT `name` whose
    /// layout spans exactly `size` bytes, when exactly one
    /// does: the disambiguation an allocation's recorded
    /// size offers for a bare ADT name that
    /// [`Self::adt_instance_key`] leaves ambiguous (several
    /// instances of the one ADT in the program). `None`
    /// when no instance, or more than one, spans the size.
    pub(crate) fn adt_instance_for_size(
        &self,
        name: &str,
        size: u64,
    ) -> Option<String> {
        let program = self.program();
        let mut found: Option<String> = None;
        for (key, &(total, _)) in program.adt_layouts.iter() {
            if key.split('<').next().unwrap_or(key.as_str()) != name || total != size {
                continue;
            }
            match &found {
                None => found = Some(key.clone()),
                Some(prev) if *prev != *key => return None,
                _ => {}
            }
        }
        found
    }

    /// A reference target with its element positions
    /// normalised: zero-sized element positions to the sequence
    /// base, and a denominated trailing element step to the
    /// byte displacement it denotes (see
    /// [`Self::pointer_address`]). The walk that prices each
    /// element step starts from the root's declared type where
    /// the interpreter records one — a place's local type, a
    /// static's declared type — and from the operand's pointee
    /// type (`leaf_ty`), walking the projection backwards from
    /// its trailing element step, where it does not (allocations
    /// and constant aggregates record no root type). A step the
    /// walk cannot price keeps its index: the normalisation only
    /// ever merges positions the types prove share one address.
    /// Record that `view` is a materialised partial view of
    /// the value tree `origin`: the value a projection
    /// collapse (see `project_step`) or an eager offset
    /// extraction produced for the position `steps` denotes
    /// in `origin`. Address resolution denotes a pointer to
    /// the view by that position (see
    /// [`Self::denominated_value_target`]), so the view and
    /// the position in the parent price alike -- the
    /// materialisation recovers a position of the parent's
    /// allocation, it does not create a new allocation. The
    /// first origin recorded for a view wins, as for
    /// [`Self::note_mat_origin`]: address identity in this
    /// model is content-based, so either origin names the
    /// view's identity as faithfully.
    /// The weight bound for view-origin records (see
    /// [`Self::note_value_origin`]): the shallow size of a
    /// value tree -- byte counts for byte and string
    /// leaves, element counts along the aggregate spine.
    /// Origins are recorded for constants, whose trees are
    /// small; a runtime-built buffer's tree is not a view
    /// source, and weighing, cloning and keying it per
    /// projection step would tax every element access to
    /// a large buffer for a record that cannot serve.
    pub(crate) fn value_origin_weight(value: &Value) -> usize {
        const LIMIT: usize = 8192;
        fn go(value: &Value, acc: &mut usize) {
            if *acc > LIMIT {
                return;
            }
            match value {
                Value::Bytes(b) => *acc += b.len(),
                Value::Str(s) => *acc += s.len(),
                Value::Tuple(items) => {
                    *acc += 1;
                    for item in items {
                        go(item, acc);
                    }
                }
                Value::Enum { fields, .. } => {
                    *acc += 1;
                    for item in fields {
                        go(item, acc);
                    }
                }
                Value::FatRef { base, .. } => {
                    *acc += 1;
                    go(base, acc);
                }
                Value::SparseVec { elems, .. } => {
                    *acc += 1;
                    for item in elems {
                        go(item, acc);
                    }
                }
                Value::ErasedBlock { bytes, .. } => *acc += bytes.len(),
                _ => *acc += 1,
            }
        }
        let mut acc = 0;
        go(value, &mut acc);
        acc
    }

    pub(crate) fn note_value_origin(
        &self,
        view: &Value,
        origin: &Value,
        steps: &[RefProj],
    ) {
        if steps.is_empty()
            || Self::value_origin_weight(origin) > 8192
            || view == origin
        {
            return;
        }
        self.value_origins
            .borrow_mut()
            .entry(format!("{view:?}"))
            .or_insert_with(|| (origin.clone(), steps.to_vec()));
    }

    /// Whether a materialised-view origin is recorded for
    /// `value` (see [`Self::note_value_origin`]).
    fn has_value_origin(&self, value: &Value) -> bool {
        let origins = self.value_origins.borrow();
        // The table is empty until a projection collapse
        // over an aggregate root records a view: the key's
        // rendering is only paid when a record can exist.
        // A recorded view is within the weight bound (see
        // `note_value_origin`), so an over-bound value is
        // answered without the rendering too.
        !origins.is_empty()
            && Self::value_origin_weight(value) <= 8192
            && origins.contains_key(&format!("{value:?}"))
    }

    /// The target a value root denotes once its recorded
    /// view origins are substituted: a base value that is a
    /// materialised view is replaced by its parent, with
    /// the recorded steps prepended to the target's own
    /// projection, until the base is a value no view record
    /// names (a view of a view resolves through both). A
    /// base with no record passes through unchanged.
    fn denominated_value_target(
        &self,
        base: &Value,
        projection: &[RefProj],
    ) -> (Value, Vec<RefProj>) {
        // The table is empty until a projection collapse
        // over an aggregate root records a view (the common
        // case: no constant view was ever materialised):
        // pass the target through without paying the key
        // rendering for a lookup that cannot hit.
        if self.value_origins.borrow().is_empty()
            || Self::value_origin_weight(base) > 8192
        {
            // An over-bound base was never recorded as a
            // view either (a view's tree is no heavier than
            // its origin's), so the pass-through is exact,
            // not a shortcut.
            return (base.clone(), projection.to_vec());
        }
        let mut base = base.clone();
        let mut projection = projection.to_vec();
        for _ in 0..8 {
            let record = self
                .value_origins
                .borrow()
                .get(&format!("{base:?}"))
                .cloned();
            let Some((origin, steps)) = record else {
                break;
            };
            let mut combined = steps;
            combined.extend_from_slice(&projection);
            base = origin;
            projection = combined;
        }
        (base, projection)
    }

    fn canonical_target(
        &self,
        frames: &[Frame],
        target: &RefTarget,
        leaf_ty: Option<&Ty>,
    ) -> RefTarget {
        match target {
            RefTarget::Place {
                frame,
                local,
                projection,
            } => {
                let body = frames
                    .iter()
                    .find(|f| f.id == *frame)
                    .and_then(|f| self.program().functions.get(&f.func));
                let root = body
                    .and_then(|body| body.local_tys.get(*local))
                    .cloned();
                // The element size conversion recorded for
                // the root local (see
                // `ir::Body::local_elem_sizes`): the
                // canonical walk denominates the root
                // element step from it where the root type
                // cannot, exactly as the arithmetic walk
                // does (see
                // `projection_offset_with_root_elem`).
                let root_elem_size = body.and_then(|body| {
                    body.local_elem_sizes.get(*local).copied().flatten()
                });
                // The stored root value vetoes a zero-sized
                // reading of its positions: a value tree with
                // scalar content belongs to a type of nonzero
                // size, whatever a comparing operand claims.
                let veto_zero = frames
                    .iter()
                    .find(|f| f.id == *frame)
                    .and_then(|f| self.local_value_opt(f, *local))
                    .map(|v| value_tree_has_scalar(&v))
                    .unwrap_or(false);
                match root {
                    Some(root) => RefTarget::Place {
                        frame: *frame,
                        local: *local,
                        projection: self.canonical_projection(
                            &WalkTy::Ty(root),
                            projection,
                            leaf_ty,
                            veto_zero,
                            root_elem_size,
                        ),
                    },
                    None => target.clone(),
                }
            }
            RefTarget::Static { name, projection } => {
                match self.program().static_tys.get(name).cloned() {
                    Some(root) => RefTarget::Static {
                        name: name.clone(),
                        projection: self.canonical_projection(
                            &WalkTy::Ty(root),
                            projection,
                            leaf_ty,
                            false,
                            None,
                        ),
                    },
                    None => target.clone(),
                }
            }
            RefTarget::Alloc { id, projection } => RefTarget::Alloc {
                id: *id,
                projection: match leaf_ty {
                    Some(leaf) => self.canonical_projection_bwd(projection, leaf),
                    None => projection.clone(),
                },
            },
            RefTarget::Value(base, projection) => {
                // A materialised view of a value tree (see
                // `note_value_origin`) canonicalises as the
                // position it denotes in its parent, as it
                // prices (see `target_address`): substitute
                // the parent before the denomination walks
                // below judge the steps.
                let (base_owned, projection_owned) =
                    self.denominated_value_target(base, projection);
                let base = &base_owned;
                let projection = &projection_owned;
                // The base value denominates its own
                // trailing sequence step where it can (a
                // byte string's elements are bytes, whatever
                // the caller's leaf type claims): the
                // conversion must agree with the price the
                // target walk computes for the converted
                // form, or one position canonicalises to two
                // displacements under two callers. The
                // caller's leaf denominates only the steps
                // the value itself cannot.
                let projection = {
                    let value_sized =
                        self.value_trailing_elem_size(base, projection);
                    match (value_sized, leaf_ty) {
                        (Some(_), _) => self
                            .canonical_projection_bwd_sized(
                                projection,
                                value_sized,
                            ),
                        (None, Some(leaf)) => {
                            self.canonical_projection_bwd(projection, leaf)
                        }
                        (None, None) => projection.clone(),
                    }
                };
                // A value materialised from a type-erased
                // constant block is a typed view of that one
                // allocation, not a new one: a pointer
                // denoting the view carries the block's
                // identity, so it compares and converts to
                // an address exactly as a pointer to the
                // block does (see [`Self::note_mat_origin`]).
                let base = match self.mat_origins.borrow().get(&format!("{base:?}")) {
                    Some(origin) => Box::new(origin.clone()),
                    None => Box::new(base.clone()),
                };
                RefTarget::Value(base, projection)
            }
            RefTarget::Null | RefTarget::Address(_) => target.clone(),
        }
    }

    /// The canonical form of a projection for address purposes,
    /// walked from the root type: an `Index` or `Subslice` step
    /// into a sequence whose element size is zero denotes the
    /// sequence's base position (its byte displacement is zero
    /// whatever the index), so the step is dropped; a trailing
    /// element step whose element size the walk denominates
    /// denotes the sequence base displaced by index x element
    /// size, so it converts to a trailing [`RefProj::ByteOffset`]
    /// — the form [`split_trailing_byte_offsets`] absorbs into
    /// the (key, offset) pair — and positions spelled `Index`,
    /// `Subslice` then `Index(0)`, or a plain byte displacement
    /// over the same base share one key and offset (stage 2 of
    /// the cross-form identity design; see
    /// [`Self::canonical_target`]). Every other step is kept
    /// verbatim: a step in the middle of a projection is part of
    /// the target's identity, and a step the walk cannot price
    /// keeps its index, as do steps past a position whose type
    /// the walk cannot determine: the walk prices a step only
    /// from the type at that step. The denomination chain for an
    /// element step mirrors the arithmetic walk's (see
    /// [`Self::projection_offset_with_root_elem`]): the root
    /// walk's own element size, then — for the root step only —
    /// the recorded root element size (`root_elem_size`). The
    /// operand's pointee type is not a denomination source for
    /// the conversion: its only claim here stays the guarded
    /// zero claim of [`Self::trailing_zero_ok`], since generic
    /// machinery compares positions through `*const ()` casts
    /// whose pointee denominates nothing, and a nonzero
    /// conversion from an unguarded leaf claim would split one
    /// position into two keys under a wrong denomination.
    fn canonical_projection(
        &self,
        root: &WalkTy,
        projection: &[RefProj],
        leaf_ty: Option<&Ty>,
        veto_zero: bool,
        root_elem_size: Option<u64>,
    ) -> Vec<RefProj> {
        let mut out = Vec::with_capacity(projection.len());
        // The denominated element size of each step in `out`
        // that is an element step (`None` for other steps and
        // for element steps the walk could not denominate):
        // the trailing-step conversion below prices from it.
        let mut out_elem_sizes: Vec<Option<u64>> =
            Vec::with_capacity(projection.len());
        let mut cur: Option<WalkTy> = Some(root.clone());
        let mut variant: u32 = 0;
        for (i, step) in projection.iter().enumerate() {
            match step {
                RefProj::Downcast(v) => {
                    variant = *v;
                    out.push(step.clone());
                    out_elem_sizes.push(None);
                }
                RefProj::Field(idx) => {
                    out.push(step.clone());
                    out_elem_sizes.push(None);
                    cur = match cur {
                        Some(c) => self.field_walk_ty(&c, variant, *idx),
                        None => None,
                    };
                }
                RefProj::Index(_) | RefProj::Subslice { .. } => {
                    let step_cur = cur.clone();
                    let elem = cur.as_ref().and_then(|c| self.sequence_elem(c));
                    let (mut size, next) = match elem {
                        Some((size, next)) => (size, Some(next)),
                        None => (None, None),
                    };
                    // The recorded root element size
                    // denominates the root step when the walk
                    // from the root type cannot — the record
                    // exists precisely because the IR root
                    // type drops the generic arguments the
                    // size is computed from (see
                    // `projection_offset_with_root_elem`).
                    if size.is_none() && i == 0 {
                        size = root_elem_size;
                    }
                    // The trailing step may still be priced
                    // from the operand's declared pointee type
                    // when the walk from the root cannot price
                    // it (a generic collection root whose
                    // element type the IR type erases) — but
                    // only under the guards of
                    // [`Self::trailing_zero_ok`]: generic
                    // machinery also compares positions through
                    // pointers cast to `*const ()`, whose
                    // pointee type denominates nothing.
                    if size.is_none() && i + 1 == projection.len() && !veto_zero {
                        if let Some(leaf) = leaf_ty {
                            if self.trailing_zero_ok(&step_cur, leaf) {
                                size = Some(0);
                            }
                        }
                    }
                    if size != Some(0) {
                        out.push(step.clone());
                        out_elem_sizes.push(size);
                    }
                    if matches!(step, RefProj::Index(_)) {
                        cur = next;
                    }
                }
                RefProj::View(view) => {
                    // The recorded denomination (see
                    // `RefProj::View`) is part of the
                    // target's identity, and denominates the
                    // steps after it for this walk as it
                    // does for the byte view.
                    out.push(step.clone());
                    out_elem_sizes.push(None);
                    cur = Some(WalkTy::Ty(view.clone()));
                    variant = 0;
                }
                RefProj::ByteOffset(_)
                | RefProj::UnionField { .. }
                | RefProj::VecLen => {
                    out.push(step.clone());
                    out_elem_sizes.push(None);
                    cur = None;
                }
            }
        }
        // The trailing-step conversion (see the doc above):
        // only the trailing step converts — a converted step
        // whose displacement is zero denotes the sequence
        // base itself and vanishes, exposing the step before
        // it to the same conversion (the `Subslice` then
        // `Index(0)` spelling of a position).
        loop {
            let (count, size) =
                match (out.last(), out_elem_sizes.last().copied().flatten()) {
                    (Some(RefProj::Index(k)), Some(s)) => (*k, s),
                    (Some(RefProj::Subslice { offset, .. }), Some(s)) => {
                        (*offset, s)
                    }
                    _ => break,
                };
            let Ok(count) = i128::try_from(count) else { break };
            let disp = count * i128::from(size);
            out.pop();
            out_elem_sizes.pop();
            if disp != 0 {
                out.push(RefProj::ByteOffset(disp));
                out_elem_sizes.push(None);
                break;
            }
        }
        out
    }

    /// Whether a trailing element step the root walk could not
    /// price may be read as zero-sized from the comparing
    /// operand's declared pointee type (`leaf`): the leaf must
    /// itself be zero-sized, and where the step's sequence is a
    /// bare ADT name, the claim must be consistent with the
    /// instances of that ADT the program records — at least one
    /// recorded instance must have a zero-sized (or unpriceable)
    /// element. A claim no recorded instance supports is a cast
    /// artefact (generic sort machinery compares element
    /// positions through `*const ()` pointers), not evidence
    /// about this root.
    fn trailing_zero_ok(&self, cur: &Option<WalkTy>, leaf: &Ty) -> bool {
        if self.leaf_elem_size(leaf) != Some(0) {
            return false;
        }
        match cur {
            Some(WalkTy::Ty(Ty::Adt(name))) => {
                let program = self.program();
                let mut keys: Vec<&String> = Vec::new();
                for key in program
                    .adt_layouts
                    .keys()
                    .chain(program.adt_debug_shapes.keys())
                {
                    if key.split('<').next().unwrap_or(key.as_str()) == name.as_str()
                        && !keys.contains(&key)
                    {
                        keys.push(key);
                    }
                }
                if keys.is_empty() {
                    return true;
                }
                keys.iter().any(|key| {
                    match tag_sequence_elem(key)
                        .and_then(|elem| self.layout_of(elem))
                        .and_then(|(size, _)| u64::try_from(size).ok())
                    {
                        Some(0) => true,
                        Some(_) => false,
                        None => true,
                    }
                })
            }
            _ => true,
        }
    }

    /// The canonical form of a projection whose root type is
    /// not recorded (an allocation's, a constant aggregate's),
    /// walked backwards from the trailing element step with the
    /// operand's pointee type `leaf`: the trailing `Index` /
    /// `Subslice` step is denominated in `leaf`'s element size
    /// (the element type itself for a thin pointer, the element
    /// of an array or slice pointee), is dropped when that
    /// size is zero, and otherwise converts to the byte
    /// displacement it denotes (stage 2 of the cross-form
    /// identity design; see [`Self::canonical_projection`]) —
    /// trusting the leaf for the conversion is the same trust
    /// the zero-size drop already places in it. A step the leaf
    /// cannot denominate is kept verbatim, as are steps before
    /// the trailing one: walking backwards cannot price them.
    /// The element size the base value itself denominates
    /// for the projection's trailing sequence step (the step
    /// [`Self::canonical_projection_bwd`] converts): the
    /// value walked along the steps before it, with the
    /// value cursor's own rules — a byte string's elements
    /// are bytes, a word-shaped element of an aggregate
    /// sequence is stored at its type's size, and a position
    /// past a byte displacement into byte storage (a
    /// constant block, a byte string, a scalar's storage)
    /// is a byte position, whose elements are bytes (see
    /// `erased_block_displaced` in `interp/project.rs`).
    /// `None` where the value denominates nothing, leaving
    /// the caller's leaf type to denominate as before.
    fn value_trailing_elem_size(
        &self,
        base: &Value,
        projection: &[RefProj],
    ) -> Option<u64> {
        // The trailing sequence step is the last `Index` or
        // `Subslice` step: the one the canonical conversion
        // denominates.
        let pos = projection
            .iter()
            .rposition(|s| matches!(s, RefProj::Index(_) | RefProj::Subslice { .. }))?;
        fn element_at(value: &Value, idx: usize) -> Option<Value> {
            match value {
                Value::Bytes(b) => b
                    .get(idx)
                    .or_else(|| b.first())
                    .map(|b| Value::Uint(u128::from(*b))),
                Value::Str(t) => t
                    .as_bytes()
                    .get(idx)
                    .or_else(|| t.as_bytes().first())
                    .map(|b| Value::Uint(u128::from(*b))),
                Value::Tuple(items) => {
                    items.get(idx).or_else(|| items.first()).cloned()
                }
                Value::SparseVec { elems, .. } => {
                    elems.get(idx).or_else(|| elems.first()).cloned()
                }
                _ => None,
            }
        }
        fn field_at(value: &Value, idx: usize) -> Option<Value> {
            match value {
                Value::Tuple(fields) | Value::Enum { fields, .. } => {
                    fields.get(idx).cloned()
                }
                Value::Bytes(b) => {
                    b.get(idx).map(|b| Value::Uint(u128::from(*b)))
                }
                _ => None,
            }
        }
        let mut cur: Option<Value> = Some(base.clone());
        let mut byte_position = false;
        for step in &projection[..pos] {
            match step {
                RefProj::Field(idx) => {
                    cur = cur.as_ref().and_then(|v| field_at(v, *idx));
                }
                RefProj::Index(i) => {
                    cur = cur.as_ref().and_then(|v| element_at(v, *i));
                }
                RefProj::Subslice { offset: start, .. } => {
                    cur = cur
                        .as_ref()
                        .and_then(|v| element_at(v, *start));
                }
                RefProj::ByteOffset(_) => {
                    if cur.as_ref().is_some_and(|v| {
                        matches!(
                            v,
                            Value::ErasedBlock { .. }
                                | Value::Str(_)
                                | Value::Bytes(_)
                                | Value::Uint(_)
                                | Value::Int(_)
                                | Value::Float(_)
                                | Value::Bool(_)
                        )
                    }) {
                        byte_position = true;
                    } else if cur.is_some() {
                        return None;
                    }
                    cur = None;
                }
                RefProj::Downcast(_) => {
                    if !matches!(cur, Some(Value::Enum { .. }) | None) {
                        return None;
                    }
                }
                RefProj::UnionField { idx, .. } => {
                    cur = cur.as_ref().and_then(|v| field_at(v, *idx));
                }
                RefProj::View(_) => {}
                _ => return None,
            }
        }
        if byte_position {
            return Some(1);
        }
        match cur? {
            Value::Str(_) | Value::Bytes(_) | Value::ErasedBlock { .. } => {
                Some(1)
            }
            Value::Tuple(items) => items.first().and_then(|v| match v {
                Value::Ref(_) => Some(8),
                Value::FatRef { .. } | Value::DynRef { .. } => Some(16),
                _ => None,
            }),
            Value::SparseVec { elems, .. } => {
                elems.first().and_then(|v| match v {
                    Value::Ref(_) => Some(8),
                    Value::FatRef { .. } | Value::DynRef { .. } => Some(16),
                    _ => None,
                })
            }
            _ => None,
        }
    }

    fn canonical_projection_bwd(&self, projection: &[RefProj], leaf: &Ty) -> Vec<RefProj> {
        self.canonical_projection_bwd_sized(
            projection,
            self.leaf_elem_size(leaf),
        )
    }

    /// [`Self::canonical_projection_bwd`] with the trailing
    /// sequence step's element size already denominated (by
    /// the caller, from the root the projection walks: a
    /// value root denominates its own trailing step, see
    /// [`Self::value_trailing_elem_size`]).
    fn canonical_projection_bwd_sized(
        &self,
        projection: &[RefProj],
        elem_size: Option<u64>,
    ) -> Vec<RefProj> {
        let mut out: Vec<RefProj> = Vec::with_capacity(projection.len());
        let mut priced = true;
        for step in projection.iter().rev() {
            match step {
                RefProj::Index(k) | RefProj::Subslice { offset: k, .. }
                    if priced =>
                {
                    match elem_size {
                        // A zero-sized element step denotes
                        // the sequence base: dropped, as
                        // before.
                        Some(0) => {}
                        Some(size) => {
                            let disp = i128::try_from(*k)
                                .ok()
                                .map(|k| k * i128::from(size));
                            match disp {
                                // A zero displacement denotes
                                // the base itself: dropped.
                                Some(0) => {}
                                Some(d) => {
                                    out.push(RefProj::ByteOffset(d))
                                }
                                None => out.push(step.clone()),
                            }
                        }
                        None => out.push(step.clone()),
                    }
                    priced = false;
                }
                _ => out.push(step.clone()),
            }
        }
        out.reverse();
        out
    }

    /// The element (size, type) of the sequence a walk type
    /// denotes, when it denotes one: arrays and slices directly,
    /// a pointer position through its pointee, and an ADT
    /// instance through its first generic argument (the element
    /// type of the modelled collections whose element positions
    /// a projection indexes directly). The size is `None` when
    /// the element type's layout is not one the interpreter can
    /// price; the element type is still reported, so the walk
    /// can continue past the step.
    fn sequence_elem(&self, cur: &WalkTy) -> Option<(Option<u64>, WalkTy)> {
        match cur {
            WalkTy::Ty(Ty::Array(elem, _)) | WalkTy::Ty(Ty::Slice(elem)) => {
                Some((self.ty_size_full(elem), WalkTy::Ty((**elem).clone())))
            }
            WalkTy::Ty(Ty::Ref(inner)) => match &**inner {
                Ty::Array(elem, _) | Ty::Slice(elem) => {
                    Some((self.ty_size_full(elem), WalkTy::Ty((**elem).clone())))
                }
                _ => Some((self.ty_size_full(inner), WalkTy::Ty((**inner).clone()))),
            },
            WalkTy::Ty(Ty::Adt(name)) => {
                let key = self.adt_instance_key(name)?;
                let elem = tag_sequence_elem(&key)?;
                let size = self
                    .layout_of(elem)
                    .and_then(|(size, _)| u64::try_from(size).ok());
                Some((size, WalkTy::Tag(elem.to_string())))
            }
            WalkTy::Tag(tag) => {
                let elem = tag_sequence_elem(tag)?;
                let size = self
                    .layout_of(elem)
                    .and_then(|(size, _)| u64::try_from(size).ok());
                Some((size, WalkTy::Tag(elem.to_string())))
            }
            _ => None,
        }
    }

    /// The type of field `idx` of the value a walk type denotes:
    /// a tuple's element, or an ADT variant's field from the
    /// program's debug-shape table (whose field types are
    /// rendered tags).
    fn field_walk_ty(&self, cur: &WalkTy, variant: u32, idx: usize) -> Option<WalkTy> {
        match cur {
            WalkTy::Ty(Ty::Tuple(ts)) => ts.get(idx).map(|t| WalkTy::Ty(t.clone())),
            WalkTy::Ty(Ty::Adt(name)) => self.adt_instance_field_tag(name, variant, idx).map(WalkTy::Tag),
            WalkTy::Tag(tag) => {
                let tag = tag.trim();
                if tag.starts_with('(') && tag.ends_with(')') {
                    let parts = split_top_level_str(&tag[1..tag.len() - 1]);
                    parts
                        .get(idx)
                        .map(|part| WalkTy::Tag((*part).to_string()))
                } else {
                    self.adt_instance_field_tag(tag, variant, idx).map(WalkTy::Tag)
                }
            }
            _ => None,
        }
    }

    /// The rendered type tag of field `idx` of variant
    /// `variant` of the ADT instance `name`, from the program's
    /// debug-shape table.
    fn adt_instance_field_tag(&self, name: &str, variant: u32, idx: usize) -> Option<String> {
        let key = self.adt_instance_key(name)?;
        let shape = self.program().adt_debug_shapes.get(&key)?;
        let variant = shape
            .variants
            .get(variant as usize)
            .or_else(|| shape.variants.first())?;
        variant.fields.get(idx).map(|field| field.ty.clone())
    }

    /// The byte position a projection denotes within an
    /// allocation's storage, priced from the allocation's
    /// root: the recorded type and the stored value walk in
    /// parallel, as in
    /// [`Self::hybrid_projection_offset`]. A raw block's
    /// stored value is the block's slot form -- a one-element
    /// tuple holding the value the recorded type names -- so
    /// when the parallel walk cannot price the projection
    /// from the root, the walk is retried from the value the
    /// leading zero steps (an index or field step onto the
    /// tuple's only element, each at offset zero) descend
    /// to, under the same recorded type. `None` when neither
    /// walk prices the projection.
    fn alloc_position_of(
        &self,
        id: u64,
        root_ty: Option<&Ty>,
        root: &Value,
        projection: &[RefProj],
    ) -> Option<i128> {
        // A recorded type is a bare ADT name (the IR types
        // drop generic arguments), and a bare name the
        // instance resolution cannot settle -- several
        // instances of the one ADT in the program -- prices
        // nothing by itself. The allocation's own recorded
        // size settles it when it can: the instance whose
        // layout spans exactly the allocation is the type
        // the storage was created for, and the walk runs
        // under its full instance name (an `ArcInner`
        // beside an `ArcInner` of a larger pointee is the
        // standing case). A size that settles nothing --
        // an unsized instance's allocation, whose extent
        // is the sized prefix plus a runtime tail -- keeps
        // the bare name instead of giving the position up:
        // the walks under a bare name price only what
        // their own judgements prove (the unique-instance
        // resolution, the DST descriptors' consensus, the
        // value cursor), and a step none of them can
        // denominate still ends the walk unanswered.
        let resolved;
        let root_ty = match root_ty {
            Some(Ty::Adt(name)) if self.adt_instance_key(name).is_none() => {
                let size = self.alloc_entry(id)?.size;
                match self.adt_instance_for_size(name, size) {
                    Some(instance) => {
                        resolved = Ty::Adt(instance);
                        Some(&resolved)
                    }
                    None => root_ty,
                }
            }
            other => other,
        };
        if let Some(off) =
            self.hybrid_projection_offset(root_ty, Some(root), projection, None)
        {
            return Some(off);
        }
        let mut value = root;
        let mut used = 0;
        while used < projection.len() {
            let Value::Tuple(items) = value else { break };
            if items.len() != 1
                || !matches!(projection[used], RefProj::Index(0) | RefProj::Field(0))
            {
                break;
            }
            value = &items[0];
            used += 1;
        }
        if used == 0 {
            return None;
        }
        self.hybrid_projection_offset(root_ty, Some(value), &projection[used..], None)
    }

    /// Rebase a negative pointer offset over an allocation
    /// onto the structural position it lands on (see the
    /// `Alloc` arm of [`Self::offset_target`]). A body that
    /// reconstructs a handle from a pointer to a sub-value
    /// -- `Rc::from_raw` stepping back over the counted
    /// allocation's prefix is the shape that names this
    /// family -- composes the sub-value's projection with a
    /// negative byte displacement; carried as it stands, the
    /// composition denotes a position no structural walk can
    /// enter, because the walk meets the displacement only
    /// after it has descended past the position the
    /// composition denotes. When the composed position
    /// prices from the allocation's root (see
    /// [`Self::alloc_position_of`]) and lands inside the
    /// allocation, the offset is rebased onto the longest
    /// prefix of the projection denoting the same position
    /// -- or, when no prefix sits exactly on it, onto the
    /// longest prefix before it with the remaining distance
    /// carried as a non-negative displacement, the form the
    /// byte view prices. A position before the allocation,
    /// or one no walk prices, answers `None` and the caller
    /// carries the displacement as before. The rebase judges
    /// only allocations whose stored root is an aggregate
    /// (a tuple or an ADT value): a byte block's and an
    /// element sequence's positions keep the denomination
    /// their own disciplines record (see
    /// [`Self::alloc_offset_absorb`]), never a folded index.
    fn alloc_rebase_offset(
        &self,
        id: u64,
        projection: &[RefProj],
        disp: Option<i128>,
    ) -> Option<Vec<RefProj>> {
        let disp = disp?;
        // A displacement already carried on the target
        // accumulates into this one, as in
        // `offset_projection`: the combination is what the
        // rebase judges.
        let (head, carried) = match projection.split_last() {
            Some((RefProj::ByteOffset(d), head)) => (head, *d),
            _ => (projection, 0),
        };
        let total = carried.checked_add(disp)?;
        if total >= 0 {
            return None;
        }
        let root_ty = self.alloc_ty(id);
        let root = self.alloc_value(id)?;
        if !matches!(root, Value::Tuple(_) | Value::Enum { .. }) {
            return None;
        }
        let mut full = head.to_vec();
        full.push(RefProj::ByteOffset(total));
        let flat = self.alloc_position_of(id, root_ty.as_ref(), &root, &full)?;
        if flat < 0 {
            return None;
        }
        for k in (0..=head.len()).rev() {
            let priced =
                self.alloc_position_of(id, root_ty.as_ref(), &root, &head[..k]);
            if priced == Some(flat) {
                return Some(head[..k].to_vec());
            }
        }
        for k in (0..=head.len()).rev() {
            if let Some(off) =
                self.alloc_position_of(id, root_ty.as_ref(), &root, &head[..k])
            {
                if off < flat {
                    let mut out = head[..k].to_vec();
                    out.push(RefProj::ByteOffset(flat - off));
                    return Some(out);
                }
            }
        }
        None
    }

    /// Absorb a pointer offset into an element index for an
    /// allocation whose declared type its creation point
    /// recorded in the allocation table: the recorded type
    /// is a sequence (an array or a slice), so a byte
    /// displacement over the allocation is denominated by the
    /// sequence's element size, exactly as a static array's
    /// offset is denominated by the program's recorded static
    /// type. The position must sit at the sequence itself: an
    /// optional trailing index or byte-offset step composes
    /// into the byte position first, and any other step means
    /// the position is inside a sub-value, whose denomination
    /// is not the sequence's. A displacement that lands
    /// between elements, or outside the recorded array's
    /// bounds (one past the end included, as a pointer there
    /// may be formed), answers `None` and the caller carries
    /// the displacement as before.
    fn alloc_typed_offset_absorb(
        &self,
        id: u64,
        projection: &[RefProj],
        disp: Option<i128>,
    ) -> Option<Vec<RefProj>> {
        let ty = self.alloc_ty(id)?;
        let (elem, len) = match &ty {
            Ty::Array(elem, n) => (self.ty_size(elem)?, Some(*n)),
            Ty::Slice(elem) => (self.ty_size(elem)?, None),
            _ => return None,
        };
        if elem == 0 {
            return None;
        }
        let elem = i128::from(elem);
        let disp = disp?;
        let (head, cur) = match projection.split_last() {
            Some((RefProj::Index(i), head)) => {
                (head, i128::try_from(*i).ok()?.checked_mul(elem)?)
            }
            Some((RefProj::ByteOffset(d), head)) => (head, *d),
            None => (projection, 0),
            _ => return None,
        };
        if !head.is_empty() {
            return None;
        }
        let total = cur.checked_add(disp)?;
        if total < 0 || total % elem != 0 {
            return None;
        }
        let idx = total / elem;
        if let Some(n) = len {
            if idx > i128::from(n) {
                return None;
            }
        }
        let idx = usize::try_from(idx).ok()?;
        Some(if idx == 0 && projection.is_empty() {
            Vec::new()
        } else {
            vec![RefProj::Index(idx)]
        })
    }

    /// The value of a pointer offset (see [`Rvalue::PtrOffset`]):
    /// `base` advanced by `count` elements of `elem_size` bytes
    /// each (the size may be unknown, in which case only the
    /// Absorb a pointer offset into an element index for a
    /// raw allocation block (see the `Alloc` arm of
    /// `offset_target`). Answers `None` when the block's
    /// contents are not element-shaped, the element size is
    /// unknown, or the resulting position is not
    /// element-aligned; the caller then carries the byte
    /// displacement as before.
    fn alloc_offset_absorb(
        &self,
        id: u64,
        projection: &[RefProj],
        elem_size: Option<u64>,
        disp: Option<i128>,
        count: i128,
        elem_ty: Option<&Ty>,
    ) -> Option<InterpResult<Vec<RefProj>>> {
        let size = elem_size?;
        if !self.is_elem_block(id) {
            return None;
        }
        // Only the block's shape is judged here, so neither
        // path reads the block's contents: reading them whole
        // (a raw table's bucket array, say) to learn the shape
        // would price every pointer offset at the block's
        // full size.
        {
            let shape_ok = if self.alloc_is_handle_held(id) {
                let store = self.alloc_handles.borrow();
                match store.get(&id) {
                    Some(Value::Tuple(_)) => true,
                    // A byte block holds bytes; only byte
                    // elements index it faithfully.
                    Some(Value::Bytes(_)) if size == 1 => true,
                    _ => false,
                }
            } else {
                match self.alloc_entry(id) {
                    // A flat byte block holds bytes; only
                    // byte elements index it faithfully.
                    Some(info) if info.flat_bytes => size == 1,
                    // Any other element block's storage is
                    // its element sequence in guest memory.
                    Some(_) => true,
                    None => false,
                }
            };
            if !shape_ok {
                return None;
            }
        }
        let disp = disp?;
        let (base, carried) = match projection.last() {
            Some(RefProj::ByteOffset(d)) => {
                (&projection[..projection.len() - 1], *d)
            }
            _ => (projection, 0),
        };
        let total = carried.checked_add(disp)?;
        // A pointer already denominated in bytes (its index was
        // rewritten by a differently sized pointer cast, see
        // `PtrCastUnits`) with nothing before the byte offset
        // stays in bytes: converting the total back into the
        // current element size's index would silently change
        // the position whenever the two denominations meet —
        // the byte-denominated bucket pointers of a raw table
        // versus its element-denominated ones. Byte offsets
        // resolve against the block's byte slots directly.
        // A base whose every step denotes position zero (an
        // element-0 step is byte zero under every
        // denomination) leaves a byte-unit offset's position
        // denomination-free as well: the allocator's base
        // pointer reaches its first offset already carrying
        // an element-0 step, and absorbing a byte count over
        // it into an element index would hand the position
        // to whichever denomination the block's record
        // happens to hold -- a raw table's control pointer,
        // formed by byte arithmetic over the table's base,
        // read back through the block's bucket denomination
        // when the word was extracted as bytes for a swap
        // chunk, is the measured case.
        if base.is_empty()
            && (matches!(projection.last(), Some(RefProj::ByteOffset(_)))
                || (size == 1 && projection.is_empty()))
        {
            return Some(Ok(vec![RefProj::ByteOffset(total)]));
        }
        // The allocator's returned pointer reaches its first
        // offset already carrying an element-0 step (the
        // projection the allocation's own base value is
        // spelled with), and a byte-unit offset over that
        // base -- a raw table's control pointer, formed by
        // byte arithmetic over the table's base -- absorbed
        // into an element index would hand the position to
        // whichever denomination the block's record happens
        // to hold (the bucket type a growth copy recorded),
        // pricing the byte position in bucket elements when
        // the word is later extracted as bytes for a swap
        // chunk. The element-0 base denotes byte zero under
        // every denomination, so the byte position survives
        // as spelled. The shape is exact: a lone element-0
        // base step, no carried byte offset (a carried one
        // has its own denomination history), and a byte-sized
        // offset unit. One held form is excepted: a block
        // held as an aggregate value, whose storage its
        // element tree denominates -- a byte offset over
        // it prices against the elements' extents, and a
        // position between them (a `CString` buffer's
        // appended NUL, over a buffer held as its element
        // tuple) is outside the value's storage, where
        // the element form the generic path returns
        // prices it by the block's declared length
        // instead. A block whose storage is bytes --
        // guest memory, or a held flat byte string --
        // prices the byte form exactly, which is the
        // evidence the formation has: a memory block's
        // record at this moment says nothing either way
        // (the growth block carries none yet, and the
        // denomination that would poison the element
        // form is recorded later, by the growth copy
        // itself). The branch therefore also requires
        // that the block carry no denomination evidence
        // of its own yet (no recorded element width and
        // no recorded type): a block an earlier access
        // already denominated -- a string buffer read
        // back element-wise, say -- keeps the element
        // spelling its contents are stored under, and
        // an offset whose pointee is a byte chunk is
        // left to the byte-chunk arm below, which
        // exists for exactly that unit.
        if size == 1
            && matches!(base, [RefProj::Index(0)])
            && !matches!(
                projection.last(),
                Some(RefProj::ByteOffset(_))
            )
            && !matches!(
                self.alloc_handles.borrow().get(&id),
                Some(v) if !matches!(v, Value::Bytes(_))
            )
            && !matches!(elem_ty, Some(t) if matches!(t,
                Ty::Adt(name) if name == "std::mem::MaybeUninit"
            ) || matches!(t,
                Ty::Array(elem, _) if matches!(&**elem,
                    Ty::Int(crate::ir::IntTy::I8)
                        | Ty::Uint(crate::ir::UintTy::U8))))
            && self.elem_block_elem_size(id).is_none()
        {
            return Some(Ok(vec![RefProj::ByteOffset(total)]));
        }
        let size_i = i128::from(size);
        // An offset whose pointee is a byte chunk (a
        // `MaybeUninit` byte array, or a byte array itself)
        // denominates its positions in bytes whatever the
        // block's element denomination is: the chunk is an
        // access unit over the block's bytes, not an element
        // of it, so absorbing the offset into an index would
        // price the position in the block's element units
        // (a byte-chunk exchange's chunk stride over a word
        // buffer lands one element per chunk instead of one
        // chunk per chunk). The position stays in bytes,
        // which the byte-denominated paths price exactly,
        // and the block's denomination stands for its own
        // element accesses. An offset carrying a concrete
        // element type of another shape denominates as
        // before: its unit is the element unit it names,
        // which may be the denomination the block's record
        // is missing or holds wrongly.
        if size_i != 0 {
            let byte_chunk = matches!(elem_ty, Some(t) if matches!(t,
                Ty::Adt(name) if name == "std::mem::MaybeUninit"
            ) || matches!(t,
                Ty::Array(elem, _) if matches!(&**elem,
                    Ty::Int(crate::ir::IntTy::I8)
                        | Ty::Uint(crate::ir::UintTy::U8))
            ));
            if byte_chunk {
                let recorded = self
                    .elem_block_elem_size(id)
                    .or_else(|| self.elem_block_width(id));
                if let Some(w) = recorded {
                    if w != size {
                        let base_bytes = match base {
                            [] => Some(0),
                            [RefProj::Index(j)] => {
                                i128::try_from(*j).ok().and_then(|j| {
                                    j.checked_mul(i128::from(w))
                                })
                            }
                            _ => None,
                        };
                        match base_bytes
                            .and_then(|head| head.checked_add(total))
                        {
                            Some(at) => {
                                return Some(Ok(vec![
                                    RefProj::ByteOffset(at),
                                ]));
                            }
                            None => return None,
                        }
                    }
                }
            }
        }
        // A zero-sized element type denominates its positions
        // in elements alone: the byte displacement is always
        // zero, so the offset's element count is the step
        // count (and a nonzero byte total is no element
        // position at all).
        let steps = if size_i == 0 {
            if total != 0 {
                return None;
            }
            count
        } else {
            if total % size_i != 0 {
                return None;
            }
            total / size_i
        };
        let idx = match base {
            [] => steps,
            [RefProj::Index(j)] => i128::try_from(*j).ok()?.checked_add(steps)?,
            _ => return None,
        };
        if idx < 0 {
            return Some(Err(InterpError::UnsupportedRvalue {
                kind: "pointer offset: negative element index into an allocation"
                    .to_string(),
            }));
        }
        let idx = match usize::try_from(idx) {
            Ok(i) => i,
            Err(_) => {
                return Some(Err(InterpError::UnsupportedRvalue {
                    kind: "pointer offset: element index out of range".to_string(),
                }))
            }
        };
        // The offset's own element size denominates the
        // block's elements: an absorbed index is read and
        // written in that denomination, so the block keeps
        // it on record for the accesses that carry no type
        // of their own (the recording discipline the shaped
        // accesses already follow; a conflicting later
        // denomination poisons the record, as there).
        self.record_elem_block_width(id, size);
        // The offset's pointee type, when the caller knows
        // it, is the same denomination in stronger form:
        // record it beside the width (first writer wins, as
        // there) so the block's whole loads can decode its
        // elements at the type they were addressed with,
        // instead of refusing for want of a type on record.
        // The type must price at the offset's own element
        // size: a denomination that disagrees with the
        // width the offset itself used is not this block's.
        if let Some(ty) = elem_ty {
            // A one-byte element denominates nothing its
            // width does not already say, and letting it
            // claim the block is what breaks mixed blocks:
            // a raw table's control-byte arithmetic would
            // otherwise denominate the whole table in bytes
            // ahead of its bucket accesses.
            if size > 1
                && self.ty_size_full(ty) == Some(size)
                && self.alloc_ty(id).is_none()
            {
                self.record_alloc_ty(id, ty.clone());
            }
        }
        Some(Ok(vec![RefProj::Index(idx)]))
    }

    /// shapes that need no size — a zero count — evaluate).
    /// `wrapping` selects the `arith_offset` intrinsic's semantics
    /// over `BinaryOp::Offset`'s: the two compute the same denoted
    /// position wherever both are defined, and differ only for a
    /// null base, which wrapping turns into the bare address and
    /// the checked form rejects as the undefined behaviour it is.
    pub(crate) fn ptr_offset_value(
        &self,
        frames: &[Frame],
        base: Value,
        count: i128,
        elem_size: Option<u64>,
        wrapping: bool,
        elem_ty: Option<&Ty>,
    ) -> InterpResult<Value> {
        if count == 0 {
            return Ok(base);
        }
        // A byte-string value in pointer position denotes its
        // storage: a constant byte string's reference decodes
        // to the block's bytes themselves (the driver's
        // constant decode keeps the `Bytes` form for byte
        // arrays), so a body that forms the block's address
        // itself — the template walk of std's own `fmt::write`,
        // which offsets the `Arguments` template pointer the
        // guest's reference to the template block became — meets
        // the block value where a native execution has its
        // address. Intern the block as a constant block (the
        // interning a constant block operand receives, so the
        // two spellings of one block share the address) and
        // offset into its memory.
        let base = match &base {
            Value::Bytes(bytes) => {
                let image: Vec<Option<u8>> =
                    bytes.iter().map(|b| Some(*b)).collect();
                let addr = self.intern_erased_block(&image, &[])?;
                Value::Ref(RefTarget::Address(addr))
            }
            Value::Str(text) => {
                let image: Vec<Option<u8>> = text.bytes().map(Some).collect();
                let addr = self.intern_erased_block(&image, &[])?;
                Value::Ref(RefTarget::Address(addr))
            }
            _ => base,
        };
        // The byte displacement, when the element size is known.
        // A displacement that overflows an i128 is not a position
        // in any allocation and has no honest rendering.
        let disp: Option<i128> = match elem_size {
            Some(size) => Some(count.checked_mul(i128::from(size)).ok_or_else(|| {
                InterpError::UnsupportedRvalue {
                    kind: "pointer offset: element displacement overflows".to_string(),
                }
            })?),
            None => None,
        };
        match base {
            Value::Ref(target) => Ok(Value::Ref(
                self.offset_target(target, frames, count, elem_size, disp, wrapping, elem_ty)?,
            )),
            Value::FatRef { base, len } => match *base {
                Value::Ref(_) => {
                    let base = self.ptr_offset_value(frames, *base, count, elem_size, wrapping, elem_ty)?;
                    Ok(Value::FatRef {
                        base: Box::new(base),
                        len,
                    })
                }
                Value::Tuple(elems) => {
                    // A self-contained slice constant: the offset
                    // data pointer denotes a position in the
                    // constant's own aggregate, not a new
                    // aggregate holding the suffix. The base is
                    // the parent value entered at the count --
                    // the spelling an offset over any other root
                    // produces (see `offset_target`) -- with the
                    // length metadata unchanged (exactly what
                    // offsetting a fat pointer does). The
                    // position prices as the parent's interned
                    // address plus the displacement, and reads
                    // through it continue into the parent's
                    // elements from that position (the sibling
                    // walk of `slice_elements_ref`, the composed
                    // index runs of `compose_projection`), so a
                    // slice formed by offsetting a constant and
                    // the constant itself share one allocation,
                    // as they do natively. Extracting the suffix
                    // as a fresh value instead interned it at an
                    // unrelated carve: the part and the whole
                    // priced as different allocations.
                    let n = usize::try_from(count).map_err(|_| {
                        InterpError::UnsupportedRvalue {
                            kind: "pointer offset: negative offset of a slice constant"
                                .to_string(),
                        }
                    })?;
                    if n > elems.len() {
                        return Err(InterpError::UnsupportedRvalue {
                            kind: "pointer offset: offset past the end of a slice constant"
                                .to_string(),
                        });
                    }
                    Ok(Value::FatRef {
                        base: Box::new(Value::Ref(RefTarget::Value(
                            Box::new(Value::Tuple(elems)),
                            vec![RefProj::Index(n)],
                        ))),
                        len,
                    })
                }
                ref other => Err(InterpError::type_mismatch(
                    "pointer offset",
                    "fat pointer over a reference or a slice constant",
                    other.kind_name(),
                )),
            },
            Value::DynRef { base, vtable } => match *base {
                Value::Ref(_) => {
                    let base = self.ptr_offset_value(frames, *base, count, elem_size, wrapping, elem_ty)?;
                    Ok(Value::DynRef {
                        base: Box::new(base),
                        vtable,
                    })
                }
                ref other => Err(InterpError::type_mismatch(
                    "pointer offset",
                    "dyn pointer over a reference",
                    other.kind_name(),
                )),
            },
            other => Err(InterpError::type_mismatch(
                "pointer offset",
                "pointer value",
                other.kind_name(),
            )),
        }
    }

    /// A reference target advanced by a pointer offset (see
    /// [`Self::ptr_offset_value`]).
    pub(crate) fn offset_target(
        &self,
        target: RefTarget,
        frames: &[Frame],
        count: i128,
        elem_size: Option<u64>,
        disp: Option<i128>,
        wrapping: bool,
        elem_ty: Option<&Ty>,
    ) -> InterpResult<RefTarget> {

        match target {
            RefTarget::Place {
                frame,
                local,
                projection,
            } => {
                let pos = self.frame_pos(frames, frame).ok();
                // The base value only prices the offset (see
                // `offset_projection`), so a handle-held root
                // is borrowed for the call instead of cloned
                // through `local_value_opt`: a pointer offset
                // into a large dense buffer otherwise copies
                // the whole buffer per offset.
                let held = pos.is_some_and(|pos| {
                    self.local_handles
                        .borrow()
                        .contains_key(&(frames[pos].id, local))
                });
                let projection = if held {
                    let pos = pos.expect("held implies a position");
                    let handles = self.local_handles.borrow();
                    let base = handles.get(&(frames[pos].id, local));
                    self.offset_projection(
                        frames,
                        Some((frame, local)),
                        None,
                        projection,
                        disp,
                        elem_size,
                        base,
                        count,
                        false,
                    )?
                } else {
                    let base = pos.and_then(|pos| {
                        self.local_value_opt(&frames[pos], local)
                    });
                    self.offset_projection(
                        frames,
                        Some((frame, local)),
                        None,
                        projection,
                        disp,
                        elem_size,
                        base.as_ref(),
                        count,
                        false,
                    )?
                };
                Ok(RefTarget::Place {
                    frame,
                    local,
                    projection,
                })
            }
            RefTarget::Static { name, projection } => {
                // The driver records the declared types of the
                // target crate's statics in the program, so an
                // offset over a static array is denominated by
                // that type, exactly as for a local; a static
                // without a recorded type (a foreign item) carries
                // the displacement unless the static value's own
                // shape absorbs it.
                let base = self.static_value(&name).ok();
                let projection = self.offset_projection(
                    frames,
                    None,
                    Some(&name),
                    projection,
                    disp,
                    elem_size,
                    base.as_ref(),
                    count,
                    false,
                )?;
                Ok(RefTarget::Static { name, projection })
            }
            RefTarget::Alloc { id, projection } => {
                // A raw block from the allocator builtins holds
                // its elements as a tuple (or, for a zeroed byte
                // block, as bytes): an offset in element units
                // is absorbed into an element index, the form
                // the block's contents are read and written
                // through. Any other pointee shape is not a
                // declared local type either, so no absorption
                // is attempted and the displacement is carried,
                // as for a static.
                if let Some(absorbed) =
                    self.alloc_offset_absorb(id, &projection, elem_size, disp, count, elem_ty)
                {
                    return absorbed.map(|projection| RefTarget::Alloc { id, projection });
                }
                if let Some(projection) =
                    self.alloc_typed_offset_absorb(id, &projection, disp)
                {
                    return Ok(RefTarget::Alloc { id, projection });
                }
                if let Some(projection) =
                    self.alloc_rebase_offset(id, &projection, disp)
                {
                    return Ok(RefTarget::Alloc { id, projection });
                }
                // The projection computation reads the block
                // through a reference: the block's value is
                // loaded once for the call (see
                // `alloc_offset_absorb`). The load is an owned
                // copy, not a borrow of the handle table: the
                // computation below can re-enter the allocator
                // (a growth the offset's own evaluation
                // triggers), and a live borrow across it
                // panics the reallocation's handle move.
                let owned;
                let base = {
                    owned = self.alloc_value(id);
                    owned.as_ref()
                };
                let projection = self.offset_projection(
                    frames,
                    None,
                    None,
                    projection,
                    disp,
                    elem_size,
                    base,
                    count,
                    true,
                )?;
                Ok(RefTarget::Alloc { id, projection })
            }
            RefTarget::Value(v, projection) => {
                if projection.is_empty() {
                    // An unprojected value target denotes the
                    // aggregate itself: for the element-shaped
                    // constants (tuples, byte strings) the offset
                    // is applied eagerly to the constant value.
                    // Any other aggregate's storage is a byte
                    // extent the offset denotes a position in --
                    // a one-past-the-end pointer into a constant
                    // allocation is the shape `ThinBox`'s ZST
                    // construction forms -- so the displacement
                    // is carried on the projection, as the
                    // projected arm below carries it.
                    match &*v {
                        Value::Tuple(_) | Value::Bytes(_) => {
                            // A one-past-the-end offset has no
                            // element value to denote eagerly, but
                            // forming the pointer is ordinary:
                            // empty-container iteration computes
                            // exactly that position over a constant
                            // backing store (hashbrown's empty
                            // control-byte string is the shape the
                            // suite exercises) and never reads
                            // through it. Keep the position as an
                            // index projection on the constant
                            // itself, the form the projected arm
                            // below already produces for offsets
                            // absorbed into an index.
                            let len = match &*v {
                                Value::Tuple(elems) => elems.len(),
                                Value::Bytes(bytes) => bytes.len(),
                                _ => unreachable!(),
                            };
                            // An in-bounds offset likewise keeps
                            // the position as an index projection
                            // on the constant itself: the position
                            // denotes the constant's element at
                            // the count, and a sequence read
                            // through the pointer ranges over the
                            // constant's own elements from there.
                            // The eager form this replaces
                            // substituted the element value itself
                            // as the pointer's base, which denotes
                            // the position for a single read but
                            // holds no sequence: a bulk copy out of
                            // a constant byte block (the pieces a
                            // collected `fmt` body reads out of
                            // its template block, offset one byte
                            // in) read its first byte from the
                            // extracted scalar and stopped when
                            // the sibling walk projected the
                            // element index into that scalar, past
                            // its word. A byte constant's index
                            // denominates in bytes, so the form
                            // serves a byte-sized or untyped
                            // element count; a wider element over
                            // a byte constant keeps the eager
                            // form's verdict below, as do
                            // out-of-range and negative counts.
                            let index_denominated =
                                matches!(&*v, Value::Tuple(_))
                                    || elem_size == Some(1)
                                    || elem_size.is_none();
                            if count >= 0
                                && usize::try_from(count).ok() == Some(len)
                                && (matches!(&*v, Value::Tuple(_))
                                    || elem_size == Some(1))
                            {
                                Ok(RefTarget::Value(
                                    v,
                                    vec![RefProj::Index(len)],
                                ))
                            } else if index_denominated
                                && count > 0
                                && usize::try_from(count)
                                    .map_or(false, |n| n < len)
                            {
                                Ok(RefTarget::Value(
                                    v,
                                    vec![RefProj::Index(
                                        count as usize,
                                    )],
                                ))
                            } else {
                                let extracted = self.offset_value_target(
                                    (*v).clone(),
                                    count,
                                    elem_size,
                                )?;
                                // The extracted element is a
                                // materialised view of the
                                // constant at the count's
                                // position (see
                                // `note_value_origin`): a
                                // pointer to it prices as that
                                // position of the parent, not
                                // as the element value itself.
                                if let Ok(n) = usize::try_from(count) {
                                    self.note_value_origin(
                                        &extracted,
                                        &v,
                                        &[RefProj::Index(n)],
                                    );
                                }
                                Ok(RefTarget::value(extracted))
                            }
                        }
                        _ => {
                            let projection = self.offset_projection(
                                frames,
                                None,
                                None,
                                Vec::new(),
                                disp,
                                elem_size,
                                Some(&v),
                                count,
                                false,
                            )?;
                            Ok(RefTarget::Value(v, projection))
                        }
                    }
                } else if let Some((&RefProj::Index(i), head)) = projection.split_last() {
                    // A byte-denominated offset (the pointer
                    // was cast to a byte pointer before the
                    // arithmetic, as `ThinBox`'s header
                    // back-step casts the data pointer to
                    // `*mut u8` and subtracts the header size)
                    // does not count in the elements the index
                    // denotes: translate it through the
                    // aggregate's field offsets when every
                    // field's byte size is known and the
                    // displacement lands on a field boundary.
                    if head.is_empty() {
                        if let Some(es) = elem_size {
                            if let Some(offsets) = aggregate_field_offsets(&v) {
                                if let Some(pos) = offsets.get(i).copied() {
                                    let landed = pos as i128
                                        + count * i128::from(es);
                                    if let Some(j) = offsets
                                        .iter()
                                        .position(|&o| o as i128 == landed)
                                    {
                                        return Ok(RefTarget::Value(
                                            v,
                                            vec![RefProj::Index(j)],
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    // A fat value over a dangling base whose
                    // length is nonzero denotes a sequence of
                    // zero-sized elements: the elements occupy
                    // no storage, so the base is the element
                    // type's dangling address however many of
                    // them there are (the value form of the
                    // zero-sized roots `target_address` prices
                    // through `dangling_displaced`). A
                    // displacement denominated in nonzero-sized
                    // elements over such a sequence is a byte
                    // displacement in native terms -- std's ZST
                    // iterator encoding carries the remaining
                    // count in the end pointer's address itself
                    // (`wrapping_byte_add` on the dangling
                    // pointer, the count recovered by
                    // subtracting the pointers' addresses) -- so
                    // it is carried as a byte displacement, not
                    // absorbed into the element index, whose
                    // pricing denominates in the zero-sized
                    // elements and would collapse every such
                    // position onto the base address.
                    if head.is_empty() {
                        if let Value::FatRef { base, len } = &*v {
                            if *len > 0
                                && matches!(elem_size, Some(s) if s > 0)
                                && matches!(
                                    &**base,
                                    Value::Ref(RefTarget::Address(a))
                                        if *a != 0
                                            && a.is_power_of_two()
                                            && *a < (1 << 16)
                                )
                            {
                                if let Some(d) = disp {
                                    return Ok(RefTarget::Value(
                                        v,
                                        vec![
                                            RefProj::Index(i),
                                            RefProj::ByteOffset(d),
                                        ],
                                    ));
                                }
                            }
                        }
                    }
                    // A value target projected to an element of
                    // the constant aggregate (the shape a
                    // first-element cast of a constant array or
                    // string reference produces): the offset is
                    // counted in elements of the type the index
                    // denotes, so it absorbs into the index
                    // directly, whatever the element size.
                    let idx = i128::try_from(i).map_err(|_| InterpError::UnsupportedRvalue {
                        kind: "pointer offset: element index out of range".to_string(),
                    })? + count;
                    if idx < 0 {
                        return Err(InterpError::UnsupportedRvalue {
                            kind: "pointer offset: negative offset of a constant array"
                                .to_string(),
                        });
                    }
                    let mut projection = head.to_vec();
                    projection.push(RefProj::Index(usize::try_from(idx).map_err(|_| {
                        InterpError::UnsupportedRvalue {
                            kind: "pointer offset: element index out of range".to_string(),
                        }
                    })?));
                    Ok(RefTarget::Value(v, projection))
                } else {
                    // A projected value target denotes a position
                    // inside the value: carry the displacement on
                    // the projection, as for statics and
                    // allocations, whose pointees are likewise not
                    // declared locals.
                    let projection = self.offset_projection(
                        frames,
                        None,
                        None,
                        projection,
                        disp,
                        elem_size,
                        Some(&v),
                        count,
                        false,
                    )?;
                    Ok(RefTarget::Value(v, projection))
                }
            }
            RefTarget::Null => {
                if wrapping {
                    let d = disp.ok_or_else(|| InterpError::UnsupportedRvalue {
                        kind: "pointer offset: element size is not known".to_string(),
                    })?;
                    Ok(RefTarget::Address(d as u64))
                } else {
                    Err(InterpError::UnsupportedRvalue {
                        kind: "pointer offset: offset of a null pointer".to_string(),
                    })
                }
            }
            RefTarget::Address(addr) => {
                // An address-only pointer has no allocation bounds
                // in this model for the checked form to check; the
                // address arithmetic is the observable behaviour.
                let d = disp.ok_or_else(|| InterpError::UnsupportedRvalue {
                    kind: "pointer offset: element size is not known".to_string(),
                })?;
                Ok(RefTarget::Address(addr.wrapping_add(d as u64)))
            }
        }
    }

    /// A constant aggregate advanced by a pointer offset. Such a
    /// target under an offset denotes its first element (the shape
    /// a cast of a constant array reference to an element pointer
    /// produces), so the offset denotes the count-th element,
    /// projected eagerly — constant aggregates are read-only in
    /// this model, so nothing observable is lost (the same
    /// reasoning as [`Self::ptr_field_value`]'s eager projection).
    /// A one-past-the-end position has no value to denote and
    /// stays an explicit error.
    fn offset_value_target(
        &self,
        value: Value,
        count: i128,
        elem_size: Option<u64>,
    ) -> InterpResult<Value> {
        match value {
            Value::Tuple(elems) => {
                let idx = usize::try_from(count).map_err(|_| InterpError::UnsupportedRvalue {
                    kind: "pointer offset: negative offset of a constant array".to_string(),
                })?;
                elems.get(idx).cloned().ok_or_else(|| InterpError::UnsupportedRvalue {
                    kind: "pointer offset: offset at or past the end of a constant array"
                        .to_string(),
                })
            }
            Value::Bytes(bytes) => {
                // A pointer into constant byte storage: only a
                // byte-sized element type denotes a single byte
                // of it.
                if elem_size != Some(1) {
                    return Err(InterpError::UnsupportedRvalue {
                        kind: "pointer offset: offset of a byte-string pointer with a                                non-byte element type"
                            .to_string(),
                    });
                }
                let idx = usize::try_from(count).map_err(|_| InterpError::UnsupportedRvalue {
                    kind: "pointer offset: negative offset of a byte string".to_string(),
                })?;
                bytes
                    .get(idx)
                    .map(|b| Value::Uint(u128::from(*b)))
                    .ok_or_else(|| InterpError::UnsupportedRvalue {
                        kind: "pointer offset: offset past the end of a byte string"
                            .to_string(),
                    })
            }
            other => Err(InterpError::UnsupportedRvalue {
                kind: format!(
                    "pointer offset: offset of a pointer to a constant {} value is not modelled",
                    other.kind_name()
                ),
            }),
        }
    }

    /// Whether the declared type at the end of
    /// `projection` is a union, walked from the target's
    /// birth type through the projection's field steps (a
    /// field whose recorded type is absent — its type
    /// mentions a generic parameter at its head — steps by
    /// its field tag, which names the field's instance
    /// type). A position the walk cannot denominate (an
    /// allocation base, an index into a non-array type, a
    /// step of another kind) is not judged a union: the
    /// caller's absorption keeps its existing behaviour
    /// there.
    fn projection_end_is_union(
        &self,
        frames: &[Frame],
        place: Option<(u64, usize)>,
        static_name: Option<&str>,
        projection: &[RefProj],
    ) -> bool {
        let mut cur: Ty = if let Some(name) = static_name {
            match self.program().static_tys.get(name) {
                Some(ty) => ty.clone(),
                None => return false,
            }
        } else if let Some((frame_id, local)) = place {
            let frame = match self.frame_pos(frames, frame_id) {
                Ok(pos) => &frames[pos],
                Err(_) => return false,
            };
            let body = match self.program().functions.get(&frame.func) {
                Some(body) => body,
                None => return false,
            };
            match body.local_tys.get(local) {
                Some(ty) => ty.clone(),
                None => return false,
            }
        } else {
            return false;
        };
        let mut variant = 0usize;
        for step in projection {
            match step {
                RefProj::Field(i) => {
                    let Ty::Adt(name) = &cur else {
                        return false;
                    };
                    cur = match self.instance_field_ty(name, &cur, variant, *i)
                    {
                        Some(ty) => ty,
                        None => match self.adt_field_tag(name, variant, *i) {
                            Some(tag) => Ty::Adt(tag.trim().to_string()),
                            None => return false,
                        },
                    };
                    variant = 0;
                }
                RefProj::UnionField { idx, .. } => {
                    let Ty::Adt(name) = &cur else {
                        return false;
                    };
                    cur = match self.instance_field_ty(name, &cur, 0, *idx) {
                        Some(ty) => ty,
                        None => match self.adt_field_tag(name, 0, *idx) {
                            Some(tag) => Ty::Adt(tag.trim().to_string()),
                            None => return false,
                        },
                    };
                    variant = 0;
                }
                RefProj::Index(_) => {
                    cur = match &cur {
                        Ty::Array(elem, _) | Ty::Slice(elem) => {
                            (**elem).clone()
                        }
                        _ => return false,
                    };
                    variant = 0;
                }
                RefProj::Downcast(v) => variant = *v as usize,
                _ => return false,
            }
        }
        match &cur {
            Ty::Adt(name) => self.adt_is_union(name),
            _ => false,
        }
    }

    /// Advance a place/static target's projection by an offset:
    /// `disp` is the byte displacement (`None` when the offset's
    /// element size is unknown) and `count` the offset in
    /// elements, which denominates the advance for a zero-sized
    /// element type, whose byte displacement is always zero.
    /// When the target denotes an element
    /// of an array place (or the array place itself) and the total
    /// displacement lands exactly on an element boundary, it is
    /// absorbed into the index projection, so reads and writes
    /// through the result resolve structurally. The same absorption
    /// applies over any element aggregate the target's value
    /// denotes (see [`Self::absorb_displacement`]). One position
    /// is never absorbed: a position whose declared type is an
    /// ADT with a recorded field layout, where the displacement
    /// denotes a storage byte the byte view resolves (see
    /// [`Self::byte_view_covers`]). Otherwise the displacement
    /// is carried as a trailing [`RefProj::ByteOffset`] step:
    /// the position is faithfully denoted (and further offsets
    /// accumulate into it), and reading or writing through it
    /// resolves through the byte view where the target's layout
    /// is recorded, as an explicit error where it is not. A
    /// total displacement of zero never appears in the result:
    /// an offset that cancels a carried one restores the
    /// structural position.
    fn offset_projection(
        &self,
        frames: &[Frame],
        place: Option<(u64, usize)>,
        static_name: Option<&str>,
        mut projection: Vec<RefProj>,
        disp: Option<i128>,
        elem_size: Option<u64>,
        base: Option<&Value>,
        count: i128,
        storage_grows: bool,
    ) -> InterpResult<Vec<RefProj>> {
        // A displacement already carried on the target accumulates
        // into this one: the combination is what decides
        // absorption.
        let mut carried: i128 = 0;
        if let Some(RefProj::ByteOffset(prev)) = projection.last() {
            carried = *prev;
            projection.pop();
        }
        let total = match disp {
            Some(d) => carried.checked_add(d).ok_or_else(|| InterpError::UnsupportedRvalue {
                kind: "pointer offset: displacement overflows".to_string(),
            })?,
            None => {
                return Err(InterpError::UnsupportedRvalue {
                    kind: "pointer offset: element size is not known".to_string(),
                })
            }
        };
        if total == 0 && count == 0 {
            return Ok(projection);
        }
        let array_pos = match static_name {
            Some(name) => self.static_array_position(name, &projection, elem_size),
            None => self.array_position(frames, place, &projection, base, elem_size),
        };
        let array_judged = array_pos.is_some();
        if let Some((prefix, cur, elem, tail)) = array_pos {
            if elem == 0 && total == 0 {
                // A zero-sized element type: the position is
                // denominated in elements alone (the byte
                // displacement is always zero), so the index
                // advances by the offset's element count, in
                // the same form the byte case below returns.
                let idx = cur + count;
                if idx >= 0 {
                    let mut out = projection[..prefix].to_vec();
                    if !(idx == 0 && projection.is_empty()) {
                        out.push(RefProj::Index(usize::try_from(idx).map_err(
                            |_| InterpError::UnsupportedRvalue {
                                kind: "pointer offset: element index out of range"
                                    .to_string(),
                            },
                        )?));
                    }
                    out.extend_from_slice(&tail);
                    return Ok(out);
                }
            }
            if elem > 0 {
                if let Some(byte_pos) = cur.checked_mul(elem).and_then(|b| b.checked_add(total)) {
                    if byte_pos >= 0 && byte_pos % elem == 0 {
                        let idx = byte_pos / elem;
                        // The result keeps the input's form: the
                        // steps that navigate to the sequence are
                        // preserved, and an index projection
                        // denotes the element itself, while an
                        // empty projection denotes the sequence
                        // place as a whole — different positions
                        // in this model, even at index 0.
                        let mut out = projection[..prefix].to_vec();
                        if !(idx == 0 && projection.is_empty()) {
                            out.push(RefProj::Index(usize::try_from(idx).map_err(
                                |_| InterpError::UnsupportedRvalue {
                                    kind: "pointer offset: element index out of range"
                                        .to_string(),
                                },
                            )?));
                        }
                        out.extend_from_slice(&tail);
                        return Ok(out);
                    }
                }
            }
        }
        // When the declared type cannot judge the position (the
        // target is not a sequence place), the value's own shape can:
        // a displacement over an element aggregate (a tuple, or an
        // ADT value whose fields are its elements, as a `Vec` value
        // is) in whole units of the offset's element size denotes
        // the element at that index, exactly as the array case
        // above. The declared-type verdict governs whenever it
        // applies, so a byte displacement into a typed sequence is
        // never reinterpreted this way.
        if !array_judged
            && !self.absorb_denomination_mismatch(frames, place, &projection, elem_size)
            && !self.byte_view_covers(frames, place, static_name, &projection, base)
        {
            if let Some(base) = base {
                let end_is_union = self.projection_end_is_union(
                    frames,
                    place,
                    static_name,
                    &projection,
                );
                if let Some(absorbed) = self.absorb_displacement(
                    base,
                    &projection,
                    total,
                    elem_size,
                    count,
                    storage_grows,
                    end_is_union,
                ) {
                    return Ok(absorbed);
                }
            }
        }
        if total == 0 {
            // Only an element-count offset over a zero-sized
            // element type reaches here (a zero byte total with
            // a nonzero count): no rule above could absorb it,
            // and the count has no byte denomination to carry,
            // so the structural position stands unchanged.
            return Ok(projection);
        }
        projection.push(RefProj::ByteOffset(total));
        Ok(projection)
    }

    /// The element index a pointer offset moves a sequence
    /// position to: the position `index` advanced by the
    /// offset. For a nonzero element size the offset is
    /// denominated in bytes (`total`, the accumulated byte
    /// displacement) and must land exactly on an element
    /// boundary. For a zero-sized element type the byte
    /// displacement is always zero and the positions are
    /// denominated in elements alone, so the index advances
    /// by the offset's element count (`off_count`) -- the
    /// same rule the `RefTarget::Value` arm of
    /// `offset_target` applies to constant aggregates
    /// ("whatever the element size"). A nonzero byte total
    /// over a zero-sized element type denominates no element
    /// position.
    fn offset_elem_index(
        index: i128,
        total: i128,
        size: i128,
        off_count: i128,
    ) -> Option<i128> {
        if size > 0 {
            let byte_pos = index.checked_mul(size)?.checked_add(total)?;
            if byte_pos < 0 || byte_pos % size != 0 {
                return None;
            }
            Some(byte_pos / size)
        } else {
            if total != 0 {
                return None;
            }
            let new_index = index.checked_add(off_count)?;
            if new_index < 0 {
                return None;
            }
            Some(new_index)
        }
    }

    /// Whether absorbing an offset into an element index over
    /// the position `projection` denotes would denominate the
    /// index in the wrong element size: the declared type at the
    /// position prices the sequence the offset ranges over, and
    /// its element size differs from the offset's own element
    /// size. The shape behind Issue #501's remaining family: a
    /// byte pointer's offset over a `ManuallyDrop<MaybeUninit<
    /// [u32; 2]>>` field -- conversion records no `array_position`
    /// verdict for the wrapper path, so the value-shape absorption
    /// below denominated the array's elements in bytes and turned
    /// a one-byte displacement into element index 1, splicing a
    /// four-byte write over the second element. A mismatched
    /// offset is not absorbed: it is carried as a byte
    /// displacement, which the byte view resolves at the true
    /// position. A position whose sequence element size the
    /// declared types cannot price keeps the value shape's own
    /// judgment, as before.
    fn absorb_denomination_mismatch(
        &self,
        frames: &[Frame],
        place: Option<(u64, usize)>,
        projection: &[RefProj],
        elem_size: Option<u64>,
    ) -> bool {
        let Some(offset_elem) = elem_size else {
            return false;
        };
        match self.declared_sequence_elem_size(frames, place, projection) {
            Some(seq_elem) => seq_elem != offset_elem,
            None => false,
        }
    }

    /// The element size of the sequence an offset over the
    /// position `projection` denotes ranges over, priced from the
    /// target local's declared type: the sequence the projection
    /// ends at, or the one its last index step ranges over when
    /// only whole-value entry steps (field-0 entries and
    /// downcasts, the transparent wrappers) follow that step.
    /// `None` when the walk cannot price the position -- a step
    /// it cannot follow, or an ending inside a sub-value whose
    /// denomination is not the recorded sequence's.
    fn declared_sequence_elem_size(
        &self,
        frames: &[Frame],
        place: Option<(u64, usize)>,
        projection: &[RefProj],
    ) -> Option<u64> {
        let (frame_id, local) = place?;
        let frame = &frames[self.frame_pos(frames, frame_id).ok()?];
        let body = self.program().functions.get(&frame.func)?;
        let mut cur = WalkTy::Ty(body.local_tys.get(local)?.clone());
        let mut variant = 0u32;
        // The element size of the sequence the most recent index
        // step ranged over, kept across the whole-value entry
        // steps that may follow it.
        let mut ranged_elem: Option<u64> = None;
        let mut at_sequence_end = false;
        for step in projection {
            at_sequence_end = false;
            match step {
                RefProj::Field(f) => {
                    if *f != 0 {
                        ranged_elem = None;
                    }
                    cur = self.field_walk_ty_union_aware(&cur, variant, *f)?;
                }
                RefProj::UnionField { idx, .. } => {
                    if *idx != 0 {
                        ranged_elem = None;
                    }
                    cur = self.field_walk_ty_union_aware(&cur, variant, *idx)?;
                }
                RefProj::Downcast(v) => {
                    variant = *v;
                }
                RefProj::Index(_) => {
                    let (size, elem) = self.sequence_elem(&cur)?;
                    ranged_elem = size;
                    cur = elem;
                }
                RefProj::Subslice { .. } => {
                    // A sub-slice step ranges over the same
                    // sequence: the position it denotes is a
                    // sub-sequence of the array or slice the
                    // walk is on, denominated in that
                    // sequence's elements, and the walk
                    // continues on the slice of those elements.
                    // Without this arm the denomination guard
                    // was blind at exactly the positions a
                    // slice-derived pointer carries, and the
                    // value-shape absorption denominated the
                    // sub-sequence in the offset's own units.
                    let WalkTy::Ty(ty) = &cur else {
                        return None;
                    };
                    let elem = match ty {
                        Ty::Array(elem, _) | Ty::Slice(elem) => {
                            (**elem).clone()
                        }
                        _ => return None,
                    };
                    ranged_elem = self.ty_size_full(&elem);
                    cur = WalkTy::Ty(Ty::Slice(Box::new(elem)));
                }
                RefProj::View(view) => {
                    cur = WalkTy::Ty(view.clone());
                    variant = 0;
                    ranged_elem = None;
                }
                _ => return None,
            }
            at_sequence_end = matches!(step, RefProj::Index(_));
        }
        if at_sequence_end {
            return ranged_elem;
        }
        // The position may sit behind single-field wrappers
        // the value model flattens (the `ManuallyDrop` a
        // `MaybeUninit` payload wears): descend through them
        // until the sequence the position ranges over prices.
        let mut cur = cur;
        for _ in 0..4 {
            if let Some((size, _)) = self.sequence_elem(&cur) {
                return size;
            }
            match self.field_walk_ty_union_aware(&cur, 0, 0) {
                Some(next) => cur = next,
                None => break,
            }
        }
        ranged_elem
    }

    /// [`Self::field_walk_ty`] with the union payload rule
    /// the value model keeps: a union's stored value holds
    /// its payload field alone, while the recorded shape may
    /// list a zero-sized field first (a union's `uninit: ()`
    /// field precedes the payload in `MaybeUninit`'s shape),
    /// so a step landing on a zero-sized field of a union
    /// continues at the field whose size is the union's own.
    fn field_walk_ty_union_aware(
        &self,
        cur: &WalkTy,
        variant: u32,
        idx: usize,
    ) -> Option<WalkTy> {
        let direct = self.field_walk_ty(cur, variant, idx)?;
        let union_key = match cur {
            WalkTy::Ty(Ty::Adt(name)) => self.adt_instance_key(name),
            WalkTy::Tag(tag) => Some(tag.trim().to_string()),
            _ => None,
        };
        let Some(key) = union_key else {
            return Some(direct);
        };
        if !self.adt_is_union(&key) {
            return Some(direct);
        }
        let zero_sized = match &direct {
            WalkTy::Ty(t) => self.ty_size_full(t) == Some(0),
            WalkTy::Tag(tag) => {
                matches!(self.layout_of(tag.trim()), Some((0, _)))
            }
        };
        if !zero_sized {
            return Some(direct);
        }
        let union_size = self.layout_of(&key).map(|(size, _)| size);
        for g in 0..8 {
            let Some(candidate) = self.field_walk_ty(cur, variant, g) else {
                continue;
            };
            let size = match &candidate {
                WalkTy::Ty(t) => self.ty_size_full(t).map(u128::from),
                WalkTy::Tag(tag) => self.layout_of(tag.trim()).map(|(size, _)| size),
            };
            if size.is_some_and(|sz| sz > 0 && Some(sz) == union_size) {
                return Some(candidate);
            }
        }
        Some(direct)
    }

    /// Absorb a byte displacement into an element index over the
    /// element aggregate `base` that `projection` denotes a
    /// position in (see the call in
    /// [`Self::offset_projection`]). The projection must navigate
    /// structurally (fields, downcasts, sub-slices, and index
    /// steps into aggregate elements — a position inside a
    /// nested aggregate, such as one row of a matrix) to an
    /// element container — a tuple, a byte string, or an ADT
    /// value whose fields are its elements — and end either at
    /// the container itself (element 0) or at one index step
    /// into it. The displacement must move the position by a
    /// whole number of the offset's element size and land within
    /// the container (one past the end included: such a pointer
    /// may be formed, and reading through it stays an explicit
    /// out-of-bounds error). Anything else answers `None`, and
    /// the caller carries the displacement as before.
    ///
    /// One position shape is judged at a different level: when
    /// the steps after the last index step only enter a whole
    /// sub-value — field-0 steps into single-field aggregates
    /// and downcasts, the shape a transparent-wrapper entry
    /// (`PtrField`) leaves — the position denotes that sub-value
    /// as a whole, so the offset ranges over the repetitions of
    /// the sub-value: the elements of the container the last
    /// index step ranged over, whose stride is the entered
    /// value's size exactly because every entry step is
    /// size-preserving. The index step is adjusted and the
    /// entry steps are kept. Judging such a position at the
    /// entered value instead would index the offset into the
    /// value's own fields — a different position entirely (the
    /// `MaybeUninit` buffer walk behind array clone).
    /// The element count of a container an offset position
    /// can sit in, denominated for an offset of element size
    /// `size`: a tuple's or ADT value's fields are its
    /// elements; a vector value in sparse form ranges over
    /// its storage (see `Value::SparseVec`), spare-capacity
    /// slots included; a byte string or string is a container
    /// only for a byte-sized offset. Any other shape denotes
    /// no container an offset can range over. One position
    /// is excepted in `absorb_displacement`'s final judgment:
    /// a position whose declared type is a union — there the
    /// ADT value's fields are the union's declared fields,
    /// each as wide as its own type, not elements of the
    /// offset's size (a one-byte displacement into a
    /// `MaybeUninit<u32>` value landed as field index 1,
    /// outside the payload the byte addresses).
    fn offset_container_count(container: &Value, size: i128) -> Option<i128> {
        match container {
            Value::Tuple(items) => i128::try_from(items.len()).ok(),
            Value::Enum { fields, .. } => i128::try_from(fields.len()).ok(),
            Value::SparseVec { elems, cap, .. } => {
                i128::try_from((*cap).max(elems.len() as u128)).ok()
            }
            Value::Bytes(b) => {
                if size != 1 {
                    return None;
                }
                i128::try_from(b.len()).ok()
            }
            Value::Str(text) => {
                if size != 1 {
                    return None;
                }
                i128::try_from(text.len()).ok()
            }
            _ => None,
        }
    }

    fn absorb_displacement(
        &self,
        base: &Value,
        projection: &[RefProj],
        total: i128,
        elem_size: Option<u64>,
        off_count: i128,
        storage_grows: bool,
        end_is_union: bool,
    ) -> Option<Vec<RefProj>> {
        let size = i128::from(elem_size?);
        // Navigate to the container the position sits in. A
        // sub-slice step descends into the sub-aggregate it
        // denotes (materialised on the side; the walk only reads
        // shapes and counts from it), so a position inside a
        // sub-slice of an element container — the back half of a
        // `split_at_mut` on a range slice, say — absorbs exactly
        // like a position in the container itself. An index step
        // that is not the last step descends into the element it
        // selects (which must be an aggregate the remaining
        // steps can navigate), so a position inside a nested
        // aggregate — an element of one row of a matrix, a field
        // of one element of an array — is judged at the
        // innermost container it sits in, the one the offset's
        // element size denominates.
        let mut temps: Vec<Box<Value>> = Vec::new();
        let mut cur: &Value = base;
        let mut prefix = projection.len();
        let mut index: i128 = 0;
        // The last index step the walk crossed — its position in
        // the projection, the container it ranges over and the
        // index it selects — and whether every step since then
        // only enters a whole sub-value (a field-0 step into a
        // single-field aggregate, or a downcast). A position of
        // that shape denotes the entered sub-value as a whole,
        // and an offset over it ranges over the container of
        // that index step, not over the entered value (see the
        // doc comment above).
        let mut index_level: Option<(usize, Option<i128>, bool, i128)> = None;
        let mut trailing_entry = true;
        for (j, step) in projection.iter().enumerate() {
            match step {
                RefProj::Field(idx) => {
                    // A field step after an index step keeps the
                    // whole-value-entry shape only when it enters
                    // a single-field aggregate at field 0 (the
                    // transparent wrappers): any other field is a
                    // genuine sub-position whose stride the offset
                    // cannot denominate.
                    let single_field = match cur {
                        Value::Tuple(items) => items.len() == 1,
                        Value::Enum { fields, .. } => fields.len() == 1,
                        Value::Coroutine { fields, .. } => fields.len() == 1,
                        Value::Closure { env, .. } => env.len() == 1,
                        _ => false,
                    };
                    if *idx != 0 || !single_field {
                        trailing_entry = false;
                    }
                    // The judgment above is made at the step's
                    // own level: a step that retries through a
                    // one-field wrapper below is out of range at
                    // that level, so its index is non-zero and
                    // the judgment already answers for the
                    // retried levels too.
                    // The transparent-wrapper descent of
                    // `project_value`: a field step past the end
                    // of a one-field wrapper the storage acquired
                    // through a wrapper pointer (a `MaybeUninit`
                    // pointee) retries on the wrapper's only
                    // field — the projection itself carries no
                    // wrapper step, so the prefix accounting is
                    // unaffected.
                    loop {
                        match cur {
                            Value::Tuple(items) => {
                                cur = items.get(*idx)?;
                                break;
                            }
                            Value::Enum { fields, .. } => {
                                if let Some(v) = fields.get(*idx) {
                                    cur = v;
                                    break;
                                }
                                if fields.len() == 1
                                    && wrapper_payload(&fields[0])
                                {
                                    cur = &fields[0];
                                    continue;
                                }
                                return None;
                            }
                            Value::Coroutine { fields, .. } => {
                                cur = fields.get(*idx)?;
                                break;
                            }
                            Value::Closure { env, .. } => {
                                cur = env.get(*idx)?;
                                break;
                            }
                            _ => return None,
                        }
                    }
                }
                RefProj::Downcast(_) => {
                    if !matches!(cur, Value::Enum { .. } | Value::Coroutine { .. }) {
                        return None;
                    }
                }
                RefProj::Subslice { offset, len } => {
                    trailing_entry = false;
                    let sub = subslice_value(cur, *offset, *len)?;
                    temps.push(Box::new(sub));
                    cur = temps.last().expect("just pushed");
                }
                RefProj::Index(idx) => {
                    // The trailing-entry judgment below reads
                    // only the container's element count and
                    // whether it is a tuple, so the step records
                    // those, not a clone of the container: a
                    // clone per index step made an offset over a
                    // position inside a large container cost the
                    // container's length.
                    index_level = Some((
                        j,
                        Self::offset_container_count(cur, size),
                        matches!(cur, Value::Tuple(_)),
                        i128::try_from(*idx).ok()?,
                    ));
                    trailing_entry = true;
                    if j + 1 == projection.len() {
                        prefix = j;
                        index = i128::try_from(*idx).ok()?;
                    } else {
                        // Descend into the selected element: the
                        // remaining steps navigate inside it, and
                        // a later index step sets the position
                        // afresh at that depth.
                        cur = match cur {
                            Value::Tuple(items) => items.get(*idx)?,
                            Value::Enum { fields, .. } => fields.get(*idx)?,
                            Value::SparseVec { elems, .. } => elems.get(*idx)?,
                            Value::Coroutine { fields, .. } => fields.get(*idx)?,
                            Value::Closure { env, .. } => env.get(*idx)?,
                            _ => return None,
                        };
                        prefix = projection.len();
                        index = 0;
                    }
                }
                _ => return None,
            }
        }
        // A position that ends in whole-value entry steps after
        // its last index step denotes the entered sub-value as a
        // whole: the offset ranges over the repetitions of that
        // sub-value in the container the index step ranged over
        // (the entry steps are size-preserving, so the offset's
        // element size is the stride there). Adjust that index
        // and keep the entry steps. A displacement that does not
        // land on a repetition boundary, or lands outside the
        // container, is not absorbed at this level — and is not
        // judged at the entered value either, whose fields the
        // offset does not denominate.
        if let Some((pos, snap_count, snap_is_tuple, snap_index)) = &index_level {
            let trailing = &projection[pos + 1..];
            if !trailing.is_empty() && trailing_entry {
                let count: i128 = (*snap_count)?;
                let new_index =
                    Self::offset_elem_index(*snap_index, total, size, off_count)?;
                if new_index > count
                    && !(storage_grows
                        && *snap_is_tuple
                        && new_index
                            <= crate::builtins::MAX_VEC_SET_LEN_ELEMENTS as i128)
                {
                    return None;
                }
                let new_index = usize::try_from(new_index).ok()?;
                let mut out: Vec<RefProj> = projection[..*pos].to_vec();
                out.push(RefProj::Index(new_index));
                out.extend_from_slice(trailing);
                return Some(out);
            }
        }
        // The container's element count, unwrapping the shapes a
        // pointer position can sit in: a fat reference denotes its
        // base's elements with the carried length, and a
        // single-field ADT whose only field is an element
        // aggregate is indexed through that field (the
        // `#[repr(simd)]` pun `project_value` also honours).
        // The container the pending index ranges over is
        // the value the walk ends on: the index-last arm
        // above does not advance `cur` past the container it
        // selects, and every other path leaves the position's
        // container in `cur` as well.
        // A position whose declared type is a union does
        // not absorb into the union value's fields (see
        // `offset_container_count`): the displacement is
        // denominated in the offset's element size, the
        // fields in their own types' widths. The one
        // exception is the single-field wrapper over an
        // element aggregate, which the unwrapping below
        // re-denominates over the aggregate itself.
        if end_is_union {
            if let Value::Enum { fields, .. } = cur {
                let unwraps = fields.len() == 1
                    && matches!(
                        fields[0],
                        Value::Tuple(_) | Value::Bytes(_)
                    );
                if !unwraps {
                    return None;
                }
            }
        }
        let mut container: &Value = cur;
        loop {
            match container {
                Value::FatRef { base, .. } => container = base,
                Value::Enum { fields, .. }
                    if fields.len() == 1
                        && matches!(fields[0], Value::Tuple(_) | Value::Bytes(_))
                        && prefix < projection.len() =>
                {
                    container = &fields[0];
                }
                _ => break,
            }
        }
        if matches!(container, Value::Uninit) {
            // The container the position's last index step
            // ranges over is not materialised yet: an
            // allocation's data field before its first write
            // (an `Arc::new_uninit_slice` buffer, whose
            // iterator advances its data pointer past element
            // 0 before any element lands). Its element count
            // is not knowable yet, but the position is
            // already denominated in the offset's elements by
            // the index step that stands, and the offset
            // moves it by whole elements, so the index
            // advances exactly as it would over the
            // materialised container -- the storage the
            // access itself materialises on use, bounded by
            // the same materialisation limit as the grown
            // tuple below. A walk that did not end on the
            // index step leaves the position inside the
            // unmaterialised value, which the offset does
            // not denominate; storage that cannot grow keeps
            // the carried displacement either way.
            if !storage_grows || prefix + 1 != projection.len() {
                return None;
            }
            let new_index =
                Self::offset_elem_index(index, total, size, off_count)?;
            if new_index > crate::builtins::MAX_VEC_SET_LEN_ELEMENTS as i128 {
                return None;
            }
            let new_index = usize::try_from(new_index).ok()?;
            let mut out: Vec<RefProj> = projection[..prefix].to_vec();
            out.push(RefProj::Index(new_index));
            return Some(out);
        }
        let count: i128 = Self::offset_container_count(container, size)?;
        let new_index = Self::offset_elem_index(index, total, size, off_count)?;
        // The stored length is the container's extent only
        // for storage that cannot grow: a sequence tuple in
        // allocation storage grows past its stored prefix
        // with uninitialized slots (the write navigation
        // grows it on access, bounded by the same
        // materialisation limit), so an offset denominated
        // in whole elements over such a container absorbs
        // up to that limit — the position it denotes is the
        // element the access itself will materialise.
        if new_index > count
            && !(storage_grows
                && matches!(container, Value::Tuple(_))
                && new_index <= crate::builtins::MAX_VEC_SET_LEN_ELEMENTS as i128)
        {
            return None;
        }
        let new_index = usize::try_from(new_index).ok()?;
        let mut out: Vec<RefProj> = projection[..prefix].to_vec();
        // Keep the input's form when the position stays at the
        // container base itself (see `offset_projection`).
        if prefix == projection.len() && new_index == 0 {
            return Some(out);
        }
        out.push(RefProj::Index(new_index));
        Some(out)
    }

    /// The sequence position a place target denotes, when it is
    /// directly determinable from the target local's declared
    /// type: the projection ranges over a sequence the local
    /// holds — the local itself (an array, or a sequence ADT
    /// whose value is its element sequence), or a sequence-typed
    /// field of it — and ends at the sequence base (element 0)
    /// or at a single index into it, possibly entered through
    /// whole-value entry steps (see [`split_sequence_position`]).
    /// Returns the number of leading steps that navigate to the
    /// sequence (a field path), the current element index, the
    /// element size, and the entry steps that follow the index
    /// step, which the caller's rebuilt projection keeps.
    fn array_position(
        &self,
        frames: &[Frame],
        place: Option<(u64, usize)>,
        projection: &[RefProj],
        base: Option<&Value>,
        elem_size: Option<u64>,
    ) -> Option<(usize, i128, i128, Vec<RefProj>)> {
        let (frame_id, local) = place?;
        let frame = &frames[self.frame_pos(frames, frame_id).ok()?];
        let body = self.program().functions.get(&frame.func)?;
        // Split the projection into a leading field path and
        // the position within the sequence it navigates to: an
        // optional index step and the whole-value entry steps
        // that may follow it.
        let mut path: Vec<usize> = Vec::new();
        let mut steps = projection;
        // A union field step navigates to one field of the
        // union exactly as a struct field step navigates to one
        // field of the struct: the field-index path the
        // conversion recorded (`field_elem_sizes` walks unions
        // alongside structs) counts it, and a sequence held
        // behind a union field -- the inline storage of a
        // hand-written small-vector union, a
        // `ManuallyDrop<MaybeUninit<[T; N]>>` -- denominates a
        // pointer offset over it in its elements just as a
        // sequence behind struct fields does (Issue #502).
        // Without this, the offset over such a position was
        // carried as a byte displacement, whose write spliced
        // into the base element bytes and whose read found no
        // value boundary.
        loop {
            match steps.split_first() {
                Some((RefProj::Field(f), rest)) => {
                    path.push(*f);
                    steps = rest;
                }
                Some((RefProj::UnionField { idx, .. }, rest)) => {
                    path.push(*idx);
                    steps = rest;
                }
                _ => break,
            }
        }
        // Whether the sequence's elements are not themselves
        // sequences, judged from the type the field path
        // navigates to: only then does a first-element index
        // step behind the leading index step denote the
        // entered element itself (see
        // `split_sequence_position`). An underivable type
        // leaves the step unjudged, as it was before.
        let index0_entry = (|| {
            let mut seq_ty = WalkTy::Ty(body.local_tys.get(local)?.clone());
            for &f in &path {
                seq_ty = self.field_walk_ty(&seq_ty, 0, f)?;
            }
            let (_, elem) = self.sequence_elem(&seq_ty)?;
            Some(!elem_is_sequence(&elem))
        })()
        .unwrap_or(false);
        let (cur, tail, consumed) = split_sequence_position(steps, index0_entry)?;
        if !path.is_empty() {
            // A sequence held in a field: the position ends at
            // an element of it, or at its base — a bare field
            // projection denotes element 0, exactly as a bare
            // local position does below. The one denomination
            // that must not be read as an element position is
            // the whole-field one: a pointer to the sequence
            // value itself, whose element size is the field
            // type's own size. When the offset's element size
            // is that size (and not also the sequence's
            // element size — the single-element case, where
            // the two readings coincide), the position stays
            // unjudged here and the displacement is carried.
            // A field type whose size is not derivable (a
            // debug shape can leave an array length
            // unresolved) gives no positive evidence of the
            // whole-field denomination, so the base reading
            // stands there too.
            // The element size is the one conversion recorded
            // for the field path, and the value held at the
            // path must actually be the element container, as
            // for the local case below.
            // The denomination records sit at the field path the
            // conversion walked by type. A pointer derived
            // through a wrapper's own accessor can carry one
            // more leading step than that walk recorded: the
            // `MaybeUninit` value step a `*mut MaybeUninit<[T; N]>`
            // field hands its `as_mut_ptr` result, where the
            // type walk recorded the sequence at the union field
            // itself and its elements one wrapper deeper (the
            // union field is the `MaybeUninit`, whose field 0 is
            // the unit payload, so no record exists at the
            // pointer's own path). The denomination then comes
            // from the longest recorded proper prefix of the
            // path, and the deeper-record descent below runs
            // from that prefix; the rebuilt projection still
            // keeps the pointer's full original prefix, exactly
            // as the descent case does. The fallback only
            // stands when the descent actually resolves the
            // denomination (checked after it runs); unresolved,
            // the position stays unjudged as before.
            let sizes_map = body.field_elem_sizes.get(local);
            let (mut elem, denom_path) = match sizes_map.and_then(|sizes| sizes.get(&path)) {
                Some(size) => (*size, path.clone()),
                None => {
                    let sizes = sizes_map?;
                    let prefix = (1..path.len())
                        .rev()
                        .find(|len| sizes.contains_key(&path[..*len]))?;
                    (sizes[&path[..prefix]], path[..prefix].to_vec())
                }
            };
            let direct_elem = elem;
            // A wrapper sequence field records the size of the
            // sequence it wraps, not of its elements: the field
            // at the path is a `MaybeUninit<[T; N]>` (the inline
            // storage behind a union field, Issue #502), whose
            // recorded element is the array as a whole, while a
            // pointer derived from it is denominated in the
            // array elements. The denomination that matches the
            // offset is the one the conversion recorded deeper
            // under the same field path -- through the wrapper
            // fields (`MaybeUninit` keeps its value in field 1,
            // a union payload, so the descent is not a uniform
            // field-0 walk) -- provided it is the only deeper
            // record denominated in the offset element size.
            // An offset denominated in a sub-element unit (a
            // byte- or half-element-priced advance, as in a
            // byte-priced advance cast back to the element type)
            // counts in a unit that divides the element size:
            // the caller's byte total is what decides
            // absorption, and it only absorbs landings exactly
            // on an element boundary, so a deeper record whose
            // size is a whole multiple of the offset unit
            // denominates the sequence just as an exact-size
            // record does.
            // The rebuilt projection keeps the original prefix:
            // the index step the caller appends resolves through
            // the wrappers exactly as the position original
            // index step did, and the held-value container check
            // below still judges the position itself.
            if cur.is_some() && elem_size.is_some() && elem_size != Some(elem) {
                if let Some(sizes) = body.field_elem_sizes.get(local) {
                    // The descent crosses at most two wrapper
                    // fields (the `MaybeUninit` value field and
                    // the field it wraps), and every recorded
                    // intermediate keeps the wrapped-whole
                    // denomination: the size only changes at the
                    // final step, where the sequence itself sits.
                    // A record deeper in an unrelated field (the
                    // fields of a `Vec` element type, say) fails
                    // one of these and leaves the direct
                    // denomination standing.
                    let descent = |recorded: &Vec<usize>| {
                        recorded.len() > denom_path.len()
                            && recorded.len() <= denom_path.len() + 2
                            && recorded[..denom_path.len()] == denom_path[..]
                            && (denom_path.len() + 1..recorded.len()).all(|mid| {
                                sizes
                                    .get(&recorded[..mid])
                                    .is_none_or(|mid_size| *mid_size == elem)
                            })
                    };
                    let mut deeper: Vec<u64> = sizes
                        .iter()
                        .filter(|(recorded, size)| descent(recorded) && Some(**size) == elem_size)
                        .map(|(_, size)| *size)
                        .collect();
                    deeper.dedup();
                    if deeper.len() == 1 {
                        elem = deeper[0];
                    } else if deeper.is_empty() {
                        // No deeper record is denominated in the
                        // offset's own unit: the offset counts in
                        // a sub-element unit (see above), so the
                        // sequence's denomination is the deepest
                        // deeper record whose size is a whole
                        // multiple of that unit -- the size only
                        // changes at the final step of the
                        // descent, where the sequence itself
                        // sits, and whole-size records at the
                        // shallower steps are multiples of it
                        // along the same chain.
                        if let Some(unit) = elem_size.filter(|unit| *unit > 0) {
                            let candidates: Vec<(usize, u64)> = sizes
                                .iter()
                                .filter(|(recorded, size)| {
                                    descent(recorded) && **size > unit && **size % unit == 0
                                })
                                .map(|(recorded, size)| (recorded.len(), *size))
                                .collect();
                            if let Some(deepest) = candidates.iter().map(|(len, _)| *len).max() {
                                let mut at_deepest: Vec<u64> = candidates
                                    .iter()
                                    .filter(|(len, _)| *len == deepest)
                                    .map(|(_, size)| *size)
                                    .collect();
                                at_deepest.dedup();
                                if at_deepest.len() == 1 {
                                    elem = at_deepest[0];
                                }
                            }
                        }
                    }
                }
            }
            // The prefix fallback (see the denomination lookup
            // above) only stands when the descent resolved the
            // denomination away from the wrapped-whole size the
            // prefix record carries, or the prefix record was
            // already denominated in the offset's own unit. An
            // unresolved fallback would judge the position with
            // the whole size and block the value-shape absorption
            // the caller tries next, so it stays unjudged.
            if denom_path.len() != path.len()
                && elem == direct_elem
                && elem_size != Some(elem)
            {
                return None;
            }
            let cur = match cur {
                Some(c) => c,
                None if !tail.is_empty() => 0,
                None => {
                    let root_ty = body.local_tys.get(local)?;
                    let mut cur_ty = WalkTy::Ty(root_ty.clone());
                    for &f in &path {
                        cur_ty = self.field_walk_ty(&cur_ty, 0, f)?;
                    }
                    // The field type's size, where it is
                    // derivable: a debug shape can leave an
                    // array's length unresolved (`[T; _]`), in
                    // which case the whole-field denomination
                    // cannot be positively identified and the
                    // base reading stands.
                    let field_size = match &cur_ty {
                        WalkTy::Ty(t) => self.ty_size_full(t),
                        WalkTy::Tag(tag) => self
                            .layout_of(tag)
                            .and_then(|(size, _)| u64::try_from(size).ok()),
                    };
                    if let Some(field_size) = field_size {
                        if elem_size == Some(field_size) && field_size != elem {
                            return None;
                        }
                    }
                    0
                }
            };
            // The held value is read through the leading steps
            // of the projection itself (a union step must stay a
            // union step: its reading reinterprets the held
            // field, where a plain field step would not).
            let field_steps: Vec<RefProj> = projection[..path.len()].to_vec();
            // Only the held value's shape is read here. On the
            // plain field path the projection borrows the held
            // value where it can: the owning projection clones
            // the whole element container -- a sort's scratch
            // buffer, say -- and this judgment runs on every
            // pointer offset over a field-held sequence, which
            // made offset-heavy guest code cost the container's
            // length per offset. The borrowed call is the
            // owning projection's own segment projector with
            // the same evidence (a field-only path is a single
            // segment to it), so the value judged is the same;
            // only the clone is gone. A path carrying a union
            // step keeps the owning read: its union reading is
            // not the segment projector's to make.
            let held_is_container = if field_steps
                .iter()
                .any(|s| matches!(s, RefProj::UnionField { .. }))
            {
                let held = self.value_target_value(base?, &field_steps).ok()?;
                matches!(
                    held,
                    Value::Tuple(_) | Value::Enum { .. } | Value::SparseVec { .. }
                )
            } else {
                let held = project_value_ref_ev(
                    Some(self.program()),
                    None,
                    base?,
                    &field_steps,
                    "<constant>",
                    "constant aggregate",
                )
                .ok()?;
                matches!(
                    held.as_ref(),
                    Value::Tuple(_) | Value::Enum { .. } | Value::SparseVec { .. }
                )
            };
            if !held_is_container {
                return None;
            }
            return Some((
                path.len() + consumed,
                cur,
                i128::from(elem),
                tail.to_vec(),
            ));
        }
        let elem = match body.local_tys.get(local)? {
            // The full pricing, not the bare one: an element
            // the bare table cannot size (a multi-field tuple,
            // an ADT named without its generic arguments)
            // still denominates the sequence, and leaving the
            // position unjudged here carried an array-priced
            // offset as a raw byte displacement the byte view
            // then refused at the value boundary. The full
            // pricing judges only offsets denominated in whole
            // elements or more, though: a sub-element unit (a
            // byte pointer's advance) over such an element
            // denotes a storage position, and absorbing its
            // boundary landing into an index would let a byte
            // write replace the element's whole value (a
            // `MaybeUninit` payload, an ADT element) instead
            // of splicing its byte image, so the position
            // stays unjudged for those, as it was while the
            // element went unpriced, and the displacement is
            // carried to the byte view.
            Ty::Array(elem, _) => match self.ty_size(elem) {
                Some(size) => size,
                None => {
                    let size = self.ty_size_full(elem)?;
                    if matches!(elem_size, Some(u) if u > 0 && u < size) {
                        return None;
                    }
                    size
                }
            },
            Ty::Adt(_) => {
                // A sequence ADT (a `Vec` above all): the value
                // the local holds is its element sequence, so a
                // position over it is denominated in the element
                // size conversion recorded for the local (see
                // `ir::Body::local_elem_sizes`; the IR type drops
                // the generic arguments the size is computed
                // from). The held value must actually be the
                // element container (a tuple of elements, an ADT
                // value whose fields are its elements, a sparse
                // vector): a sequence ADT in any other held shape
                // (a reference into it, an uninitialised slot)
                // denotes no element position.
                if !matches!(
                    base,
                    Some(
                        Value::Tuple(_)
                            | Value::Enum { .. }
                            | Value::SparseVec { .. }
                    )
                ) {
                    return None;
                }
                body.local_elem_sizes.get(local).copied().flatten()?
            }
            _ => return None,
        };
        Some((consumed, cur.unwrap_or(0), i128::from(elem), tail.to_vec()))
    }

    /// The array position a projection over the static `name`
    /// denotes, from the static's declared type as the driver
    /// recorded it in the program: the current element index and
    /// the element size in bytes, in the same form
    /// [`Self::array_position`] answers for a local. `None` when
    /// the static has no recorded type (a foreign item) or its
    /// declared type is not an array.
    fn static_array_position(
        &self,
        name: &str,
        projection: &[RefProj],
        elem_size: Option<u64>,
    ) -> Option<(usize, i128, i128, Vec<RefProj>)> {
        let static_ty = self.program().static_tys.get(name)?;
        let elem = match static_ty {
            // The same denomination rule as the local arm
            // (see `array_position`): the full pricing judges
            // only offsets denominated in whole elements or
            // more; a sub-element unit denotes a storage
            // position the byte view resolves.
            Ty::Array(elem, _) => match self.ty_size(elem) {
                Some(size) => size,
                None => {
                    let size = self.ty_size_full(elem)?;
                    if matches!(elem_size, Some(u) if u > 0 && u < size) {
                        return None;
                    }
                    size
                }
            },
            _ => return None,
        };
        let index0_entry = match self.sequence_elem(&WalkTy::Ty(static_ty.clone())) {
            Some((_, elem)) => !elem_is_sequence(&elem),
            None => false,
        };
        let (cur, tail, consumed) = split_sequence_position(projection, index0_entry)?;
        Some((consumed, cur.unwrap_or(0), i128::from(elem), tail.to_vec()))
    }

    /// The value a `Resolved::Value` target denotes: its base
    /// projected by the target's pending projection (the base
    /// itself when the projection is empty).
    pub(crate) fn value_target_value(
        &self,
        base: &Value,
        projection: &[RefProj],
    ) -> InterpResult<Value> {
        if projection.is_empty() {
            Ok(base.clone())
        } else {
            self.project_value_ref_t(
                base,
                projection,
                "<constant>",
                "constant aggregate",
                None,
            )
        }
    }
}

/// Split the steps that range over one sequence into the
/// element position they denote: an optional index step (the
/// current element; absent denotes the sequence base) and the
/// whole-value entry steps behind it — field-0 and downcast
/// steps, the shape a pointer cast into an element through a
/// transparent wrapper or a union payload leaves
/// (`[Index(k), Field(0)]` denotes element `k` entered through
/// the wrapper, and entry steps with no index step enter the
/// base element), and a first-element index step directly
/// behind the leading index step, the shape a cast to the
/// element type leaves. A leading sub-slice step
/// is navigation to a sub-sequence of the same elements and
/// is reported as consumed, so the caller's prefix keeps it.
/// The position is denominated in the
/// sequence's own elements, whatever type the pointer was cast
/// to: a cast changes the units a later offset counts in, not
/// the slots the stored sequence is laid out in, so an offset
/// over such a position must be priced by the sequence's
/// recorded element size and the entry steps kept, exactly as
/// the sequence accesses compose it (see
/// `Interpreter::seq_element_target`). Any other step shape
/// denotes no plain sequence position.
/// Whether a walked element type is itself a sequence an
/// index step ranges over: an array or slice type, or a
/// `Vec` ADT -- the sequence ADT whose elements an index
/// composition over a held aggregate selects. A generic
/// wrapper (`MaybeUninit`, `ManuallyDrop`) is not one: an
/// index step over the wrapper denotes the wrapped value
/// itself, which is what the cast-to-element-type spelling
/// leaves on a position.
fn elem_is_sequence(elem: &WalkTy) -> bool {
    match elem {
        WalkTy::Ty(Ty::Array(..) | Ty::Slice(..)) => true,
        WalkTy::Ty(Ty::Ref(inner)) => {
            elem_is_sequence(&WalkTy::Ty((**inner).clone()))
        }
        WalkTy::Ty(ty) => is_vec_adt_ty(ty),
        WalkTy::Tag(tag) => {
            let tag = tag.trim();
            tag.starts_with('[') || is_vec_adt_ty(&Ty::Adt(tag.to_string()))
        }
    }
}

fn split_sequence_position(
    steps: &[RefProj],
    index0_entry: bool,
) -> Option<(Option<i128>, &[RefProj], usize)> {
    // A leading sub-slice step navigates to a sub-sequence of
    // the sequence the position ranges over: the sub-sequence
    // is denominated in the same elements, so the step is
    // navigation (kept in the caller's prefix), and the
    // position within it is what the remaining steps denote.
    let (consumed, steps) = match steps.first() {
        Some(RefProj::Subslice { .. }) => (1, &steps[1..]),
        _ => (0, steps),
    };
    // Whole-value entry steps: a field-0 or downcast entry
    // denotes the entered value itself, at its own first
    // slot, so an offset over the position still ranges over
    // the sequence the entry steps ranged over, and only
    // whole-element landings absorb, with the entry steps
    // kept. A first-element index step directly behind the
    // leading index step is the spelling a cast to the
    // element type leaves on the pointer: the leading index
    // already denominated the position in the sequence's
    // elements and the index-0 step selects the entered
    // element's own first slot. That reading holds only when
    // the sequence's elements are not themselves sequences
    // (the caller judges, as `index0_entry`): over a
    // sequence of sequences the same step ranges over the
    // inner sequence, and the flat reading would denominate
    // an inner offset in the outer element size. Behind a
    // field entry the step likewise selects the field's own
    // sequence's first element, so it is never an entry step
    // there.
    let entry = |s: &RefProj| matches!(s, RefProj::Field(0) | RefProj::Downcast(_));
    let after_index = |rest: &[RefProj]| {
        rest.iter().all(entry)
            || (index0_entry
                && matches!(rest.first(), Some(RefProj::Index(0)))
                && rest[1..].iter().all(entry))
    };
    match steps {
        [RefProj::Index(i), rest @ ..] if after_index(rest) => {
            Some((Some(i128::try_from(*i).ok()?), rest, consumed))
        }
        rest if rest.iter().all(entry) => Some((None, rest, consumed)),
        _ => None,
    }
}

#[cfg(test)]
mod panic_report_tests {
    use super::*;

    fn location_stamp(file: &str, line: u128, col: u128) -> Value {
        Value::Ref(RefTarget::value(Value::Enum {
            variant: 0,
            fields: vec![
                Value::Str(file.to_string()),
                Value::Uint(line),
                Value::Uint(col),
            ],
        }))
    }

    fn report_frame(func: &str) -> Frame {
        Frame {
            id: 1,
            func: func.to_string(),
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

    /// Note one `&str`-payload panic at `guest.rs:3:7` on the
    /// interpreter, as its entry point would.
    fn note_str_panic(interp: &Interpreter) {
        interp.note_panic_stamp(location_stamp("guest.rs", 3, 7));
        interp.note_panic_origin(PanicOrigin::PanicFn);
        interp.note_panic_no_backtrace(false);
        interp.note_panic_static_str(true);
    }

    /// The default report for an uncaught panic: the head with
    /// the thread's name and id and the panic's location, the
    /// message, and the backtrace note (the style is Off).
    #[test]
    fn default_report_prints_head_message_and_note() {
        let program = Program::new();
        let mut interp = Interpreter::new(&program);
        // `BacktraceStyle::Off` (variant 2 in std's order).
        interp.set_backtrace_style(Value::Enum {
            variant: 2,
            fields: Vec::new(),
        });
        note_str_panic(&interp);
        let mut frames = Vec::new();
        interp.fire_panic_hook(&mut frames, 0, "boom", &None);
        assert_eq!(
            interp.error_output(),
            "\nthread 'main' (1) panicked at guest.rs:3:7:\nboom\n\
             note: run with `RUST_BACKTRACE=1` environment variable \
             to display a backtrace\n"
        );
    }

    /// The note is once per process (std's FIRST_PANIC): a
    /// second Off-style report in the same run omits it.
    #[test]
    fn default_report_note_prints_once() {
        let program = Program::new();
        let mut interp = Interpreter::new(&program);
        interp.set_backtrace_style(Value::Enum {
            variant: 2,
            fields: Vec::new(),
        });
        let mut frames = Vec::new();
        note_str_panic(&interp);
        interp.fire_panic_hook(&mut frames, 0, "boom", &None);
        interp.note_panic_consumed();
        note_str_panic(&interp);
        interp.fire_panic_hook(&mut frames, 0, "boom", &None);
        assert_eq!(
            interp.error_output(),
            "\nthread 'main' (1) panicked at guest.rs:3:7:\nboom\n\
             note: run with `RUST_BACKTRACE=1` environment variable \
             to display a backtrace\n\
             \nthread 'main' (1) panicked at guest.rs:3:7:\nboom\n"
        );
    }

    /// A second panic while the first is still in flight (a
    /// destructor panicking during cleanup) forces the full
    /// backtrace shape even when the configured style is Short.
    #[test]
    fn second_in_flight_panic_forces_full_backtrace() {
        let program = Program::new();
        let mut interp = Interpreter::new(&program);
        // `BacktraceStyle::Short` (variant 0 in std's order).
        interp.set_backtrace_style(Value::Enum {
            variant: 0,
            fields: Vec::new(),
        });
        let mut frames = vec![report_frame("guest::main"), report_frame("guest::main")];
        note_str_panic(&interp);
        interp.fire_panic_hook(&mut frames, 0, "boom", &None);
        let first = interp.error_output().to_string();
        assert!(first.contains("   0: __rustc::rust_begin_unwind\n"), "{first}");
        assert!(first.contains("note: Some details are omitted"), "{first}");
        // No consumption: the first panic is still in flight
        // when the second fires (at the same stack depth, as a
        // cleanup panic fires below its raise point).
        note_str_panic(&interp);
        interp.fire_panic_hook(&mut frames, 2, "boom again", &None);
        let second = &interp.error_output()[first.len()..];
        assert!(
            second.contains("   0:     0x555555554000 - __rustc::rust_begin_unwind\n"),
            "{second}"
        );
        assert!(!second.contains("note: Some details are omitted"), "{second}");
    }

    /// A panic raised while the hook runs prints the
    /// processing-panic sequence — the second panic's location
    /// and (for a static `&str` payload) its message, then the
    /// abort line — and marks the run for abort.
    #[test]
    fn panic_inside_hook_prints_processing_sequence() {
        let program = Program::new();
        let mut interp = Interpreter::new(&program);
        interp.set_in_panic_hook(true);
        note_str_panic(&interp);
        let payload = Some(PanicPayload {
            ty: "&str".to_string(),
            value: Box::new(Value::Str("hook boom".to_string())),
            type_id: None,
        });
        let mut frames = Vec::new();
        interp.fire_panic_hook(&mut frames, 0, "hook boom", &payload);
        assert_eq!(
            interp.error_output(),
            "panicked at guest.rs:3:7:\nhook boom\n\
             thread panicked while processing panic. aborting.\n"
        );
        assert!(interp.hook_abort.get());
    }

    /// A panic raised while the hook runs whose payload is a
    /// `begin_panic` payload (a literal `panic!`, a
    /// `panic_any`) prints the processing-panic sequence with
    /// an empty message: std's `Payload` wrapper answers
    /// `as_str()` with `None` even for a `&str` payload --
    /// only a static-str panic (a direct
    /// `core::panicking::panic`, as in
    /// [`panic_inside_hook_prints_processing_sequence`])
    /// prints its message there.
    #[test]
    fn panic_inside_hook_with_begin_panic_payload_prints_no_message() {
        let program = Program::new();
        let mut interp = Interpreter::new(&program);
        interp.set_in_panic_hook(true);
        // The stamp and origin of a `&str` raise, but no
        // static-str note: the raise was a `begin_panic`.
        interp.note_panic_stamp(location_stamp("guest.rs", 3, 7));
        interp.note_panic_origin(PanicOrigin::PanicFn);
        interp.note_panic_no_backtrace(false);
        let payload = Some(PanicPayload {
            ty: "&str".to_string(),
            value: Box::new(Value::Str("hook boom".to_string())),
            type_id: None,
        });
        let mut frames = Vec::new();
        interp.fire_panic_hook(&mut frames, 0, "hook boom", &payload);
        assert_eq!(
            interp.error_output(),
            "panicked at guest.rs:3:7:\n\n\
             thread panicked while processing panic. aborting.\n"
        );
        assert!(interp.hook_abort.get());
    }

    /// While an enclosing model produces the reports itself
    /// (the libtest harness model), the general printing is
    /// suppressed.
    #[test]
    fn suppressed_report_prints_nothing() {
        let program = Program::new();
        let mut interp = Interpreter::new(&program);
        interp.set_panic_report_suppressed(true);
        note_str_panic(&interp);
        let mut frames = Vec::new();
        interp.fire_panic_hook(&mut frames, 0, "boom", &None);
        assert_eq!(interp.error_output(), "");
    }

    /// The short shape follows std's printer across a
    /// short-backtrace region: the marker frames are not
    /// printed, the frames suspended between them are
    /// accounted by one omitted line, and the printed frames
    /// keep sequential indices. No shim frame is appended:
    /// the entry frame is not live in this rendering (no
    /// `run_with_report` entry is on the stack), as for a
    /// report rendered after `main` returned.
    #[test]
    fn short_backtrace_elides_the_region_between_the_markers() {
        let program = Program::new();
        let mut interp = Interpreter::new(&program);
        // `BacktraceStyle::Short` (variant 0 in std's order).
        interp.set_backtrace_style(Value::Enum {
            variant: 0,
            fields: Vec::new(),
        });
        note_str_panic(&interp);
        let mut frames = vec![
            report_frame("guest::main"),
            report_frame("guest::first"),
            report_frame("guest::__rust_end_short_backtrace"),
            report_frame("guest::first::{closure#0}"),
            report_frame("guest::second"),
            report_frame("guest::third"),
            report_frame("guest::__rust_begin_short_backtrace"),
            report_frame("guest::third::{closure#0}"),
            report_frame("guest::fourth"),
        ];
        interp.fire_panic_hook(&mut frames, 0, "boom", &None);
        assert_eq!(
            interp.error_output(),
            "\nthread 'main' (1) panicked at guest.rs:3:7:\nboom\n\
             stack backtrace:\n   0: __rustc::rust_begin_unwind\n   1: core::panicking::panic_fmt\n   2: core::panicking::panic\n   3: guest::fourth\n   4: guest::third::{closure#0}\n      [... omitted 3 frames ...]\n   5: guest::first\n   6: guest::main\n\
             note: Some details are omitted, run with `RUST_BACKTRACE=full` for a verbose backtrace.\n"
        );
    }

    /// The omitted line is singular for a one-frame region.
    #[test]
    fn short_backtrace_omitted_line_is_singular_for_one_frame() {
        let program = Program::new();
        let mut interp = Interpreter::new(&program);
        interp.set_backtrace_style(Value::Enum {
            variant: 0,
            fields: Vec::new(),
        });
        note_str_panic(&interp);
        let mut frames = vec![
            report_frame("guest::main"),
            report_frame("guest::outer"),
            report_frame("guest::__rust_end_short_backtrace"),
            report_frame("guest::hidden"),
            report_frame("guest::__rust_begin_short_backtrace"),
            report_frame("guest::visible"),
        ];
        interp.fire_panic_hook(&mut frames, 0, "boom", &None);
        assert_eq!(
            interp.error_output(),
            "\nthread 'main' (1) panicked at guest.rs:3:7:\nboom\n\
             stack backtrace:\n   0: __rustc::rust_begin_unwind\n   1: core::panicking::panic_fmt\n   2: core::panicking::panic\n   3: guest::visible\n      [... omitted 1 frame ...]\n   4: guest::outer\n   5: guest::main\n\
             note: Some details are omitted, run with `RUST_BACKTRACE=full` for a verbose backtrace.\n"
        );
    }
}


#[cfg(test)]
mod ptr_equality_tests {
    use super::*;

    fn probe_frame(interp: &Interpreter, func: &str, locals: Vec<Value>) -> Frame {
        let frame = Frame {
            id: 7,
            func: func.to_string(),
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
        };
        for (i, value) in locals.into_iter().enumerate() {
            if value != Value::Uninit {
                let frames: &[Frame] = std::slice::from_ref(&frame);
                let _ = interp.store_local(frames, &frame, i, value);
            }
        }
        frame
    }

    fn place_price(
        interp: &Interpreter,
        frames: &[Frame],
        local: usize,
        projection: Vec<RefProj>,
        leaf: Option<&Ty>,
    ) -> Option<u128> {
        interp
            .pointer_address(
                frames,
                &Value::Ref(RefTarget::Place {
                    frame: 7,
                    local,
                    projection,
                }),
                leaf,
            )
            .map(u128::from)
    }

    fn slots_of(interp: &Interpreter, func: &str) -> Vec<Option<u64>> {
        interp.slot_layout(func).expect("layout").slots.clone()
    }

    /// Two temporaries whose storage ranges are disjoint
    /// share a stack slot (and so compare address-equal,
    /// as stack colouring makes them natively); a third
    /// whose range spans both does not.
    #[test]
    fn storage_ranges_share_slots() {
        let mut program = Program::new();
        let block = BasicBlockData::new(
            vec![
                Statement { kind: StatementKind::StorageLive(Local(3)) },
                Statement { kind: StatementKind::StorageLive(Local(1)) },
                Statement::assign(
                    Place::from_index(1),
                    Rvalue::Use(Operand::Constant(Constant::Uint(1))),
                ),
                Statement { kind: StatementKind::StorageDead(Local(1)) },
                Statement { kind: StatementKind::StorageLive(Local(2)) },
                Statement::assign(
                    Place::from_index(2),
                    Rvalue::Use(Operand::Constant(Constant::Uint(2))),
                ),
                Statement { kind: StatementKind::StorageDead(Local(2)) },
                Statement { kind: StatementKind::StorageDead(Local(3)) },
            ],
            TerminatorKind::Return,
        );
        program.add_function(Body::new(
            "probe::f",
            0,
            vec![
                Ty::Unit,
                Ty::Int(IntTy::I32),
                Ty::Int(IntTy::I32),
                Ty::Int(IntTy::I32),
            ],
            vec![block],
        ));
        let interp = Interpreter::new(&program);
        let slots = slots_of(&interp, "probe::f");
        assert_eq!(slots[1], slots[2], "disjoint ranges share a slot");
        assert_ne!(slots[1], slots[3], "a spanning range keeps its own slot");
    }

    /// A larger local created between two same-sized
    /// temporaries does not capture the first temporary's
    /// slot: slots are claimed in local (creation) order,
    /// so the first temporary owns a slot of its own size
    /// class and the second -- which interferes with the
    /// larger local but not with the first temporary --
    /// reuses it. (Largest-first best fit placed the first
    /// temporary inside the larger local's slot and
    /// scattered the second: the equal-pointers-unequal
    /// inline2 shape.)
    #[test]
    fn creation_order_keeps_size_class_slots() {
        let mut program = Program::new();
        let block = BasicBlockData::new(
            vec![
                Statement { kind: StatementKind::StorageLive(Local(1)) },
                Statement { kind: StatementKind::StorageLive(Local(2)) },
                Statement::assign(
                    Place::from_index(2),
                    Rvalue::Use(Operand::Constant(Constant::Uint(1))),
                ),
                Statement { kind: StatementKind::StorageDead(Local(2)) },
                Statement { kind: StatementKind::StorageLive(Local(3)) },
                Statement::assign(
                    Place::from_index(3),
                    Rvalue::Use(Operand::Constant(Constant::Uint(3))),
                ),
                Statement { kind: StatementKind::StorageLive(Local(4)) },
                Statement::assign(
                    Place::from_index(4),
                    Rvalue::Use(Operand::Constant(Constant::Uint(4))),
                ),
                Statement { kind: StatementKind::StorageDead(Local(4)) },
                Statement { kind: StatementKind::StorageDead(Local(3)) },
                Statement { kind: StatementKind::StorageDead(Local(1)) },
            ],
            TerminatorKind::Return,
        );
        program.add_function(Body::new(
            "probe::f",
            0,
            vec![
                Ty::Unit,
                Ty::Uint(UintTy::Usize),
                Ty::Int(IntTy::I32),
                Ty::Uint(UintTy::Usize),
                Ty::Int(IntTy::I32),
            ],
            vec![block],
        ));
        let interp = Interpreter::new(&program);
        let slots = slots_of(&interp, "probe::f");
        assert_eq!(
            slots[2], slots[4],
            "sequential same-sized temporaries share a slot"
        );
        assert_ne!(slots[2], slots[3], "the intervening larger local does not");
        assert_ne!(slots[2], slots[1], "the long-lived local does not");
    }

    /// Without storage markers (optimised MIR), def/use
    /// liveness gives the same sharing: two locals used in
    /// disjoint statement ranges share, one used across
    /// both does not.
    #[test]
    fn def_use_ranges_share_slots() {
        let mut program = Program::new();
        let block = BasicBlockData::new(
            vec![
                Statement::assign(
                    Place::from_index(3),
                    Rvalue::Use(Operand::Constant(Constant::Uint(7))),
                ),
                Statement::assign(
                    Place::from_index(1),
                    Rvalue::Use(Operand::Constant(Constant::Uint(1))),
                ),
                Statement::assign(
                    Place::from_index(0),
                    Rvalue::Use(Operand::Copy(Place::from_index(1))),
                ),
                Statement::assign(
                    Place::from_index(2),
                    Rvalue::Use(Operand::Constant(Constant::Uint(2))),
                ),
                Statement::assign(
                    Place::from_index(0),
                    Rvalue::Use(Operand::Copy(Place::from_index(2))),
                ),
                Statement::assign(
                    Place::from_index(0),
                    Rvalue::Use(Operand::Copy(Place::from_index(3))),
                ),
            ],
            TerminatorKind::Return,
        );
        program.add_function(Body::new(
            "probe::f",
            0,
            vec![
                Ty::Uint(UintTy::Usize),
                Ty::Int(IntTy::I32),
                Ty::Int(IntTy::I32),
                Ty::Int(IntTy::I32),
            ],
            vec![block],
        ));
        let interp = Interpreter::new(&program);
        let slots = slots_of(&interp, "probe::f");
        assert_eq!(slots[1], slots[2], "disjoint def/use ranges share");
        assert_ne!(slots[1], slots[3], "a spanning def/use range does not");
    }

    /// The equal-pointers-unequal shape without storage
    /// markers: `a` (a `usize` holding the first `v`'s
    /// address) is defined from `v1` and stays live across
    /// `v2`'s whole range. In creation order `v1` squats
    /// in `a`'s slot (their ranges are disjoint), which
    /// leaves `v2` -- whose range overlaps `a` -- no slot
    /// the colouring can reuse, so the two `v`s land at
    /// different addresses even though native stack
    /// colouring makes them coincide. Displacement moves
    /// `a` to a fresh slot so both `v`s share one.
    #[test]
    fn displaced_blocker_lets_scoped_locals_share() {
        let mut program = Program::new();
        let block = BasicBlockData::new(
            vec![
                Statement::assign(
                    Place::from_index(2),
                    Rvalue::Use(Operand::Constant(Constant::Uint(0))),
                ),
                Statement::assign(
                    Place::from_index(1),
                    Rvalue::Use(Operand::Copy(Place::from_index(2))),
                ),
                Statement::assign(
                    Place::from_index(3),
                    Rvalue::Use(Operand::Constant(Constant::Uint(0))),
                ),
                Statement::assign(
                    Place::from_index(4),
                    Rvalue::Use(Operand::Copy(Place::from_index(3))),
                ),
                Statement::assign(
                    Place::from_index(5),
                    Rvalue::Use(Operand::Copy(Place::from_index(1))),
                ),
                Statement::assign(
                    Place::from_index(6),
                    Rvalue::Use(Operand::Copy(Place::from_index(4))),
                ),
            ],
            TerminatorKind::Return,
        );
        program.add_function(Body::new(
            "probe::f",
            0,
            vec![
                Ty::Unit,
                Ty::Uint(UintTy::Usize),
                Ty::Int(IntTy::I32),
                Ty::Int(IntTy::I32),
                Ty::Uint(UintTy::Usize),
                Ty::Uint(UintTy::Usize),
                Ty::Uint(UintTy::Usize),
            ],
            vec![block],
        ));
        let interp = Interpreter::new(&program);
        let slots = slots_of(&interp, "probe::f");
        assert_eq!(
            slots[2], slots[3],
            "the two block-scoped locals share a slot"
        );
        assert_ne!(
            slots[1], slots[2],
            "the long-lived address holder keeps its own slot"
        );
    }

    /// The provenance call-chain shape of the same
    /// family: the address of each block-scoped `v` is
    /// taken through `ptr::from_ref(&v).addr()`, so the
    /// reference flows through a pointer temporary that
    /// stays live into the next block, and the `usize`
    /// the chain produces (`a`, then `b`) is live across
    /// the other `v`'s whole range. The taken locals are
    /// alive exactly over their holders' ranges -- the
    /// scalar the chain ends in holds no reference -- so
    /// the two `v`s are disjoint, and the second joins
    /// the first's slot (displacing the long-lived `a`
    /// that squats in it) instead of the pointer
    /// temporary's slot.
    #[test]
    fn call_chain_scoped_locals_share() {
        let mut program = Program::new();
        let call = |func: &str,
                    arg: Operand,
                    dest: usize,
                    target: usize|
         -> TerminatorKind {
            TerminatorKind::Call {
                func: func.to_string(),
                args: vec![arg],
                destination: Place::from_index(dest),
                target: Some(BasicBlock(target)),
            }
        };
        let ptr_ty = || Ty::Ref(Box::new(Ty::Int(IntTy::I32)));
        let blocks = vec![
            BasicBlockData::new(
                vec![
                    Statement::assign(
                        Place::from_index(2),
                        Rvalue::Use(Operand::Constant(Constant::Uint(0))),
                    ),
                    Statement::assign(
                        Place::from_index(4),
                        Rvalue::Ref(Place::from_index(2)),
                    ),
                ],
                call(
                    "core::ptr::from_ref",
                    Operand::Copy(Place::from_index(4)),
                    3,
                    1,
                ),
            ),
            BasicBlockData::new(
                vec![],
                call(
                    "core::ptr::addr",
                    Operand::Move(Place::from_index(3)),
                    1,
                    2,
                ),
            ),
            BasicBlockData::new(
                vec![
                    Statement::assign(
                        Place::from_index(6),
                        Rvalue::Use(Operand::Constant(Constant::Uint(0))),
                    ),
                    Statement::assign(
                        Place::from_index(8),
                        Rvalue::Ref(Place::from_index(6)),
                    ),
                ],
                call(
                    "core::ptr::from_ref",
                    Operand::Copy(Place::from_index(8)),
                    7,
                    3,
                ),
            ),
            BasicBlockData::new(
                vec![],
                call(
                    "core::ptr::addr",
                    Operand::Move(Place::from_index(7)),
                    5,
                    4,
                ),
            ),
            BasicBlockData::new(
                vec![
                    Statement::assign(
                        Place::from_index(9),
                        Rvalue::Use(Operand::Copy(Place::from_index(1))),
                    ),
                    Statement::assign(
                        Place::from_index(10),
                        Rvalue::Use(Operand::Copy(Place::from_index(5))),
                    ),
                    Statement::assign(
                        Place::from_index(0),
                        Rvalue::Use(Operand::Copy(Place::from_index(9))),
                    ),
                ],
                TerminatorKind::Return,
            ),
        ];
        program.add_function(Body::new(
            "probe::f",
            0,
            vec![
                Ty::Unit,
                Ty::Uint(UintTy::Usize),
                Ty::Int(IntTy::I32),
                ptr_ty(),
                ptr_ty(),
                Ty::Uint(UintTy::Usize),
                Ty::Int(IntTy::I32),
                ptr_ty(),
                ptr_ty(),
                Ty::Uint(UintTy::Usize),
                Ty::Uint(UintTy::Usize),
            ],
            blocks,
        ));
        let interp = Interpreter::new(&program);
        let slots = slots_of(&interp, "probe::f");
        assert_eq!(
            slots[2], slots[6],
            "the two block-scoped locals share a slot"
        );
        assert_ne!(
            slots[1], slots[2],
            "the long-lived address holder keeps its own slot"
        );
        assert_ne!(
            slots[5], slots[6],
            "the second address holder keeps its own slot"
        );
    }

    /// Retained frame bases are bounded (issue #399): a long
    /// run of frames that have already returned drops the
    /// oldest bases, while the executing frame and the newest
    /// registrations keep theirs — and the live frame's places
    /// still price arithmetically afterwards.
    #[test]
    fn frame_bases_are_bounded_and_live_frames_keep_theirs() {
        let mut program = Program::new();
        program.add_function(Body::new(
            "probe::f",
            0,
            vec![Ty::Unit, Ty::Uint(UintTy::U64)],
            vec![],
        ));
        let interp = Interpreter::new(&program);
        let frames = vec![probe_frame(&interp, 
            "probe::f",
            vec![Value::Unit, Value::Uint(3)],
        )];
        interp.register_frame_base(&frames, 7, "probe::f");
        let live_price = place_price(
            &interp,
            &frames,
            1,
            vec![],
            Some(&Ty::Uint(UintTy::U64)),
        );
        assert!(live_price.is_some(), "live frame prices arithmetically");
        let total = (FRAME_INFO_LIMIT * 2) as u64;
        for id in 100..100 + total {
            interp.register_frame_base(&frames, id, "probe::f");
        }
        {
            let info = interp.frame_info.borrow();
            assert!(
                info.len() <= FRAME_INFO_LIMIT,
                "retained {} frame bases",
                info.len()
            );
            assert!(info.contains_key(&7), "live frame keeps its base");
            assert!(
                info.contains_key(&(99 + total)),
                "newest frame keeps its base"
            );
            assert!(
                !info.contains_key(&100),
                "oldest returned frame's base is dropped"
            );
        }
        assert_eq!(
            place_price(
                &interp,
                &frames,
                1,
                vec![],
                Some(&Ty::Uint(UintTy::U64)),
            ),
            live_price,
            "live frame's price is unchanged by the eviction"
        );
    }

    /// Two block-scoped locals in *different blocks* of one
    /// body (the equal-pointers-unequal shape with a call or
    /// a print between the scopes) share a slot: the second
    /// scope's holder is defined and last used inside its
    /// own block, so nothing about it is live in the first
    /// scope's block -- a block-level liveness that counts a
    /// use the same block's earlier definition satisfies as
    /// live-in would propagate the holder to every
    /// predecessor block and scatter the second local. A
    /// local spanning both scopes shares with neither.
    #[test]
    fn scoped_locals_in_later_blocks_share_slots() {
        let mut program = Program::new();
        let goto = |t: usize| TerminatorKind::Goto {
            target: BasicBlock(t),
        };
        let block0 = BasicBlockData::new(
            vec![
                Statement::assign(
                    Place::from_index(7),
                    Rvalue::Use(Operand::Constant(Constant::Uint(7))),
                ),
                Statement::assign(
                    Place::from_index(2),
                    Rvalue::Use(Operand::Constant(Constant::Uint(0))),
                ),
                Statement::assign(
                    Place::from_index(3),
                    Rvalue::Ref(Place::from_index(2)),
                ),
                Statement::assign(
                    Place::from_index(1),
                    Rvalue::PtrToInt(Operand::Copy(Place::from_index(3))),
                ),
            ],
            goto(1),
        );
        let block1 = BasicBlockData::new(
            vec![
                Statement::assign(
                    Place::from_index(5),
                    Rvalue::Use(Operand::Constant(Constant::Uint(0))),
                ),
                Statement::assign(
                    Place::from_index(6),
                    Rvalue::Ref(Place::from_index(5)),
                ),
                Statement::assign(
                    Place::from_index(4),
                    Rvalue::PtrToInt(Operand::Copy(Place::from_index(6))),
                ),
            ],
            goto(2),
        );
        let block2 = BasicBlockData::new(
            vec![Statement::assign(
                Place::from_index(0),
                Rvalue::Use(Operand::Copy(Place::from_index(7))),
            )],
            TerminatorKind::Return,
        );
        program.add_function(Body::new(
            "probe::f",
            0,
            vec![
                Ty::Uint(UintTy::Usize),
                Ty::Uint(UintTy::Usize),
                Ty::Int(IntTy::I32),
                Ty::Ref(Box::new(Ty::Int(IntTy::I32))),
                Ty::Uint(UintTy::Usize),
                Ty::Int(IntTy::I32),
                Ty::Ref(Box::new(Ty::Int(IntTy::I32))),
                Ty::Int(IntTy::I32),
            ],
            vec![block0, block1, block2],
        ));
        let interp = Interpreter::new(&program);
        let slots = slots_of(&interp, "probe::f");
        assert_eq!(
            slots[2], slots[5],
            "disjoint block-scoped locals share a slot"
        );
        assert_ne!(slots[7], slots[2], "a spanning local does not");
        assert_ne!(slots[7], slots[5], "a spanning local does not");
        assert_ne!(
            slots[1], slots[2],
            "the address integer does not share with its pointee"
        );
    }

    /// The strict-provenance shape: the first scope's
    /// address reaches its integer through a *call* whose
    /// destination is the integer local (`addr()`), and the
    /// integer is live across the second scope. A scalar
    /// call destination cannot hold the pointer, so it must
    /// not absorb the argument's carry -- absorbing it
    /// would keep the first local's storage alive for the
    /// integer's whole range and scatter the second local,
    /// though the two scopes are disjoint.
    #[test]
    fn scalar_call_result_does_not_carry_the_pointee() {
        let mut program = Program::new();
        let block0 = BasicBlockData::new(
            vec![
                Statement::assign(
                    Place::from_index(2),
                    Rvalue::Use(Operand::Constant(Constant::Uint(0))),
                ),
                Statement::assign(
                    Place::from_index(3),
                    Rvalue::Ref(Place::from_index(2)),
                ),
            ],
            TerminatorKind::Call {
                func: "probe::addr".to_string(),
                args: vec![Operand::Copy(Place::from_index(3))],
                destination: Place::from_index(1),
                target: Some(BasicBlock(1)),
            },
        );
        let block1 = BasicBlockData::new(
            vec![
                Statement::assign(
                    Place::from_index(4),
                    Rvalue::Use(Operand::Constant(Constant::Uint(0))),
                ),
                Statement::assign(
                    Place::from_index(5),
                    Rvalue::Ref(Place::from_index(4)),
                ),
                Statement::assign(
                    Place::from_index(6),
                    Rvalue::PtrToInt(Operand::Copy(Place::from_index(5))),
                ),
                Statement::assign(
                    Place::from_index(0),
                    Rvalue::Use(Operand::Copy(Place::from_index(1))),
                ),
            ],
            TerminatorKind::Return,
        );
        program.add_function(Body::new(
            "probe::f",
            0,
            vec![
                Ty::Uint(UintTy::Usize),
                Ty::Uint(UintTy::Usize),
                Ty::Int(IntTy::I32),
                Ty::Ref(Box::new(Ty::Int(IntTy::I32))),
                Ty::Int(IntTy::I32),
                Ty::Ref(Box::new(Ty::Int(IntTy::I32))),
                Ty::Uint(UintTy::Usize),
            ],
            vec![block0, block1],
        ));
        let interp = Interpreter::new(&program);
        let slots = slots_of(&interp, "probe::f");
        assert_eq!(
            slots[2], slots[4],
            "disjoint scopes share a slot across a scalar call result"
        );
        assert_ne!(
            slots[1], slots[2],
            "the address integer does not share with its pointee"
        );
    }

    /// A zero-sized local's address is its alignment (the
    /// dangling address): 1 for a unit, 4 for an align-4
    /// zero-sized ADT.
    #[test]
    fn zero_sized_locals_price_at_their_alignment() {
        let mut program = Program::new();
        program
            .adt_layouts
            .insert("probe::Z".to_string(), (0, 4));
        program.add_function(Body::new(
            "probe::f",
            0,
            vec![Ty::Unit, Ty::Unit, Ty::Adt("probe::Z".to_string())],
            vec![],
        ));
        let interp = Interpreter::new(&program);
        let frames = vec![probe_frame(&interp, 
            "probe::f",
            vec![Value::Unit, Value::Unit, Value::Enum { variant: 0, fields: vec![] }],
        )];
        interp.register_frame_base(&[], 7, "probe::f");
        assert_eq!(
            place_price(&interp, &frames, 1, vec![], Some(&Ty::Unit)),
            Some(1),
        );
        assert_eq!(
            place_price(
                &interp,
                &frames,
                2,
                vec![],
                Some(&Ty::Adt("probe::Z".to_string())),
            ),
            Some(4),
        );
    }

    /// A packed field's address is its root's address plus
    /// its layout offset, unaligned tail included.
    #[test]
    fn packed_field_price_is_root_plus_offset() {
        let mut program = Program::new();
        program
            .adt_layouts
            .insert("probe::P".to_string(), (9, 1));
        program.adt_field_layouts.insert(
            "probe::P".to_string(),
            vec![vec![(0, 1), (1, 8)]],
        );
        program.add_function(Body::new(
            "probe::f",
            0,
            vec![Ty::Unit, Ty::Adt("probe::P".to_string())],
            vec![],
        ));
        let interp = Interpreter::new(&program);
        let frames = vec![probe_frame(&interp, 
            "probe::f",
            vec![
                Value::Unit,
                Value::Enum {
                    variant: 0,
                    fields: vec![Value::Uint(3), Value::Uint(4)],
                },
            ],
        )];
        interp.register_frame_base(&[], 7, "probe::f");
        let root = place_price(&interp, &frames, 1, vec![], None).expect("root");
        let tail = place_price(
            &interp,
            &frames,
            1,
            vec![RefProj::Field(1)],
            Some(&Ty::Uint(UintTy::U64)),
        )
        .expect("tail");
        assert_eq!(tail, root + 1);
    }

    #[test]
    fn statics_address_in_the_statics_region() {
        let mut program = Program::new();
        program
            .static_tys
            .insert("probe::A".to_string(), Ty::Uint(UintTy::U64));
        program
            .static_tys
            .insert("probe::B".to_string(), Ty::Unit);
        let interp = Interpreter::new(&program);
        let price = |name: &str| {
            interp
                .pointer_address(
                    &[],
                    &Value::Ref(RefTarget::Static {
                        name: name.to_string(),
                        projection: vec![],
                    }),
                    None,
                )
                .expect("static address")
        };
        let a = price("probe::A");
        let b = price("probe::B");
        assert_ne!(a, 0);
        assert_eq!(a % 8, 0, "the u64 static sits at its alignment");
        assert_eq!(b - a, 8);
    }

    #[test]
    fn alloc_addresses_follow_creation_order() {
        let program = Program::new();
        let interp = Interpreter::new(&program);
        let id1 = interp.alloc_insert(Value::Tuple(vec![]));
        interp.record_alloc_layout(id1, 16, 4);
        interp.record_alloc_ty(
            id1,
            Ty::Array(Box::new(Ty::Uint(UintTy::U32)), 4),
        );
        let id2 = interp.alloc_insert(Value::Tuple(vec![]));
        interp.record_alloc_layout(id2, 8, 8);
        let price = |id: u64, projection: Vec<RefProj>| {
            interp
                .pointer_address(
                    &[],
                    &Value::Ref(RefTarget::Alloc { id, projection }),
                    Some(&Ty::Uint(UintTy::U32)),
                )
                .expect("alloc address")
        };
        let base1 = price(id1, vec![]);
        let base2 = price(id2, vec![]);
        assert_ne!(base1, 0);
        assert_eq!(base2 - base1, 16);
        assert_eq!(price(id1, vec![RefProj::Index(2)]) - base1, 8);
    }

    /// Fat-pointer order is (address, length): two slices
    /// of one buffer starting at the same position order
    /// by length, through the direct binary operation MIR
    /// lowers `<` to.
    #[test]
    fn fat_pointer_order_falls_through_to_length() {
        let program = Program::new();
        let interp = Interpreter::new(&program);
        let id = interp.alloc_insert(Value::Tuple(vec![]));
        interp.record_alloc_layout(id, 16, 4);
        interp.record_alloc_ty(
            id,
            Ty::Array(Box::new(Ty::Uint(UintTy::U32)), 4),
        );
        let base = Value::Ref(RefTarget::Alloc {
            id,
            projection: vec![],
        });
        let p0 = Value::FatRef { base: Box::new(base.clone()), len: 0 };
        let p1 = Value::FatRef { base: Box::new(base), len: 1 };
        let addr_of = |v: &Value| interp.pointer_address(&[], v, None).map(u128::from);
        let lt = eval_binary(BinOp::Lt, &p0, &p1, None, false, &addr_of, &|_| None)
            .expect("lt");
        assert_eq!(lt.0, Value::Bool(true));
        let eq = eval_binary(BinOp::Eq, &p0, &p1, None, false, &addr_of, &|_| None)
            .expect("eq");
        assert_eq!(eq.0, Value::Bool(false));
        let cmp = eval_binary(BinOp::Cmp, &p0, &p1, None, false, &addr_of, &|_| None)
            .expect("cmp");
        assert_eq!(
            cmp.0,
            Value::Enum { variant: 0, fields: vec![] },
            "cmp is Less"
        );
    }

    /// The frame-table sweep drops entries of frames that
    /// have returned and are outside the recent window,
    /// and keeps the executing stack's and the window's:
    /// without it the handle and slot-owner tables grow by
    /// one entry per frame ever pushed.
    #[test]
    fn frame_table_sweep_drops_returned_frames() {
        let program = Program::new();
        let interp = Interpreter::new(&program);
        let newest: u64 = 100_000;
        let floor = newest - FRAME_INFO_RECENT;
        {
            let mut handles = interp.local_handles.borrow_mut();
            let mut owners = interp.local_slot_owners.borrow_mut();
            // Two named frames (one live, one returned), a
            // bulk of long-returned frames past the limit,
            // and the recent window below `newest`.
            for fid in [1u64, 2]
                .into_iter()
                .chain(10..10 + FRAME_TABLE_LIMIT as u64)
                .chain(floor..=newest)
            {
                handles.insert((fid, 0), Value::Unit);
                owners.insert((fid, 0x1000), 0);
            }
        }
        // The executing stack names frame 1: old, but live.
        let live = Frame {
            id: 1,
            func: "probe::main".to_string(),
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
        };
        interp.evict_frame_tables(&[live], newest);
        let handles = interp.local_handles.borrow();
        let owners = interp.local_slot_owners.borrow();
        // The live frame's entries survive.
        assert!(handles.contains_key(&(1, 0)));
        assert!(owners.contains_key(&(1, 0x1000)));
        // A returned frame outside the window is dropped.
        assert!(!handles.contains_key(&(2, 0)));
        assert!(!owners.contains_key(&(2, 0x1000)));
        // The recent window below `newest` is kept.
        assert!(handles.contains_key(&(floor, 0)));
        assert!(owners.contains_key(&(newest, 0x1000)));
        // And the tables are back near the window's size,
        // not the total call count's.
        assert!(handles.len() <= FRAME_INFO_RECENT as usize + 2);
        assert!(owners.len() <= FRAME_INFO_RECENT as usize + 2);
    }

    /// Dyn-pointer order is (address, vtable word): two
    /// trait objects over one address with different
    /// vtables are unequal, and their order is the vtable
    /// words' order — the vtable addresses the pointers
    /// flatten to, so the comparison agrees with the order
    /// a guest computes from the transmuted words.
    #[test]
    fn dyn_pointer_order_uses_the_vtable_word() {
        let program = Program::new();
        let interp = Interpreter::new(&program);
        let id = interp.alloc_insert(Value::Tuple(vec![]));
        interp.record_alloc_layout(id, 16, 4);
        let base = Value::Ref(RefTarget::Alloc {
            id,
            projection: vec![],
        });
        let d1 = interp.dyn_ref_with(
            base.clone(),
            VtableTemplate {
                concrete: "probe::C".to_string(),
                traits: vec!["probe::T1".to_string()],
                glue: None,
                type_id: None,
                vtable_methods: Vec::new(),
            },
        );
        let d2 = interp.dyn_ref_with(
            base,
            VtableTemplate {
                concrete: "probe::C".to_string(),
                traits: vec!["probe::T2".to_string()],
                glue: None,
                type_id: None,
                vtable_methods: Vec::new(),
            },
        );
        let addr_of = |v: &Value| interp.pointer_address(&[], v, None).map(u128::from);
        let word_of = |v: &Value| interp.dyn_vtable_word(v);
        let eq = eval_binary(BinOp::Eq, &d1, &d2, None, false, &addr_of, &word_of)
            .expect("eq");
        assert_eq!(eq.0, Value::Bool(false));
        let w1 = interp.dyn_vtable_word(&d1).expect("w1");
        let w2 = interp.dyn_vtable_word(&d2).expect("w2");
        assert_ne!(w1, w2);
        let cmp = eval_binary(BinOp::Cmp, &d1, &d2, None, false, &addr_of, &word_of)
            .expect("cmp");
        let want = match w1.cmp(&w2) {
            std::cmp::Ordering::Less => 0,
            std::cmp::Ordering::Equal => 1,
            std::cmp::Ordering::Greater => 2,
        };
        assert_eq!(cmp.0, Value::Enum { variant: want, fields: vec![] });
    }

    /// Fields of a tuple whose element type is a bare ADT
    /// name denoting several recorded instances price from
    /// the field layouts conversion recorded for the local:
    /// the root local still gets a stack slot (its recorded
    /// size), and each field sits at its declaration-order
    /// offset, as natively (the `S<[u8; N]>` fields of
    /// stdlib-unit-tests/raw-fat-ptr).
    #[test]
    fn recorded_field_layouts_price_ambiguous_adt_fields() {
        let mut program = Program::new();
        program
            .adt_layouts
            .insert("probe::S<[u8; 2]>".to_string(), (8, 4));
        program
            .adt_layouts
            .insert("probe::S<[u8; 3]>".to_string(), (8, 4));
        let mut body = Body::new(
            "probe::f",
            0,
            vec![
                Ty::Unit,
                Ty::Tuple(vec![
                    Ty::Adt("probe::S".to_string()),
                    Ty::Adt("probe::S".to_string()),
                    Ty::Adt("probe::S".to_string()),
                ]),
            ],
            vec![],
        );
        let mut layouts = sparagmos_mir::FastMap::default();
        layouts.insert(Vec::new(), (24, 4));
        layouts.insert(vec![0], (8, 4));
        layouts.insert(vec![1], (8, 4));
        layouts.insert(vec![2], (8, 4));
        body.local_field_layouts = vec![Default::default(), layouts];
        program.add_function(body);
        let interp = Interpreter::new(&program);
        let slots = slots_of(&interp, "probe::f");
        assert!(slots[1].is_some(), "the tuple local gets a slot");
        let s_val = |n: u128| Value::Enum {
            variant: 0,
            fields: vec![Value::Uint(n), Value::Bytes(vec![1, 2])],
        };
        let frames = vec![probe_frame(&interp, 
            "probe::f",
            vec![
                Value::Unit,
                Value::Tuple(vec![s_val(7), s_val(10), s_val(4)]),
            ],
        )];
        interp.register_frame_base(&[], 7, "probe::f");
        let p0 = place_price(&interp, &frames, 1, vec![RefProj::Field(0)], None)
            .expect("field 0 price");
        let p1 = place_price(&interp, &frames, 1, vec![RefProj::Field(1)], None)
            .expect("field 1 price");
        let p2 = place_price(&interp, &frames, 1, vec![RefProj::Field(2)], None)
            .expect("field 2 price");
        assert_eq!(p1 - p0, 8);
        assert_eq!(p2 - p1, 8);
    }

    /// A `Vec` local takes no slot from the recorded
    /// sizes, even when conversion recorded one while the
    /// generic arguments were at hand: the bare `Vec` name
    /// denotes both recorded instances, so the type walk
    /// cannot size it, and the recorded fallback must not
    /// re-denominate the local's root — the spelling the
    /// vector's data pointers carry — as stack storage.
    /// (The guest shape is two vectors of different
    /// element types in one body, as in
    /// `run_mode_sort_ub_check_zero_size_paths`: slotting
    /// both roots priced a ten-element copy between the
    /// two buffers as a 32-byte-apart stack range and
    /// tripped the copy precondition.)
    #[test]
    fn recorded_sizes_do_not_slot_vec_locals() {
        let mut program = Program::new();
        program
            .adt_layouts
            .insert("std::vec::Vec<i32>".to_string(), (24, 8));
        program
            .adt_layouts
            .insert("std::vec::Vec<()>".to_string(), (24, 8));
        let mut body = Body::new(
            "probe::f",
            0,
            vec![
                Ty::Unit,
                Ty::Adt("std::vec::Vec".to_string()),
                Ty::Adt("std::vec::Vec".to_string()),
            ],
            vec![],
        );
        body.local_sizes = vec![None, Some(24), Some(24)];
        program.add_function(body);
        let interp = Interpreter::new(&program);
        let slots = slots_of(&interp, "probe::f");
        assert_eq!(slots[1], None, "a Vec local takes no recorded slot");
        assert_eq!(slots[2], None, "a Vec local takes no recorded slot");
    }

    /// A program with two `Vec<i32>` locals in one body,
    /// for the buffer-pricing tests: the `Vec` instance's
    /// layout is on record, so the root type denominates.
    fn vec_probe_program() -> Program {
        let mut program = Program::new();
        program
            .adt_layouts
            .insert("std::vec::Vec<i32>".to_string(), (24, 8));
        let block = BasicBlockData::new(vec![], TerminatorKind::Return);
        program.add_function(Body::new(
            "probe::f",
            0,
            vec![
                Ty::Unit,
                Ty::Adt("std::vec::Vec".to_string()),
                Ty::Adt("std::vec::Vec".to_string()),
            ],
            vec![block],
        ));
        program
    }

    fn sparse_vec(len: u128, cap: u128) -> Value {
        Value::SparseVec {
            elems: vec![Value::Int(0); len as usize],
            len,
            cap,
        }
    }

    /// Element positions in a `Vec` value held in a local
    /// price from the buffer's own base in the buffer
    /// region: exact element steps within the buffer, and
    /// two buffers' capacity ranges are disjoint, however
    /// close the holding locals' slots sit. The `Vec`
    /// value's own root still prices as the local's storage.
    #[test]
    fn vec_buffer_positions_price_from_their_own_base() {
        let program = vec_probe_program();
        let interp = Interpreter::new(&program);
        interp.register_frame_base(&[], 7, "probe::f");
        let frames = vec![probe_frame(&interp, 
            "probe::f",
            vec![Value::Unit, sparse_vec(4, 4), sparse_vec(4, 8)],
        )];
        let a0 = place_price(&interp, &frames, 1, vec![RefProj::Index(0)], None)
            .expect("a0");
        let a3 = place_price(&interp, &frames, 1, vec![RefProj::Index(3)], None)
            .expect("a3");
        let b0 = place_price(&interp, &frames, 2, vec![RefProj::Index(0)], None)
            .expect("b0");
        assert_eq!(
            interp
                .memory
                .borrow()
                .classify(a0 as u64)
                .map(|r| r.kind),
            Some(crate::interp::guestmem::RegionKind::Heap),
            "buffer positions address in the heap region"
        );
        assert_eq!(a3 - a0, 12, "element steps are exact within a buffer");
        assert!(
            b0 >= a0 + 16 || a0 >= b0 + 32,
            "distinct buffers' capacity ranges are disjoint"
        );
        // The same buffer reached through a subslice step
        // prices from the same base.
        let a_sub = place_price(
            &interp,
            &frames,
            1,
            vec![RefProj::Subslice { offset: 0, len: 4 }],
            None,
        )
        .expect("a subslice base");
        assert_eq!(a_sub, a0, "subslice and index forms share the buffer base");
        // The Vec value itself (no element step) still
        // prices as the local's storage, in the stack region.
        let root = place_price(&interp, &frames, 1, vec![], None).expect("root");
        assert_eq!(
            interp
                .memory
                .borrow()
                .classify(root as u64)
                .map(|r| r.kind),
            Some(crate::interp::guestmem::RegionKind::Stack),
            "the Vec place itself keeps its stack slot address"
        );
    }

    /// A zero-capacity `Vec` has no buffer: every element
    /// position — not just the first — prices from the
    /// element type's dangling address, displaced by the
    /// position's offset, so the empty buffer has the one
    /// price domain.
    #[test]
    fn empty_vec_positions_price_at_the_dangling_address() {
        let program = vec_probe_program();
        let interp = Interpreter::new(&program);
        interp.register_frame_base(&[], 7, "probe::f");
        let frames = vec![probe_frame(&interp, 
            "probe::f",
            vec![Value::Unit, sparse_vec(0, 0), sparse_vec(0, 0)],
        )];
        let p0 = place_price(&interp, &frames, 1, vec![RefProj::Index(0)], None)
            .expect("p0");
        let p3 = place_price(&interp, &frames, 1, vec![RefProj::Index(3)], None)
            .expect("p3");
        assert_eq!(p0, 4, "an empty buffer's base is the element alignment");
        assert_eq!(p3, 4 + 12, "later positions displace from the same base");
    }

    /// The address of a place target in the probe frame.
    fn place_address(
        interp: &Interpreter,
        frames: &[Frame],
        local: usize,
        projection: Vec<RefProj>,
        leaf: Option<&Ty>,
    ) -> u64 {
        interp
            .pointer_address(
                frames,
                &Value::Ref(RefTarget::Place {
                    frame: 7,
                    local,
                    projection,
                }),
                leaf,
            )
            .expect("place address")
    }

    /// A trailing element step the walk denominates converts
    /// to the byte displacement it denotes, so the `Index`,
    /// `Subslice` then `Index(0)`, and plain byte-displacement
    /// spellings of one position share one address, and
    /// distinct positions stay distinct. (Distinct roots in
    /// this stub body are dead locals whose slots the layout
    /// may reuse, as a native frame reuses dead storage, so
    /// root distinctness is not asserted here.)
    #[test]
    fn address_trailing_element_step_converts() {
        let mut program = Program::new();
        let block = BasicBlockData::new(vec![], TerminatorKind::Return);
        program.add_function(Body::new(
            "probe::f",
            0,
            vec![
                Ty::Unit,
                Ty::Array(Box::new(Ty::Uint(UintTy::U32)), 8),
                Ty::Array(Box::new(Ty::Uint(UintTy::U32)), 8),
            ],
            vec![block],
        ));
        let interp = Interpreter::new(&program);
        let elems = (0..8).map(|_| Value::Uint(0)).collect::<Vec<_>>();
        let frames = vec![probe_frame(&interp, 
            "probe::f",
            vec![
                Value::Unit,
                Value::Tuple(elems.clone()),
                Value::Tuple(elems),
            ],
        )];
        interp.register_frame_base(&frames, 7, "probe::f");
        let by_index = place_address(
            &interp,
            &frames,
            1,
            vec![RefProj::Index(2)],
            None,
        );
        let by_subslice = place_address(
            &interp,
            &frames,
            1,
            vec![
                RefProj::Subslice { offset: 2, len: 3 },
                RefProj::Index(0),
            ],
            None,
        );
        let by_byte_offset = place_address(
            &interp,
            &frames,
            1,
            vec![RefProj::ByteOffset(8)],
            None,
        );
        assert_eq!(
            by_index, by_subslice,
            "subslice+index spells the index position"
        );
        assert_eq!(
            by_index, by_byte_offset,
            "byte displacement spells the index position"
        );
        let root = place_address(&interp, &frames, 1, vec![], None);
        assert_eq!(by_index, root + 8, "the offset is index x element size");
        let other_pos = place_address(
            &interp,
            &frames,
            1,
            vec![RefProj::Index(3)],
            None,
        );
        assert_eq!(
            other_pos,
            by_index + 4,
            "distinct positions keep distinct addresses"
        );
        let other_root = place_address(
            &interp,
            &frames,
            2,
            vec![RefProj::Index(2)],
            None,
        );
        let root2 = place_address(&interp, &frames, 2, vec![], None);
        assert_eq!(other_root, root2 + 8);
    }

    /// The recorded root element size denominates the root
    /// step in the address walk where the root type cannot
    /// (a bare ADT name denoting several recorded instances);
    /// without the record the walk cannot denominate the
    /// step and no structural address is derivable for the
    /// position.
    #[test]
    fn address_root_step_uses_the_recorded_elem_size() {
        let mut program = Program::new();
        program
            .adt_layouts
            .insert("probe::Seq<i32>".to_string(), (12, 4));
        program
            .adt_layouts
            .insert("probe::Seq<u8>".to_string(), (3, 1));
        let block = BasicBlockData::new(vec![], TerminatorKind::Return);
        let mut body = Body::new(
            "probe::f",
            0,
            vec![
                Ty::Unit,
                Ty::Adt("probe::Seq".to_string()),
                Ty::Adt("probe::Seq".to_string()),
            ],
            vec![block],
        );
        body.local_elem_sizes = vec![None, Some(4), None];
        // The bare ADT name's size is likewise unrecoverable
        // from the type (several recorded instances), so
        // conversion's recorded local sizes give the locals
        // their slots, as they do in a converted body.
        body.local_sizes = vec![None, Some(12), Some(12)];
        program.add_function(body);
        let interp = Interpreter::new(&program);
        let frames = vec![probe_frame(&interp, 
            "probe::f",
            vec![Value::Unit, Value::Tuple(vec![]), Value::Tuple(vec![])],
        )];
        interp.register_frame_base(&frames, 7, "probe::f");
        let recorded = place_address(
            &interp,
            &frames,
            1,
            vec![RefProj::Index(3)],
            None,
        );
        let root1 = place_address(&interp, &frames, 1, vec![], None);
        assert_eq!(
            recorded,
            root1 + 12,
            "the recorded size denominates the root step"
        );
        // Without the record the walk cannot denominate the
        // step, so no structural address is derivable for the
        // position (the target itself still resolves for
        // derefs). `pointer_address` still answers — the
        // guest's address-observing machinery is defined for
        // every pointer — with the reference's interned
        // identity: stable for the target, and distinct from
        // every structurally priced position.
        let unrecorded = RefTarget::Place {
            frame: 7,
            local: 2,
            projection: vec![RefProj::Index(3)],
        };
        assert_eq!(interp.target_address(&frames, &unrecorded, None), None);
        let interned = interp
            .pointer_address(&frames, &Value::Ref(unrecorded.clone()), None)
            .expect("interned identity");
        assert_eq!(
            interp
                .pointer_address(&frames, &Value::Ref(unrecorded), None)
                .expect("interned identity"),
            interned,
            "the interned identity is stable for the target"
        );
        assert_ne!(interned, recorded);
        assert_ne!(interned, root1);
        let root2 = place_address(&interp, &frames, 2, vec![], None);
        assert_ne!(root2, 0);
    }

    /// An element step in the middle of a projection prices
    /// by the same walk as a trailing one: the address is the
    /// root's address plus the walk's displacement, whichever
    /// position the step sits at.
    #[test]
    fn address_mid_projection_step_prices_by_the_walk() {
        let mut program = Program::new();
        let block = BasicBlockData::new(vec![], TerminatorKind::Return);
        program.add_function(Body::new(
            "probe::f",
            0,
            vec![
                Ty::Unit,
                Ty::Array(
                    Box::new(Ty::Tuple(vec![Ty::Uint(UintTy::U32)])),
                    4,
                ),
                Ty::Tuple(vec![Ty::Array(
                    Box::new(Ty::Uint(UintTy::U32)),
                    4,
                )]),
            ],
            vec![block],
        ));
        let interp = Interpreter::new(&program);
        let frames = vec![probe_frame(&interp, 
            "probe::f",
            vec![Value::Unit, Value::Tuple(vec![]), Value::Tuple(vec![])],
        )];
        interp.register_frame_base(&frames, 7, "probe::f");
        let mid = place_address(
            &interp,
            &frames,
            1,
            vec![RefProj::Index(1), RefProj::Field(0)],
            None,
        );
        let root1 = place_address(&interp, &frames, 1, vec![], None);
        assert_eq!(mid, root1 + 4);
        let trailing = place_address(
            &interp,
            &frames,
            2,
            vec![RefProj::Field(0), RefProj::Index(2)],
            None,
        );
        let trailing_bytes = place_address(
            &interp,
            &frames,
            2,
            vec![RefProj::Field(0), RefProj::ByteOffset(8)],
            None,
        );
        assert_eq!(trailing, trailing_bytes);
        let root2 = place_address(&interp, &frames, 2, vec![], None);
        assert_eq!(trailing, root2 + 8);
    }

    /// The backward walk (allocation and value roots, whose
    /// root type is not recorded) converts its trailing
    /// element step from the leaf's element size, drops a
    /// zero-sized one as before, and prices no structural
    /// address for a step the leaf cannot denominate (the
    /// target itself still resolves for derefs, and
    /// `pointer_address` answers with the interned identity).
    #[test]
    fn address_bwd_trailing_step_converts_from_the_leaf() {
        let program = Program::new();
        let interp = Interpreter::new(&program);
        let id = interp.alloc_insert(Value::Tuple(vec![]));
        let addr_of = |projection: Vec<RefProj>, leaf: Option<&Ty>| {
            interp
                .pointer_address(
                    &[],
                    &Value::Ref(RefTarget::Alloc { id, projection }),
                    leaf,
                )
                .expect("alloc address")
        };
        let base = addr_of(vec![], None);
        let elem = Ty::Uint(UintTy::U32);
        let by_index = addr_of(vec![RefProj::Index(2)], Some(&elem));
        let by_bytes = addr_of(vec![RefProj::ByteOffset(8)], Some(&elem));
        assert_eq!(by_index, by_bytes);
        assert_eq!(by_index, base + 8);
        // A zero-sized leaf drops the step to the base, as
        // before the conversion existed.
        let zero = addr_of(
            vec![RefProj::Index(5)],
            Some(&Ty::Array(Box::new(Ty::Unit), 0)),
        );
        assert_eq!(zero, base, "the position merges into the base address");
        // A leaf that denominates nothing derives no
        // structural address: the walk cannot price the step
        // (the target itself still resolves for derefs).
        // `pointer_address` still answers with the
        // reference's interned identity, as it does for
        // every target the walk cannot denominate.
        let undenominated = RefTarget::Alloc {
            id,
            projection: vec![RefProj::Index(2)],
        };
        assert_eq!(
            interp.target_address(
                &[],
                &undenominated,
                Some(&Ty::Adt("probe::Unrecorded".to_string())),
            ),
            None
        );
        let interned = interp
            .pointer_address(
                &[],
                &Value::Ref(undenominated),
                Some(&Ty::Adt("probe::Unrecorded".to_string())),
            )
            .expect("interned identity");
        assert_ne!(interned, base);
        assert_ne!(interned, by_index);
    }
}


impl<'a> Interpreter<'a> {
    /// Assign the load-time addresses of the address model
    /// (migration increment M1-2): every function's code slot
    /// in the code range, every vtable identity's word block
    /// in the const region, and every static storage's extent
    /// in the statics region. Called once from
    /// `Interpreter::with_config`, so an address is stable
    /// from the run's first step; heap allocations, `Vec`
    /// buffers and interned constants carve theirs on first
    /// demand (see [`Self::alloc_address`],
    /// [`Self::buffer_address`], [`Self::intern_value_address`]).
    pub(crate) fn init_address_space(&self) {
        // Code slots: one per body, in name order, so the
        // assignment is deterministic for a given program.
        // The slot stride leaves room for a function's code
        // image below the next function's slot (see
        // `fn_code_deref` in `interp/memory.rs`). A converted
        // program carries the converter's own table (over the
        // source program's instance names, so values the
        // converter synthesised agree); a hand-built program
        // gets the same table over its own function names.
        {
            let table = if self.program().fn_addrs.is_empty() {
                let names: Vec<String> =
                    self.program().functions.keys().cloned().collect();
                crate::interp::values::code_address_table(&names)
            } else {
                self.program().fn_addrs.clone()
            };
            let mut addrs = self.fn_addrs.borrow_mut();
            let mut by_addr = self.fn_by_addr.borrow_mut();
            for (name, addr) in table {
                addrs.insert(name.clone(), addr);
                by_addr.insert(addr, name);
            }
        }
        // Vtable identities: a word block per identity in
        // the const region, with its identity record in the
        // address-keyed side table.
        let mut ids: Vec<u64> =
            self.program().vtable_identities.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            self.vtable_address_for(id);
        }
        // Statics: every storage the program's tables name.
        let mut statics: Vec<String> =
            self.program().static_seeds.keys().cloned().collect();
        for name in self.program().static_tys.keys() {
            if !self.program().static_seeds.contains_key(name) {
                statics.push(name.clone());
            }
        }
        for name in &statics {
            self.static_address(name);
        }
    }

    /// The const-region address of a bare value root (see
    /// [`Self::pointer_address`]): the value is interned by
    /// its rendered form, so equal contents share one address
    /// — as pooled constants do natively — and distinct
    /// contents never share one. The value itself is kept in
    /// `const_values` for resolution, and a string's or byte
    /// string's bytes are written into the region at intern
    /// time, so the address denotes readable storage from the
    /// moment it exists.
    /// The alignment an address demand denominated by
    /// `leaf_ty` requires of the carve it lands in: the
    /// leaf type's own alignment, floored at the model's
    /// standing 16 (see `intern_value_address`).
    fn demand_align(&self, leaf_ty: Option<&Ty>) -> u64 {
        leaf_ty.and_then(|t| self.ty_align(t)).unwrap_or(16).max(16)
    }

    pub(crate) fn intern_value_address(
        &self,
        value: &Value,
        min_align: u64,
    ) -> Option<u64> {
        // A type-erased constant block's address is the
        // address its interning carved (see
        // `intern_erased_block`): the block value and the
        // reference to its address are two spellings of one
        // allocation, and they price alike.
        if matches!(value, Value::ErasedBlock { .. }) {
            if let Some(a) = self
                .erased_value_addrs
                .borrow()
                .get(&format!("{value:?}"))
            {
                return Some(*a);
            }
        }
        let key = format!("{value:?}");
        // The carve must satisfy the strongest alignment any
        // position the address denotes can demand: a pointer
        // into the value's storage (to an over-aligned field
        // above all) reads its alignment off the address, so
        // a carve aligned only for the value's scalar leaves
        // hands the guest an address its own alignment check
        // rejects. A demand stronger than the standing
        // carve's re-carves the value at the stronger
        // alignment and moves the memo; the earlier carve
        // stays in `const_ranges`, so a pointer already
        // formed at it still resolves to this value.
        let want = min_align.max(16).min(1 << 20);
        if let Some(a) = self.const_addrs.borrow().get(&key) {
            let have = self
                .const_aligns
                .borrow()
                .get(&key)
                .copied()
                .unwrap_or(16);
            if have >= want {
                return Some(*a);
            }
        }
        let size: u64 = match value {
            Value::Str(text) => (text.len() as u64).max(1),
            Value::Bytes(bytes) => (bytes.len() as u64).max(1),
            _ => value_storage_size(value)
                .map(|n| n as u64)
                .unwrap_or(16)
                .max(1),
        };
        // A pointer value interned as an identity (a target
        // the structural walk cannot denominate, priced by
        // `pointer_address`'s fall-back) is carved with the
        // identity-slot extent the address model has always
        // used, 2^16 bytes: the guest measures spans from a
        // pointer (a copy's element size times its count, a
        // sort's element ranges), and densely packed
        // identities would put the next identity inside the
        // previous one's span, reading as overlapping ranges
        // to the copy preconditions. Data interns (strings,
        // byte strings, payloads) pack densely: their spans
        // are their own lengths.
        let carve = if matches!(
            value,
            Value::Ref(_) | Value::FatRef { .. } | Value::DynRef { .. }
        ) {
            size.max(1 << 16)
        } else {
            size
        };
        let addr = {
            let mut mem = self.memory.borrow_mut();
            mem.alloc_const(carve, want)
                .or_else(|| mem.alloc(carve, want))?
        };
        self.const_addrs
            .borrow_mut()
            .insert(key.clone(), addr);
        self.const_aligns.borrow_mut().insert(key.clone(), want);
        self.const_values
            .borrow_mut()
            .insert(key.clone(), value.clone());
        self.const_ranges
            .borrow_mut()
            .insert(addr, (key, carve));
        match value {
            Value::Str(text) => {
                let _ = self
                    .memory
                    .borrow_mut()
                    .write_bytes(addr, text.as_bytes());
            }
            Value::Bytes(bytes) => {
                let _ = self.memory.borrow_mut().write_bytes(addr, bytes);
            }
            _ => {}
        }
        Some(addr)
    }

    /// Intern a type-erased constant block
    /// (`Constant::ErasedAlloc`) into the const region: the
    /// block's byte image — its verbatim bytes with each
    /// provenance relocation patched to its target's address
    /// (a static's region address, another interned block, a
    /// function's code address, a vtable's address, an
    /// interned constant's address) — is written at a fresh
    /// const allocation, and the block's provenance record is
    /// kept in the address-keyed side table for the
    /// materialisation machinery. Interning is by content:
    /// two occurrences of one constant allocation share the
    /// address. This is the const encoder of design section
    /// 5 for constant allocations; `Rvalue::Materialize` and
    /// the block's other readers work from the address.
    pub(crate) fn intern_erased_block(
        &self,
        bytes: &[Option<u8>],
        relocs: &[(u32, crate::ir::Constant)],
    ) -> InterpResult<u64> {
        let key = format!("erased:{bytes:?}:{relocs:?}");
        if let Some(a) = self.erased_block_addrs.borrow().get(&key) {
            return Ok(*a);
        }
        // Evaluate the relocation values first: the side
        // table records them, and a nested block among them
        // interns itself (assigning its address) before this
        // block's image patches its word in.
        let mut values: Vec<(u32, Value)> = Vec::with_capacity(relocs.len());
        for (off, target) in relocs {
            values.push((*off, self.eval_constant(target)?));
        }
        let mut image: Vec<u8> = bytes.iter().map(|b| b.unwrap_or(0)).collect();
        for (off, target) in relocs {
            let word = self.erased_reloc_word(target)?;
            let start = *off as usize;
            if start + 8 <= image.len() {
                image[start..start + 8].copy_from_slice(&word.to_le_bytes());
            }
        }
        let size = (image.len() as u64).max(1);
        // The block is the storage of the allocation it
        // encodes, so its base must satisfy that
        // allocation's alignment. No field's alignment can
        // exceed it: a sized type's alignment never exceeds
        // its size rounded up to a power of two. The carve
        // takes that bound, floored at 8 (the word size
        // every relocation assumes).
        let align = size.next_power_of_two().clamp(8, 1 << 16);
        let addr = {
            let mut mem = self.memory.borrow_mut();
            mem.alloc_const(size, align)
                .or_else(|| mem.alloc(size, align))
                .ok_or_else(|| InterpError::UnsupportedRvalue {
                    kind: "guest address space exhausted for a constant block"
                        .to_string(),
                })?
        };
        if !image.is_empty() {
            self.memory.borrow_mut().write_bytes(addr, &image)?;
        }
        self.erased_block_addrs
            .borrow_mut()
            .insert(key.clone(), addr);
        self.const_blocks
            .borrow_mut()
            .insert(addr, (bytes.to_vec(), values.clone()));
        self.const_ranges
            .borrow_mut()
            .insert(addr, (key.clone(), size));
        let block_value = Value::ErasedBlock {
            bytes: bytes.to_vec(),
            relocs: values,
        };
        self.erased_value_addrs
            .borrow_mut()
            .insert(format!("{block_value:?}"), addr);
        self.const_values.borrow_mut().insert(key, block_value);
        Ok(addr)
    }

    /// The address a constant block's relocation target
    /// denotes: the word the block's image carries at the
    /// relocation.
    fn erased_reloc_word(&self, target: &crate::ir::Constant) -> InterpResult<u64> {
        use crate::ir::Constant;
        match target {
            Constant::ErasedAlloc { bytes, relocs } => {
                self.intern_erased_block(bytes, relocs)
            }
            Constant::FnDef(name) => Ok(self.fn_address(name)),
            Constant::VTablePtr(id) => Ok(self.vtable_address_for(*id)),
            Constant::StaticRef { name, .. } => Ok(self.static_address(name)),
            Constant::IntPtr(addr) => Ok(*addr),
            Constant::NullPtr => Ok(0),
            _ => {
                let evaluated = self.eval_constant(target)?;
                self.pointer_address(&[], &evaluated, None).ok_or_else(|| {
                    InterpError::UnsupportedRvalue {
                        kind: "constant block relocation target has no address"
                            .to_string(),
                    }
                })
            }
        }
    }

    /// The recorded image and provenance of an interned
    /// constant block at `addr`, when the address is one.
    pub(crate) fn const_block_image(
        &self,
        addr: u64,
    ) -> Option<(Vec<Option<u8>>, Vec<(u32, Value)>)> {
        self.const_blocks.borrow().get(&addr).cloned()
    }

    /// Whether an address denotes storage in the guest
    /// address space: a live heap allocation, a static, an
    /// interned constant, a live frame's extent, a vtable
    /// block, or a function's code slot. The byte-model
    /// replacement for the address-owner registry's existence
    /// checks: an address with storage resolves through the
    /// region it belongs to; an address with none is a raw
    /// number the guest formed.
    pub(crate) fn address_has_storage(&self, addr: u64) -> bool {
        if addr == 0 {
            return false;
        }
        {
            let ranges = self.heap_ranges.borrow();
            if let Some((base, (_, size, _))) = ranges.range(..=addr).next_back() {
                if addr < base + size {
                    return true;
                }
            }
        }
        if self
            .static_ranges
            .borrow()
            .range(..=addr)
            .next_back()
            .is_some_and(|(base, (_, size))| addr < base + size)
        {
            return true;
        }
        if self
            .const_ranges
            .borrow()
            .range(..=addr)
            .next_back()
            .is_some_and(|(base, (_, size))| addr < base + size)
        {
            return true;
        }
        if self
            .stack_ranges
            .borrow()
            .range(..=addr)
            .next_back()
            .is_some_and(|(base, (_, extent))| addr < base + extent)
        {
            return true;
        }
        if self.vtable_ids.borrow().contains_key(&addr) {
            return true;
        }
        self.fn_by_addr
            .borrow()
            .range(..=addr)
            .next_back()
            .is_some_and(|(base, _)| addr < base + 0x1_0000)
    }
}


impl<'a> Interpreter<'a> {
    /// The storage a raw address denotes, resolved against
    /// the address model's range tables (migration increment
    /// M1-2): a live heap allocation, a live frame's slot
    /// extent, a static, or an interned constant. `None` for
    /// an address no storage owns: a raw number the guest
    /// formed, a code address (the code deref is
    /// `fn_code_deref`'s domain), a vtable's address, or an
    /// address in a frame whose base was evicted. This is
    /// the resolution a dereference of an address-only
    /// pointer performs; derefs of pointers that still carry
    /// their target resolve through the target as before.
    pub(crate) fn resolve_address(
        &self,
        frames: &[Frame],
        addr: u64,
    ) -> Option<Resolved> {
        // Heap: the allocation whose range contains the
        // address; a displacement inside it is a byte offset
        // from its base.
        {
            let ranges = self.heap_ranges.borrow();
            if let Some((base, (id, size, _))) =
                ranges.range(..=addr).next_back()
            {
                let (base, id, size) = (*base, *id, *size);
                drop(ranges);
                if addr < base + size || addr == base {
                    let off = addr - base;
                    let projection = if off > 0 {
                        vec![RefProj::ByteOffset(off as i128)]
                    } else {
                        Vec::new()
                    };
                    return Some(Resolved::Alloc {
                        id,
                        projection,
                    });
                }
            }
        }
        // Stack: the frame whose extent contains the
        // address; the position resolves to the local whose
        // slot holds it.
        {
            let ranges = self.stack_ranges.borrow();
            if let Some((base, (frame_id, extent))) =
                ranges.range(..=addr).next_back()
            {
                let (base, frame_id, extent) = (*base, *frame_id, *extent);
                drop(ranges);
                if addr < base + extent {
                    if let Some(resolved) = self.resolve_stack_address(
                        frames,
                        frame_id,
                        addr - base,
                    ) {
                        return Some(resolved);
                    }
                }
            }
        }
        // Statics.
        {
            let ranges = self.static_ranges.borrow();
            if let Some((base, (name, size))) =
                ranges.range(..=addr).next_back()
            {
                let (base, name, size) = (*base, name.clone(), *size);
                drop(ranges);
                if addr < base + size || addr == base {
                    let off = addr - base;
                    let projection = if off > 0 {
                        vec![RefProj::ByteOffset(off as i128)]
                    } else {
                        Vec::new()
                    };
                    return Some(Resolved::Static {
                        name,
                        projection,
                    });
                }
            }
        }
        // Interned constants.
        {
            let ranges = self.const_ranges.borrow();
            if let Some((base, (key, size))) =
                ranges.range(..=addr).next_back()
            {
                let (base, key, size) = (*base, key.clone(), *size);
                drop(ranges);
                if addr < base + size || addr == base {
                    let value =
                        self.const_values.borrow().get(&key)?.clone();
                    let off = addr - base;
                    let projection = if off > 0 {
                        vec![RefProj::ByteOffset(off as i128)]
                    } else {
                        Vec::new()
                    };
                    return Some(Resolved::Value(value, projection));
                }
            }
        }
        // Foreign extents (real FFI, phase 3 increment
        // P3-4): a host-owned extent a real call
        // returned, registered at its host address; the
        // position resolves to the extent's allocation,
        // exactly as a heap allocation's does.
        if let Some((base, id, _size)) = self.foreign_extent_at(addr) {
            let off = addr - base;
            let projection = if off > 0 {
                vec![RefProj::ByteOffset(off as i128)]
            } else {
                Vec::new()
            };
            return Some(Resolved::Alloc {
                id,
                projection,
            });
        }
        None
    }

    /// The place a byte offset inside a live frame's extent
    /// denotes: the local whose slot holds the position. A
    /// slot several locals share in turn (the colouring's
    /// reuse) resolves to the one holding a value, when
    /// exactly one does; the position inside the slot is a
    /// byte offset from the local's root.
    fn resolve_stack_address(
        &self,
        frames: &[Frame],
        frame_id: u64,
        offset: u64,
    ) -> Option<Resolved> {
        let frame_pos = self.frame_pos(frames, frame_id).ok()?;
        let frame = frames.get(frame_pos)?;
        let layout = self.slot_layout(&frame.func)?;
        let mut best: Option<u64> = None;
        for slot in layout.slots.iter().flatten() {
            if *slot <= offset && best.is_none_or(|b| *slot > b) {
                best = Some(*slot);
            }
        }
        let slot = best?;
        let sharing: Vec<usize> = layout
            .slots
            .iter()
            .enumerate()
            .filter(|(_, s)| **s == Some(slot))
            .map(|(l, _)| l)
            .collect();
        let live: Vec<usize> = sharing
            .iter()
            .copied()
            .filter(|l| self.local_holds_value(frame, *l))
            .collect();
        let chosen = if live.len() == 1 {
            live[0]
        } else {
            *sharing.first()?
        };
        let intra = offset - slot;
        let projection = if intra > 0 {
            vec![RefProj::ByteOffset(intra as i128)]
        } else {
            Vec::new()
        };
        Some(Resolved::Place {
            frame_pos,
            local: chosen,
            projection,
        })
    }
}


impl<'a> Interpreter<'a> {
    /// The allocation whose heap range contains `addr`, if
    /// any: the recovery a packed word naming an allocation
    /// by address + tag performs (the `io::Error` `Custom`
    /// payload's owner word, the modelled Win32 heap blocks).
    /// The entry leaves the table when the allocation is
    /// freed, so a hit always denotes a live allocation.
    pub(crate) fn heap_alloc_at(&self, addr: u64) -> Option<u64> {
        let hit = {
            let ranges = self.heap_ranges.borrow();
            ranges
                .range(..=addr)
                .next_back()
                .map(|(base, (id, size, _))| (*base, *id, *size))
        };
        match hit {
            Some((base, id, size)) if addr < base + size || addr == base => {
                Some(id)
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod mig1_m5_tests {
    use super::*;

    fn return_block() -> BasicBlockData {
        BasicBlockData::new(vec![], TerminatorKind::Return)
    }

    /// Function pointers are code addresses (M1-5 scope item
    /// 4): distinct instances own distinct slots in the code
    /// range, the side table resolves an address back to its
    /// instance, equality is address equality, and a function
    /// pointer formed at constant evaluation carries the same
    /// address the name resolves to.
    #[test]
    fn fn_pointer_values_are_code_addresses() {
        let mut program = Program::new();
        program.add_function(Body::new(
            "probe::f",
            0,
            vec![Ty::Unit],
            vec![return_block()],
        ));
        program.add_function(Body::new(
            "probe::g",
            0,
            vec![Ty::Unit],
            vec![return_block()],
        ));
        let interp = Interpreter::new(&program);
        interp.init_address_space();
        let f = interp.fn_address("probe::f");
        let g = interp.fn_address("probe::g");
        assert_ne!(f, g);
        assert!((CODE_BASE..CODE_BASE + CODE_LEN).contains(&f));
        assert!((CODE_BASE..CODE_BASE + CODE_LEN).contains(&g));
        assert_eq!(interp.fn_name_at(f).as_deref(), Some("probe::f"));
        assert_eq!(interp.fn_name_at(g).as_deref(), Some("probe::g"));
        // The pointer value's address is the code address
        // itself, and equality compares addresses.
        assert_eq!(
            interp.pointer_address(&[], &Value::FnPtr(f), None),
            Some(f)
        );
        assert_eq!(Value::FnPtr(f), Value::FnPtr(f));
        assert_ne!(Value::FnPtr(f), Value::FnPtr(g));
        // Constant evaluation mints the same address.
        let formed = interp
            .eval_constant(&Constant::FnDef("probe::g".to_string()))
            .expect("fndef constant evaluates");
        assert_eq!(formed, Value::FnPtr(g));
    }

    /// A `dyn` value's identity lives in the side table at its
    /// vtable address, and the vtable's words live in guest
    /// memory (M1-5 scope item 3): word 0 is the drop
    /// function's code address and the method words are the
    /// method instances' code addresses.
    #[test]
    fn vtable_words_and_identity_live_at_the_vtable_address() {
        let program = Program::new();
        let interp = Interpreter::new(&program);
        interp.init_address_space();
        let template = VtableTemplate {
            concrete: "probe::C".to_string(),
            traits: vec!["probe::T".to_string()],
            glue: Some(DropGlue {
                root: DropPlan::CallDtor {
                    func: "probe::dtor".to_string(),
                },
                adts: Vec::new(),
            }),
            type_id: None,
            vtable_methods: vec!["probe::m".to_string()],
        };
        let value = interp.dyn_ref_with(Value::Unit, template);
        let Value::DynRef { vtable, .. } = value else {
            panic!("expected a dyn value, got {value:?}");
        };
        assert_ne!(vtable, 0);
        // The identity resolves through the side table.
        let resolved = interp.dyn_template(&value).expect("side-table record");
        assert_eq!(resolved.concrete, "probe::C");
        assert_eq!(resolved.traits, vec!["probe::T".to_string()]);
        // The words are bytes in guest memory at the address.
        let mut buf = [0u8; 32];
        interp
            .memory
            .borrow()
            .read_bytes(vtable, &mut buf)
            .expect("vtable bytes are readable storage");
        let word = |i: usize| {
            u64::from_le_bytes(buf[i * 8..i * 8 + 8].try_into().expect("word"))
        };
        assert_eq!(word(0), interp.fn_address("probe::dtor"));
        assert_eq!(word(3), interp.fn_address("probe::m"));
        // The same (concrete, traits) pair shares the address;
        // a different pair gets its own.
        let again = interp.dyn_ref_with(
            Value::Unit,
            VtableTemplate {
                concrete: "probe::C".to_string(),
                traits: vec!["probe::T".to_string()],
                glue: None,
                type_id: None,
                vtable_methods: Vec::new(),
            },
        );
        let Value::DynRef { vtable: again_addr, .. } = again else {
            panic!("expected a dyn value");
        };
        assert_eq!(again_addr, vtable);
        let other = interp.dyn_ref_with(
            Value::Unit,
            VtableTemplate {
                concrete: "probe::C".to_string(),
                traits: vec!["probe::U".to_string()],
                glue: None,
                type_id: None,
                vtable_methods: Vec::new(),
            },
        );
        let Value::DynRef { vtable: other_addr, .. } = other else {
            panic!("expected a dyn value");
        };
        assert_ne!(other_addr, vtable);
    }

    /// Statics live in guest memory (M1-5 scope items 1-2):
    /// the seed's bytes are written into the statics region at
    /// load, reads decode from that memory, and a write lands
    /// in the same bytes a later read observes.
    #[test]
    fn statics_live_in_guest_memory() {
        let mut program = Program::new();
        program
            .static_tys
            .insert("S".to_string(), Ty::Uint(UintTy::U32));
        program
            .static_seeds
            .insert("S".to_string(), Constant::Uint(41));
        let interp = Interpreter::new(&program);
        interp.init_address_space();
        interp.init_statics();
        let addr = interp.static_address("S");
        assert_ne!(addr, 0);
        let read_u32 = |interp: &Interpreter| {
            let mut buf = [0u8; 4];
            interp
                .memory
                .borrow()
                .read_bytes(addr, &mut buf)
                .expect("static bytes are readable storage");
            u32::from_le_bytes(buf)
        };
        assert_eq!(read_u32(&interp), 41);
        assert_eq!(interp.static_value("S").expect("static reads"), Value::Uint(41));
        interp.store_static_value("S", Value::Uint(42));
        assert_eq!(read_u32(&interp), 42);
        assert_eq!(interp.static_value("S").expect("static reads"), Value::Uint(42));
    }

    /// A type-erased constant block interns into the const
    /// region (M1-5 scope item 1): two evaluations of one
    /// block constant are the same address, and the block's
    /// bytes are the memory at that address.
    #[test]
    fn erased_constant_blocks_intern_to_one_address() {
        let program = Program::new();
        let interp = Interpreter::new(&program);
        interp.init_address_space();
        let block = Constant::ErasedAlloc {
            bytes: vec![Some(1), Some(2), None, Some(4)],
            relocs: Vec::new(),
        };
        let a = interp.eval_constant(&block).expect("block evaluates");
        let b = interp.eval_constant(&block).expect("block evaluates");
        assert_eq!(a, b);
        let Value::Ref(RefTarget::Address(addr)) = a else {
            panic!("expected an address reference, got {a:?}");
        };
        let mut buf = [0u8; 4];
        interp
            .memory
            .borrow()
            .read_bytes(addr, &mut buf)
            .expect("block bytes are readable storage");
        assert_eq!(buf, [1, 2, 0, 4]);
    }
}
