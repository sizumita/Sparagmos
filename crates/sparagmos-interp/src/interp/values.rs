//! Value shape helpers and typed normalization.

use super::*;
use crate::error::{InterpError, InterpResult};

use crate::value::{RefProj, RefTarget, Value};

/// The channel id carried by an mpsc handle value, if the value
/// has the handle shape (a one-field aggregate holding the id).
/// Whether a value is a scalar: a boolean, an integer or a
/// float. A scalar never holds a handle's count, so a scalar
/// found where a handle's drop glue runs is a builtin-modelled
/// stand-in for the handle -- the thread model's `Thread` value
/// is an id, although the declared type's field is an `Arc` --
/// and its release is not count-based. Drop glue built from a
/// declared type (the shape-table fallback for a variant no
/// projection evidences) can name a handle at such a position;
/// the model's scalar there has nothing to release.
pub(crate) fn is_scalar_value(value: &Value) -> bool {
    matches!(
        value,
        Value::Bool(_)
            | Value::Int(_)
            | Value::Uint(_)
            | Value::Float(_)
            | Value::Float128(_)
    )
}

/// The allocation a `Box` value points at, if the value has the
/// shape the construction builtins produce (see
/// [`Interpreter::new_box`]): the allocation id and the
/// projection the box's pointer itself carries (empty for a
/// freshly built box; a pointer extracted from a box and stored
/// on can carry one). Only a box's own field 0 is ever an
/// allocation pointer in this model, so this shape test is
/// exact: a one-field aggregate whose field is an allocation
/// reference is a built box, and projecting its field 0 denotes
/// the pointee, not the pointer slot.
/// The `mem::Alignment` value for a byte alignment, in the
/// shape the conversion produces for a `usize` -> `Alignment`
/// transmute: the variant whose discriminant is the alignment
/// (the variants are the powers of two in order), wrapped as
/// the struct's single field. An alignment with no variant
/// (not a power of two, or beyond the enum's range) keeps the
/// plain integer shape.
pub(crate) fn alignment_value(align: u128) -> Value {
    if align >= 1 && align.is_power_of_two() {
        let exponent = align.trailing_zeros();
        if exponent <= 26 {
            return Value::Enum {
                variant: 0,
                fields: vec![Value::Enum {
                    variant: exponent,
                    fields: Vec::new(),
                }],
            };
        }
    }
    Value::Uint(align)
}

/// The pointer a chain of one-field pointer wrappers holds:
/// the innermost field of a chain of single-field aggregates
/// (`NonNull` inside `Unique`, a `Box` inside its owner
/// wrapper), when that field is a pointer value. `None` when
/// the chain ends in anything else.
pub(crate) fn ptr_wrapper_pointer(value: &Value) -> Option<Value> {
    let mut cur = value;
    loop {
        match cur {
            Value::Enum { fields, .. } if fields.len() == 1 => match &fields[0] {
                p @ (Value::Ref(_)
                | Value::FatRef { .. }
                | Value::DynRef { .. }) => return Some(p.clone()),
                inner @ Value::Enum { .. } => cur = inner,
                _ => return None,
            },
            _ => return None,
        }
    }
}

/// The pointer at the bottom of a pointer-wrapper chain whose
/// layers may carry sibling fields (a `Box` over its allocator
/// field, a `Unique` over its `PhantomData` marker): field 0 of
/// each aggregate layer is the next layer down, and the chain
/// bottoms out at the stored pointer value. `None` when the
/// descent ends in anything else — a value stored directly in a
/// field (a builtin-built box's pointee) is not a wrapper chain,
/// and only a descent that verifiably ends at a pointer proves
/// the chain.
/// The one pointer leaf an aggregate value holds, when the
/// aggregate's remaining leaves are all zero-width (unit and
/// uninitialised leaves, and aggregates composed of them):
/// the payload of a niche-encoded enum over a pointer, whose
/// payload the value model stores as the tuple or wrapper the
/// source wrote (`Option<((), &T)>` holds its reference in a
/// tuple field beside the unit). A second pointer leaf, or a
/// leaf with bytes of its own beside the pointer, means the
/// aggregate is not a pointer payload and the search declines.
pub(crate) fn aggregate_payload_pointer(value: &Value) -> Option<Value> {
    fn collect(value: &Value, found: &mut Option<Value>) -> bool {
        match value {
            Value::Ref(_) | Value::FatRef { .. } | Value::DynRef { .. } => {
                if found.is_some() {
                    return false;
                }
                *found = Some(value.clone());
                true
            }
            Value::Unit | Value::Uninit => true,
            Value::Enum { fields, .. } => {
                fields.iter().all(|f| collect(f, found))
            }
            Value::Tuple(items) => items.iter().all(|f| collect(f, found)),
            _ => false,
        }
    }
    let mut found = None;
    if collect(value, &mut found) {
        found
    } else {
        None
    }
}

pub(crate) fn layered_wrapper_pointer(value: &Value) -> Option<Value> {
    let mut cur = value;
    loop {
        match cur {
            p @ (Value::Ref(_) | Value::FatRef { .. } | Value::DynRef { .. }) => {
                return Some(p.clone());
            }
            Value::Enum { fields, .. } if !fields.is_empty() => {
                cur = &fields[0];
            }
            _ => return None,
        }
    }
}

pub(crate) fn box_alloc_pointer(value: &Value) -> Option<(u64, Vec<RefProj>)> {
    match value {
        Value::Enum { fields, .. } if fields.len() == 1 => match &fields[0] {
            Value::Ref(RefTarget::Alloc { id, projection }) => {
                Some((*id, projection.clone()))
            }
            _ => None,
        },
        _ => None,
    }
}

/// The allocation pointer stored at the bottom of a
/// pointer-wrapper aggregate chain: the `Box` / `Unique` /
/// `NonNull` aggregates std code builds in MIR, where field 0
/// of each wrapper is the next wrapper down (the remaining
/// fields are the zero-sized phantom and allocator fields) and
/// the chain bottoms out at the stored pointer. A box value
/// built by the `Box::new` builtin is the degenerate chain: a
/// one-field aggregate holding the pointer directly.
pub(crate) fn wrapper_alloc_pointer(value: &Value) -> Option<(u64, Vec<RefProj>)> {
    let mut cur = value;
    loop {
        match cur {
            Value::Ref(RefTarget::Alloc { id, projection }) => {
                return Some((*id, projection.clone()));
            }
            Value::Enum { fields, .. } if !fields.is_empty() => {
                cur = &fields[0];
            }
            _ => return None,
        }
    }
}

/// The slice length an unsizing cast reads from a pointee
/// value: the element count of the pointee's own array tail. A
/// custom DST value (an ADT whose trailing field is the unsized
/// part) carries the tail's length, recursively; an empty array
/// aggregate is the unit value, of length zero; and a scalar
/// pointee counts as one element — the one-element array view
/// of an allocation a reinterpreted pointer denotes
/// (`Box::into_boxed_slice` reinterprets a `Box<T>` allocation
/// as a `[T; 1]`). Anything else has no slice length.
pub(crate) fn unsized_tail_len(pointee: &Value) -> Option<u128> {
    // A vector in its real aggregate form is a slice of its
    // recorded length over its buffer (a collected child
    // output past the aggregate limit takes that form; see
    // collected_bytes_value in the process builtins).
    if let Some((_, len)) = crate::builtins::vec_real_aggregate_parts(pointee) {
        return Some(len as u128);
    }
    match pointee {
        Value::Tuple(items) => Some(items.len() as u128),
        Value::Bytes(b) => Some(b.len() as u128),
        Value::Str(s) => Some(s.len() as u128),
        Value::FatRef { len, .. } => Some(*len),
        Value::Unit => Some(0),
        Value::Enum { fields, .. } => fields.last().and_then(unsized_tail_len),
        Value::Bool(_)
        | Value::Int(_)
        | Value::Uint(_)
        | Value::Float(_)
        | Value::Float128(_) => Some(1),
        _ => None,
    }
}

/// Whether a pointee's unsized length (see
/// [`unsized_tail_len`]) rests on the pointee's own array tail
/// rather than on the one-element view of a scalar: the
/// distinction the ADT field search in `unsize_to_slice` ranks
/// candidates by.
pub(crate) fn unsized_tail_is_array(pointee: &Value) -> bool {
    if crate::builtins::vec_real_aggregate_parts(pointee).is_some() {
        return true;
    }
    match pointee {
        Value::Tuple(_)
        | Value::Bytes(_)
        | Value::Str(_)
        | Value::FatRef { .. }
        | Value::Unit => true,
        Value::Enum { fields, .. } => {
            fields.last().is_some_and(unsized_tail_is_array)
        }
        _ => false,
    }
}

/// The count leaf of one reference count of an `RcInner` /
/// `ArcInner` aggregate: field `field` (0 = strong, 1 = weak) is
/// a `Cell<usize>` / `AtomicUsize` wrapper around an
/// `UnsafeCell<usize>` holding the count.
/// Whether `v` has the `RcInner` / `ArcInner` aggregate shape:
/// at least three fields whose first two are count cells (a
/// `usize` under any number of one-field wrappers).
pub(crate) fn rc_inner_shape(v: &Value) -> bool {
    fn count_cell(v: &Value) -> bool {
        let mut cur = v;
        loop {
            match cur {
                Value::Uint(_) => return true,
                Value::Enum { fields, .. } if fields.len() == 1 => {
                    cur = &fields[0];
                }
                _ => return false,
            }
        }
    }
    match v {
        Value::Enum { fields, .. } if fields.len() >= 3 => {
            count_cell(&fields[0]) && count_cell(&fields[1])
        }
        _ => false,
    }
}

/// The projection from an allocation's base value to the
/// `RcInner` / `ArcInner` aggregate it holds, if one is there:
/// the aggregate sits at the surface for a modelled handle,
/// in the first slot of a raw allocation block's tuple, or
/// behind first-field steps of a wrapper aggregate a guest
/// construction nested around it (the shape a handle built
/// through the raw allocation path -- `Box::new_in` inside
/// `UniqueArc::new_in`, converted by its real body -- has:
/// the block's first slot is an aggregate whose first field
/// is the inner). `None` when no inner shape is found.
pub(crate) fn rc_inner_prefix(value: &Value) -> Option<Vec<RefProj>> {
    fn go(v: &Value, prefix: &mut Vec<RefProj>, depth: usize) -> bool {
        if rc_inner_shape(v) {
            return true;
        }
        if depth >= 8 {
            return false;
        }
        match v {
            Value::Tuple(items) if !items.is_empty() => {
                prefix.push(RefProj::Index(0));
                if go(&items[0], prefix, depth + 1) {
                    true
                } else {
                    prefix.pop();
                    false
                }
            }
            Value::Enum { fields, .. } if !fields.is_empty() => {
                prefix.push(RefProj::Field(0));
                if go(&fields[0], prefix, depth + 1) {
                    true
                } else {
                    prefix.pop();
                    false
                }
            }
            _ => false,
        }
    }
    let mut prefix = Vec::new();
    go(value, &mut prefix, 0).then_some(prefix)
}

/// The `RcInner` / `ArcInner` aggregate an allocation's base
/// value holds (see [`rc_inner_prefix`]).
pub(crate) fn rc_inner_of(value: &Value) -> Option<&Value> {
    let prefix = rc_inner_prefix(value)?;
    let mut cur = value;
    for step in &prefix {
        cur = match (cur, step) {
            (Value::Tuple(items), RefProj::Index(i)) => &items[*i as usize],
            (Value::Enum { fields, .. }, RefProj::Field(i)) => &fields[*i as usize],
            _ => return None,
        };
    }
    Some(cur)
}

/// The mutable `RcInner` / `ArcInner` aggregate an
/// allocation's base value holds (see [`rc_inner_prefix`]).
pub(crate) fn rc_inner_of_mut(value: &mut Value) -> Option<&mut Value> {
    let prefix = rc_inner_prefix(value)?;
    let mut cur = value;
    for step in &prefix {
        cur = match (cur, step) {
            (Value::Tuple(items), RefProj::Index(i)) => &mut items[*i as usize],
            (Value::Enum { fields, .. }, RefProj::Field(i)) => {
                &mut fields[*i as usize]
            }
            _ => return None,
        };
    }
    Some(cur)
}

pub(crate) fn count_leaf(inner: &Value, field: usize) -> Option<u128> {
    // The inner aggregate may sit behind a raw allocation
    // block's slot / wrapper steps (see `rc_inner_prefix`).
    let inner = rc_inner_of(inner)?;
    let fields = match inner {
        Value::Enum { fields, .. } => fields,
        _ => return None,
    };
    // The count cell's wrappers: the modelled handles carry
    // two one-field layers (the atomic / cell struct and its
    // `UnsafeCell`), a guest-built inner carries as many as
    // its own aggregate construction nested -- descend through
    // every one-field wrapper to the count itself.
    let mut leaf = fields.get(field)?;
    loop {
        match leaf {
            Value::Uint(n) => return Some(*n),
            Value::Enum { fields, .. } if fields.len() == 1 => {
                leaf = &fields[0];
            }
            _ => return None,
        }
    }
}

/// The mutable count leaf of one reference count (see
/// [`count_leaf`]).
pub(crate) fn count_leaf_mut(inner: &mut Value, field: usize) -> Option<&mut u128> {
    // See `count_leaf`: the inner aggregate may sit behind a
    // raw allocation block's slot / wrapper steps.
    let inner = rc_inner_of_mut(inner)?;
    let fields = match inner {
        Value::Enum { fields, .. } => fields,
        _ => return None,
    };
    // Descend the count cell's one-field wrappers (see
    // `count_leaf`) to the count itself.
    let mut leaf = fields.get_mut(field)?;
    loop {
        match leaf {
            Value::Uint(n) => return Some(n),
            Value::Enum { fields, .. } if fields.len() == 1 => {
                leaf = &mut fields[0];
            }
            _ => return None,
        }
    }
}

/// Whether a stored value's tree contains any scalar content
/// (a number, a boolean, text, bytes or a pointer): such a
/// value belongs to a type of nonzero size. Used as a veto
/// when a comparing operand claims a place's positions are
/// zero-sized (see [`Interpreter::trailing_zero_ok`]): the
/// claim is only ever refused, never manufactured, by stored
/// content, so a scalar-free tree (units and aggregates of
/// units) leaves the claim untouched.
pub(crate) fn value_tree_has_scalar(value: &Value) -> bool {
    match value {
        Value::Bool(_)
        | Value::Int(_)
        | Value::Uint(_)
        | Value::Float(_)
        | Value::Float128(_)
        | Value::Str(_)
        | Value::Bytes(_)
        | Value::Ref(_)
        | Value::FatRef { .. }
        | Value::DynRef { .. }
        | Value::FmtCount(_)
        | Value::FmtArguments(_)
        | Value::Formatter(_)
        | Value::FmtBuilder(_)
        | Value::VaList(_)
        | Value::FnPtr(_)
        | Value::PanicPayload(_) => true,
        Value::Uninit | Value::Unit => false,
        Value::Tuple(items) => items.iter().any(value_tree_has_scalar),
        Value::Enum { fields, .. } => fields.iter().any(value_tree_has_scalar),
        Value::SparseVec { elems, .. } => elems.iter().any(value_tree_has_scalar),
        // A byte vector's stored bytes are scalar content;
        // its uninitialised tail (a length past the stored
        // bytes) holds nothing.
        Value::ByteVec { bytes, .. } => !bytes.is_empty(),
        Value::Repeated { elem, overrides, .. } => {
            value_tree_has_scalar(elem) || overrides.iter().any(|(_, v)| value_tree_has_scalar(v))
        }
        Value::FmtArg { target, .. } => value_tree_has_scalar(target),
        // An erased constant block is the verbatim storage of a
        // real allocation: its bytes are scalar content, and so
        // is anything its provenance relocations decoded to.
        Value::ErasedBlock { bytes, relocs } => {
            !bytes.is_empty() || relocs.iter().any(|(_, v)| value_tree_has_scalar(v))
        }
        // A union in its byte form holds scalar content
        // exactly where a write covered a byte; a span no
        // write covered holds nothing.
        Value::UnionBytes { bytes } => bytes.iter().any(|b| b.is_some()),
        Value::Closure { env, .. } => env.iter().any(value_tree_has_scalar),
        Value::Coroutine { fields, saved, .. } => {
            fields.iter().any(value_tree_has_scalar)
                || saved.iter().flatten().any(value_tree_has_scalar)
        }
    }
}

/// The field type of the ADT `name` when it is a
/// transparent integer newtype: exactly one variant with
/// exactly one field, whose recorded type is an integer.
/// `None` for every other ADT, and when the field table
/// does not record the ADT at all.
fn adt_integer_newtype_field(program: &Program, name: &str) -> Option<Ty> {
    let variants = super::project::adt_field_tys_of(program, name)?;
    if variants.len() != 1 {
        return None;
    }
    let fields = &variants[0];
    if fields.len() != 1 {
        return None;
    }
    match &fields[0] {
        Some(t @ (Ty::Uint(_) | Ty::Int(_))) => Some(t.clone()),
        _ => None,
    }
}

/// Whether the ADT `name` is one of std's transparent
/// pointer wrappers, `NonNull` or `Unique`: exactly one
/// variant with exactly one field, and the field not
/// recorded as a non-pointer type. The wrappers are
/// generic over their pointee, so the field table
/// records the field's type as the type parameter --
/// nothing at all; a recorded pointer type confirms
/// the shape, and only a recorded non-pointer type
/// disqualifies it.
fn adt_is_pointer_wrapper(program: &Program, name: &str) -> bool {
    if !matches!(
        name,
        "core::ptr::NonNull"
            | "std::ptr::NonNull"
            | "core::ptr::Unique"
            | "std::ptr::Unique"
            | "alloc::ptr::Unique"
    ) {
        return false;
    }
    let Some(variants) = super::project::adt_field_tys_of(program, name) else {
        return false;
    };
    if variants.len() != 1 {
        return false;
    }
    let fields = &variants[0];
    if fields.len() != 1 {
        return false;
    }
    !matches!(&fields[0], Some(t) if !matches!(t, Ty::Ref(_)))
}

/// The array form of a fat reference's base (see the
/// `normalize_for_ty` arm for a slice stored into an array
/// place): the element sequence the base holds, in the
/// aggregate form an array place stores -- a tuple base's
/// items, a byte base's bytes (the byte form an array of
/// bytes itself stores as), a sparse vector's declared
/// elements. A base that holds no element list of its own
/// (a reference into place storage above all) returns
/// `None`, and the store keeps its mismatch.
fn fat_ref_array_value(base: &Value, len: u128) -> Option<Value> {
    match base {
        Value::Tuple(items) if items.len() as u128 == len => {
            Some(Value::Tuple(items.clone()))
        }
        Value::Bytes(b) if b.len() as u128 == len => {
            Some(Value::Bytes(b.clone()))
        }
        Value::Str(text) if text.len() as u128 == len => {
            Some(Value::Bytes(text.as_bytes().to_vec()))
        }
        Value::SparseVec {
            elems,
            len: declared,
            ..
        } if *declared == len => {
            let len = usize::try_from(len).ok()?;
            elems.get(..len).map(|items| Value::Tuple(items.to_vec()))
        }
        Value::ByteVec {
            bytes,
            len: declared,
            ..
        } if *declared == len => {
            let len = usize::try_from(len).ok()?;
            bytes.get(..len).map(|items| Value::Bytes(items.to_vec()))
        }
        _ => None,
    }
}

impl<'a> Interpreter<'a> {
    /// Validate / wrap a value being stored into a typed direct local.
    pub(crate) fn normalize_for_ty(
        &self,
        mut value: Value,
        ty: Option<&Ty>,
    ) -> InterpResult<Value> {
        if value == Value::Uninit {
            // A `MaybeUninit` place holding the bare marker
            // denotes the uninitialized union value: the store
            // takes the union's canonical form (the field-0
            // payload skeleton holding the marker), so a
            // whole-place read or move of the place sees the
            // union value, while a read of the payload itself
            // still raises `UninitializedRead` at the union
            // field read -- the point of use.
            if matches!(ty, Some(t) if is_maybe_uninit_ty(t)) {
                return Ok(Value::Enum {
                    variant: 0,
                    fields: vec![Value::Uninit],
                });
            }
            // Storing the uninitialized marker itself is not a
            // type mismatch: MIR materialises uninitialised
            // locals with an assignment of the `Uninit` constant
            // (the storage a `MaybeUninit` or a union is filled
            // through a pointer afterwards), and moving a
            // not-yet-initialised local into another local
            // propagates the same marker. The place simply holds
            // no value yet; any later read of it still raises
            // `UninitializedRead`, so nothing is fabricated here.
            return Ok(value);
        }
        // A `MaybeUninit` place denotes the payload's own storage:
        // the union adds no representation of its own, and std's
        // byte-wise machinery reads and writes the payload through
        // the wrapper type while the storage is shared with the
        // payload-typed place (`ptr::swap_chunk` copies a chunk of
        // one element's storage into a `MaybeUninit<[u8; N]>`
        // local and back out into the other element). A read of
        // that storage yields the payload in storage form, so the
        // store accepts the value as it stands; wrapping it into
        // the field-0 form here would put a wrapper value where
        // the payload's own readers look.
        if matches!(
            ty,
            Some(Ty::Adt(name))
                if name.starts_with("std::mem::MaybeUninit")
                    || name.starts_with("core::mem::MaybeUninit")
        ) {
            return Ok(value);
        }
        // `core::ptr::Unaligned<T>` is a one-field `repr(C,
        // packed)` wrapper whose only field IS the value it
        // wraps: `ptr::read_unaligned` moves the pointee through
        // locals of this type, and a pointee read in this model
        // yields the field value itself (the allocation holds
        // the inner value; the wrapper has no address of its
        // own). Storing the bare value into an `Unaligned` place
        // therefore wraps it in the one-field aggregate, the
        // exact inverse of the wrapper-unwrap for scalar targets
        // below.
        if let Some(Ty::Adt(name)) = ty {
            if (name == "std::ptr::Unaligned" || name == "core::ptr::Unaligned")
                && !matches!(value, Value::Enum { .. })
            {
                return Ok(Value::Enum {
                    variant: 0,
                    fields: vec![value],
                });
            }
        }
        // A `UsizeNoHighBit` place (a `RawVecInner`'s capacity
        // slot): the type is a one-field wrapper around a
        // `usize`, and the capacity the resolver's buffer-chain
        // walk reports for a vector in its element-list form
        // is the bare count (see `resolve_place_mode`).
        // Storing the bare count into the wrapper place wraps
        // it in the one-field aggregate, the exact inverse of
        // the wrapper-unwrap for scalar targets below, as for
        // `Unaligned` above.
        if let Some(Ty::Adt(name)) = ty {
            if name == "core::num::niche_types::UsizeNoHighBit"
                && matches!(value, Value::Uint(_))
            {
                return Ok(Value::Enum {
                    variant: 0,
                    fields: vec![value],
                });
            }
        }
        // A scalar place whose value arrives as a one-field wrapper
        // aggregate: reading through a raw pointer into a transparent
        // wrapper (`UnsafeCell<T>`, the `AtomicUsize`-family structs,
        // any one-field struct) yields the wrapper's aggregate value,
        // because the pointer names the wrapper place itself and the
        // model has no separate address for the field. The wrapper's
        // only field IS the scalar at that address (the layout fact
        // the pointer arithmetic in the source relies on), so the
        // store unwraps it, recursively for nested wrappers.
        //
        // The unwrap is limited to unsigned-integer, boolean and
        // float targets whose innermost leaf is a value of the same
        // kind: those are the shapes the atomic/pointer-metadata
        // assignments actually produce. A signed-integer target does
        // not unwrap: a signed field's width lives only in its
        // declared type, so reading a wrapper aggregate as a signed
        // scalar of some other width is exactly the reinterpretation
        // a cast to an unrelated pointee type asks for, and the
        // model — which has no byte memory — keeps it an explicit
        // type mismatch instead of fabricating a value (the negative
        // case `wrapper_cast_to_an_unrelated_pointee_is_not_
        // reinterpreted` pins this).
        if matches!(
            ty,
            Some(Ty::Bool) | Some(Ty::Uint(_)) | Some(Ty::Float(_))
        ) {
            let mut inner = &value;
            while let Value::Enum {
                variant: 0,
                fields,
            } = inner
            {
                if fields.len() != 1 {
                    break;
                }
                inner = &fields[0];
            }
            let same_kind = matches!(
                (ty, inner),
                (Some(Ty::Uint(_)), Value::Uint(_))
                    | (Some(Ty::Bool), Value::Bool(_))
                    | (Some(Ty::Float(_)), Value::Float(_))
            );
            if same_kind && !matches!(inner, Value::Enum { .. }) {
                value = inner.clone();
            }
        }
        // An array place whose value arrives as a one-field
        // wrapper aggregate: reading a one-field struct over an
        // array (a `#[repr(simd)]` vector, above all) through a
        // pointer cast to the array type -- `Simd::into_array`
        // dereferences a `*const [T; N]` at the vector's own
        // address -- yields the wrapper's aggregate value,
        // because the pointer names the wrapper place itself.
        // The wrapper's only field IS the array at that address,
        // so the store unwraps it, recursively for nested
        // wrappers: the aggregate counterpart of the scalar
        // unwrap above. The field must be exactly the declared
        // array (a tuple of the declared length, or the byte
        // form of a `u8` array); any other field shape keeps
        // the type mismatch.
        if let Some(Ty::Array(elem, n)) = ty {
            let mut inner = &value;
            while let Value::Enum {
                variant: 0,
                fields,
            } = inner
            {
                if fields.len() != 1 {
                    break;
                }
                let field = &fields[0];
                let is_the_array = match field {
                    Value::Tuple(items) => items.len() as u64 == *n,
                    Value::Bytes(b) => {
                        **elem == Ty::Uint(UintTy::U8) && b.len() as u64 == *n
                    }
                    _ => false,
                };
                if is_the_array {
                    value = field.clone();
                    break;
                }
                inner = field;
            }
        }
        // A tuple place whose value arrives as a one-field
        // wrapper aggregate: a tuple's own value form is the
        // tuple itself, never an aggregate, so a one-field
        // aggregate around a tuple of the declared arity is a
        // transparent storage wrapper (the `MaybeUninit` /
        // `ManuallyDrop` payload slot) the value crossed on its
        // way through raw storage -- the storage a
        // `Box::new_in` writes through a `*mut MaybeUninit<T>`
        // and a pointee-typed read takes back out. The store
        // unwraps it: the aggregate counterpart of the scalar
        // and array unwraps above.
        if let Some(Ty::Tuple(elems)) = ty {
            let arity = elems.len();
            if let Value::Enum {
                variant: 0,
                fields,
            } = &value
            {
                if fields.len() == 1 {
                    if let Value::Tuple(items) = &fields[0] {
                        if items.len() == arity {
                            value = fields[0].clone();
                        }
                    }
                }
            }
        }
        // A `String` place holds string data: the model's
        // `String` value form is the data itself, never an
        // aggregate (a field-built `String` aggregate holds its
        // `Vec<u8>` field, not string data). A one-field
        // wrapper aggregate around string data is therefore a
        // transparent storage wrapper of the same kind, and the
        // store unwraps it.
        if let Some(Ty::Adt(name)) = ty {
            if name == "std::string::String" || name == "alloc::string::String" {
                if let Value::Enum {
                    variant: 0,
                    fields,
                } = &value
                {
                    if fields.len() == 1 && matches!(fields[0], Value::Str(_)) {
                        value = fields[0].clone();
                    }
                }
            }
        }
        // A bare integer stored into a one-field ADT place:
        // the ADT is a transparent integer newtype — the
        // niche wrappers of `core::num::niche_types` are the
        // measured case (a guest body assigns a `Duration`'s
        // nanoseconds field, which the time model produces
        // in its bare integer form, into a `Nanoseconds`
        // place). The store wraps the scalar in the ADT's
        // single-variant, single-field aggregate, the shape
        // a decoded constant of the ADT carries; the field's
        // readers accept both forms. The guard is exact —
        // one variant, one field, of integer type — so no
        // multi-field ADT store changes its verdict.
        if let Some(Ty::Adt(name)) = ty {
            if let Some(field_ty) = adt_integer_newtype_field(self.program, name) {
                let wrapped = match (&value, &field_ty) {
                    (Value::Uint(v), Ty::Uint(ut)) => Some(Value::Uint(*v & ut.max())),
                    (Value::Int(v), Ty::Int(it)) => Some(Value::Int(wrap_signed(*v, it.bits()))),
                    (Value::Uint(v), Ty::Int(it)) => {
                        Some(Value::Int(wrap_signed(*v as i128, it.bits())))
                    }
                    (Value::Int(v), Ty::Uint(ut)) => Some(Value::Uint((*v as u128) & ut.max())),
                    _ => None,
                };
                if let Some(field) = wrapped {
                    return Ok(Value::Enum {
                        variant: 0,
                        fields: vec![field],
                    });
                }
            }
        }
        // A bare pointer stored into a one-field pointer
        // wrapper place (`NonNull`, `Unique`): the
        // wrapper's own value form is the one-field
        // aggregate, and the bare pointer is what a value
        // crossing raw storage hands back -- the allocator
        // shim returns the allocation's fat pointer into a
        // `NonNull<[u8]>` place, and a body-built
        // `Rc<[u8]>` whose field 0 is that place's copy
        // then holds the bare pointer where the handle
        // model requires the wrapped form (and has lost
        // the slice length the fat pointer carries, the
        // thin reading of it being all a later field walk
        // can price). The store wraps the pointer in the
        // wrapper's single-variant, single-field
        // aggregate, the same shape the integer-newtype
        // wrap above takes and the exact inverse of the
        // wrapper-unwrap for scalar targets. The guard is
        // exact -- the wrapper is one of the two std
        // pointer wrappers, with one variant and one
        // field (see `adt_is_pointer_wrapper`), and the
        // value is not already in aggregate form -- so
        // no other ADT store changes its verdict.
        if let Some(Ty::Adt(name)) = ty {
            if matches!(
                value,
                Value::Ref(_) | Value::FatRef { .. } | Value::DynRef { .. }
            ) && adt_is_pointer_wrapper(self.program, name)
            {
                return Ok(Value::Enum {
                    variant: 0,
                    fields: vec![value],
                });
            }
        }
        // A pointer value stored into an integer place: the
        // store is a read through a pointer cast to an integer
        // type -- the `TypeId` hash read is the measured shape
        // (`ptr::read_unaligned(self.data.as_ptr().cast::<u64>()
        // .offset(1))` reads the second pointer word of the
        // `[*const (); 2]` storage as a `u64`, and the deref
        // read yields the stored pointer word itself) -- or the
        // symmetric signed form. The integer the place holds is
        // the pointer's address, the same address a
        // pointer-to-integer cast exposes (see the `PtrToInt`
        // rvalue), masked / wrapped at the declared width; a
        // cast back recovers the target from the address
        // itself, the integer being the address. A pointer
        // with no derivable address keeps the type mismatch
        // below.
        if matches!(ty, Some(Ty::Uint(_)) | Some(Ty::Int(_)))
            && matches!(value, Value::Ref(_) | Value::FatRef { .. })
        {
            if let Some(addr) = self.pointer_address(&[], &value, None) {
                let addr = u128::from(addr);
                return Ok(match ty {
                    Some(Ty::Uint(ut)) => Value::Uint(addr & ut.max()),
                    Some(Ty::Int(it)) => {
                        Value::Int(wrap_signed(addr as i128, it.bits()))
                    }
                    _ => unreachable!("integer type checked above"),
                });
            }
        }
        match (ty, &value) {
            (Some(Ty::Bool), Value::Bool(_))
            | (Some(Ty::Unit), Value::Unit)
            | (Some(Ty::Tuple(_)), Value::Tuple(_))
            | (None, _) => Ok(value),
            // A tuple value built field by field stands in
            // the aggregate form: a body that constructs its
            // result through field-projection writes (the
            // compiler-generated tuple `Clone` shim is the
            // measured shape, and the derived tuple `Clone`
            // body takes the same form) leaves the value as
            // the single-variant aggregate whose fields are
            // the tuple's elements in order. The store into
            // the tuple-typed place takes the tuple form the
            // place denotes; any other variant or arity keeps
            // the mismatch below.
            (Some(Ty::Tuple(ts)), Value::Enum { variant: 0, fields })
                if fields.len() == ts.len() =>
            {
                Ok(Value::Tuple(fields.clone()))
            }
            (Some(Ty::Int(it)), Value::Int(v)) => Ok(Value::Int(wrap_signed(*v, it.bits()))),
            (Some(Ty::Uint(ut)), Value::Uint(v)) => Ok(Value::Uint(*v & ut.max())),
            // An `f32` place holds the `f32` rounding of the stored
            // (exactly widened) value; an `f64` place holds it as-is.
            (Some(Ty::Float(FloatTy::F16)), Value::Float(v)) => {
                Ok(Value::Float(round_to_f16(*v)))
            }
            (Some(Ty::Float(FloatTy::F32)), Value::Float(v)) => {
                if v.is_nan() {
                    // The rounding above would quiet a signaling
                    // NaN; a place holds the value's exact form,
                    // so narrow and re-widen through the bit-exact
                    // pair instead.
                    Ok(Value::Float(crate::f128::f32_bits_to_f64_exact(
                        crate::f128::f64_to_f32_bits_exact(*v),
                    )))
                } else {
                    Ok(Value::Float((*v as f32) as f64))
                }
            }
            (Some(Ty::Float(FloatTy::F64)), Value::Float(_)) => Ok(value),
            (Some(Ty::Float(FloatTy::F128)), Value::Float128(_)) => Ok(value),
            // An integer payload whose kind tag differs from the
            // declared type: the bits are reinterpreted at the
            // declared width. This arises for scalar leaves of
            // structured constants, whose signedness is not stored
            // in the constant itself; MIR places and their values
            // always agree on width, so the declared type is the
            // exact interpretation.
            (Some(Ty::Int(it)), Value::Uint(v)) => {
                Ok(Value::Int(wrap_signed(*v as i128, it.bits())))
            }
            (Some(Ty::Uint(ut)), Value::Int(v)) => Ok(Value::Uint((*v as u128) & ut.max())),
            // Callable locals: a function-pointer place holds a
            // function item value or a (non-capturing) closure value;
            // a function-item place holds the item value; a closure
            // place holds the closure value.
            (Some(Ty::FnPtr), Value::FnPtr(_))
            | (Some(Ty::FnPtr), Value::Closure { .. })
            | (Some(Ty::FnDef(_)), Value::FnPtr(_))
            | (Some(Ty::Closure(..)), Value::Closure { .. }) => Ok(value),
            // A function pointer known only by its address (a
            // byte fill's pattern, an integer cast's result):
            // the address is the value the place denotes, and
            // a call through it stays an error at the call
            // site, which cannot name a function for it.
            (Some(Ty::FnPtr), Value::Ref(_)) => Ok(value),
            // A coroutine-closure (async closure) place whose
            // type the driver recorded as the unit placeholder
            // (the type's kind is unaskable through Stable MIR;
            // see `coroutine_closure_creation` in mir_convert):
            // the place's real type is the closure type, and the
            // closure value its creation aggregate produced is
            // the value the place holds. A genuine unit place
            // only ever receives a unit value in well-typed MIR,
            // so the arm cannot bless a wrong store.
            (Some(Ty::Unit), Value::Closure { .. }) => Ok(value),
            // ADT locals hold the ADT value forms: aggregates, string
            // data (`String`), and the fmt value family.
            (Some(Ty::Adt(_)), Value::Enum { .. })
            // A pointer-shaped ADT local (`Unique`, `NonNull`, a
            // `Box` field slot) can hold a built box's allocation
            // pointer directly: MIR moves the pointer between
            // these wrapper locals verbatim (a box's field 0 read
            // into a `Unique` local is the first step of every
            // `Box::into_raw`), and the pointer is the value each
            // of them denotes in this model. The target may be a
            // detached value as well as an allocation — the data
            // pointer read out of a string the model holds as
            // bare data names the string value itself.
            | (Some(Ty::Adt(_)), Value::Ref(_))
            // The fat-pointer counterpart: a pointer-shaped
            // ADT over an unsized pointee (`Unique<[T]>`,
            // `NonNull<str>`) holds the fat pointer itself,
            // as the thin arm above holds the thin pointer
            // (a `Vec::into_boxed_slice` body moves the slice
            // pointer it formed into the box's `Unique` field
            // verbatim).
            | (Some(Ty::Adt(_)), Value::FatRef { .. })
            | (Some(Ty::Adt(_)), Value::Str(_))
            // A smart-pointer ADT over a `dyn` pointee (`Box<dyn
            // Trait>`, `Rc<dyn Trait>`) holds the fat pointer.
            | (Some(Ty::Adt(_)), Value::DynRef { .. })
            | (Some(Ty::Adt(_)), Value::FmtArg { .. })
            | (Some(Ty::Adt(_)), Value::FmtCount(_))
            | (Some(Ty::Adt(_)), Value::FmtArguments(_))
            // The captured-`Formatter` and builder handles stand
            // for `core::fmt` ADT values (`Formatter` itself when
            // a body moves it, and the `DebugList` family the
            // builder constructors return by value).
            | (Some(Ty::Adt(_)), Value::Formatter(_))
            // The va-list handle stands for the `std::ffi::VaList`
            // ADT value a variadic body moves and clones.
            | (Some(Ty::Adt(_)), Value::VaList(_))
            | (Some(Ty::Adt(_)), Value::FmtBuilder(_)) => Ok(value),
            // Reference locals hold resolved references, fat pointers,
            // and — for `&str` and byte-array references — the string
            // or byte data itself (a string constant *is* its value;
            // a reference to a string place is a `Ref`).
            (Some(Ty::Ref(_)), Value::Ref(_))
            | (Some(Ty::Ref(_)), Value::FatRef { .. })
            | (Some(Ty::Ref(_)), Value::DynRef { .. })
            | (Some(Ty::Ref(_)), Value::Str(_))
            | (Some(Ty::Ref(_)), Value::Bytes(_))
            // A pointer to a function stored under a cast (a
            // function item referenced through a data-pointer type,
            // e.g. `&(foo as *const u8)` as a constant): the value
            // is the callable, which is a pointer like any other
            // for storage, address and equality purposes; reading
            // the pointee through it stays an explicit error at the
            // read site, as the model has no code bytes.
            | (Some(Ty::Ref(_)), Value::FnPtr(_))
            | (Some(Ty::Ref(_)), Value::Closure { .. }) => Ok(value),
            // A niche-encoded enum over a pointer payload stored
            // into a pointer place: the enum's representation IS
            // the payload pointer -- the ABI fact the
            // transmuted-fn-pointer return relies on (a callee
            // whose declared return type is `Option<&T>` produces
            // the payload-variant aggregate, and a caller whose
            // signature was transmuted to return `&T` stores the
            // result into a reference place). The one field is
            // the pointer itself, the same reading a one-field
            // wrapper's store unwraps to its scalar above. A
            // fieldless (niche) variant value carries no pointer
            // to read, so it stays a mismatch rather than
            // fabricating one.
            // A pointer-shaped ADT value (`NonNull`, `Unique`,
            // a `Box` inside its owner wrapper) written to a
            // raw-pointer or reference place: MIR moves these
            // transparent wrappers into pointer places verbatim
            // (the `Allocator::deallocate` body passes its
            // `NonNull<u8>` straight to `__rust_dealloc`), and
            // the pointer the wrapper chain holds is the value
            // the place denotes.
            (Some(Ty::Ref(_)), Value::Enum { .. })
                if ptr_wrapper_pointer(&value)
                    .or_else(|| aggregate_payload_pointer(&value))
                    .is_some() =>
            {
                Ok(ptr_wrapper_pointer(&value)
                    .or_else(|| aggregate_payload_pointer(&value))
                    .expect("guard checked"))
            }
            // A payload-less variant value stored into a
            // pointer place: the value reached the place
            // through a reinterpretation (a raw-pointer cast
            // read of the storage an enum value occupies), and
            // a variant carrying no payload is the niche
            // pattern of a pointer-niche enum -- the null
            // pointer, the one pointer value its bytes denote.
            // A variant with a payload, or any other aggregate
            // shape, keeps the mismatch below.
            (Some(Ty::Ref(_)), Value::Enum { variant: 0, fields })
                if fields.is_empty() =>
            {
                Ok(Value::Ref(RefTarget::Null))
            }
            // A bare integer stored into a pointer place: the
            // denomination of the value was lost on its way
            // here -- an extern function declared with two
            // signatures whose returns share one symbol (the
            // modelled FFI helper returns the integer its C
            // definition returns, whichever signature the call
            // site declared), a handle value read back through
            // a byte view, an integer produced before the
            // pointer shape was known. The integer IS the
            // address the pointer denotes in this model,
            // exactly as an `IntToPtr` cast materialises it:
            // the store denominates it as the pointer the
            // place holds, restoring an exposed target where
            // one is recorded and an address-only pointer
            // otherwise.
            (Some(Ty::Ref(_)), Value::Int(v)) => {
                Ok(self.ptr_from_address(&[], *v as u64))
            }
            (Some(Ty::Ref(_)), Value::Uint(v)) => {
                Ok(self.ptr_from_address(&[], *v as u64))
            }
            (Some(Ty::Str), Value::Str(_)) => Ok(value),
            (Some(Ty::Array(_, n)), Value::Tuple(items)) if items.len() as u64 == *n => Ok(value),
            (Some(Ty::Array(elem, n)), Value::Bytes(b))
                if **elem == Ty::Uint(UintTy::U8) && b.len() as u64 == *n =>
            {
                Ok(value)
            }
            // An array value in its sparse repeated form (see
            // Value::Repeated) is an array value: it stores
            // into an array place of the same length as it
            // stands, when the repeated element fits the
            // element type.
            (Some(Ty::Array(elem, n)), Value::Repeated { elem: rep_elem, len, .. })
                if *len == u128::from(*n) && value_fits_ty(rep_elem, elem) =>
            {
                Ok(value)
            }
            // A byte read through a `*const u8` / `*const i8`
            // whose pointee is a byte-string value: the pointer
            // denotes the storage's first byte (any displacement
            // has already been projected away by the read).
            (Some(Ty::Uint(UintTy::U8)), Value::Bytes(b)) if !b.is_empty() => {
                Ok(Value::Uint(u128::from(b[0])))
            }
            (Some(Ty::Int(IntTy::I8)), Value::Bytes(b)) if !b.is_empty() => {
                Ok(Value::Int(i128::from(b[0] as i8)))
            }
            // A slice value over exactly the array's elements
            // (the form a dereference of an array reference
            // over a same-length slice yields -- `<&[T; N]>`
            // formed from a chunk of a byte stream above
            // all): the array the place declares is the
            // slice's element sequence in aggregate form,
            // which the base's own element forms supply
            // directly (see `fat_ref_array_value`). A base
            // with no element list of its own keeps the
            // mismatch below.
            (Some(Ty::Array(_, n)), Value::FatRef { base, len })
                if *len == u128::from(*n)
                    && fat_ref_array_value(base, *len).is_some() =>
            {
                Ok(fat_ref_array_value(base, *len).expect("guard checked"))
            }
            (Some(Ty::Slice(_)), Value::FatRef { .. }) => Ok(value),
            // Coroutine locals hold the state object itself. (A
            // coroutine value also reaches places typed as the ADT
            // wrappers around it - `Box`, `Pin` - as a field of the
            // wrapper's aggregate value, which is checked as the
            // wrapper, not here.)
            (Some(Ty::Coroutine(_)), Value::Coroutine { .. }) => Ok(value),
            // The async-drop transform types a coroutine body's
            // resume place as the ADT `std::future::ResumeTy`,
            // the wrapper the coroutine environment travels in;
            // the value stored there is the coroutine object
            // itself, exactly as in a coroutine-typed place.
            (Some(Ty::Adt(name)), Value::Coroutine { .. })
                if name == "std::future::ResumeTy" =>
            {
                Ok(value)
            }
            // A vector value in its sparse form (see
            // `Value::SparseVec`) is a `Vec` value: it stores
            // into a `Vec` place as it stands.
            (Some(Ty::Adt(name)), Value::SparseVec { .. })
                if name == "std::vec::Vec" || name == "alloc::vec::Vec" =>
            {
                Ok(value)
            }
            // A byte vector in its dense form (see
            // `Value::ByteVec`) is a `Vec` value the same way.
            (Some(Ty::Adt(name)), Value::ByteVec { .. })
                if name == "std::vec::Vec" || name == "alloc::vec::Vec" =>
            {
                Ok(value)
            }
            // A union value in its byte form (see
            // `Value::UnionBytes`) is a value of the union
            // ADT whose bytes it holds: the form is only
            // ever produced for union values (cross-field
            // writes, constant materialisation, byte-view
            // splices), so it stores into the union's place
            // as it stands, and field reads decode from the
            // bytes.
            (Some(Ty::Adt(_)), Value::UnionBytes { .. }) => Ok(value),
            (Some(expected), other) => {
                // A zero-sized place holds the type's single
                // value, whatever shape the operand took: the
                // read that produced it may have read the
                // storage a zero-sized header shares with the
                // value behind it (a sized `ThinBox`'s
                // metadata is the unit value, read through a
                // header pointer that aliases the value
                // itself).
                match zst_value_of_ty(self, expected) {
                    Some(single) => Ok(single),
                    None => {
                        Err(InterpError::type_mismatch(
                            "assignment",
                            format!("{expected:?}"),
                            other.kind_name(),
                        ))
                    }
                }
            }
        }
    }
}

impl<'a> Interpreter<'a> {
    /// The data word a fat pointer flattens to: the base's
    /// address — so a flattened fat pointer's data word is
    /// the address the pointer compares and exposes as. A
    /// base with no derivable address interns in the const
    /// region (a byte string's storage has no other address
    /// in this model, and equal contents pool to one constant
    /// natively, so the contents are the identity).
    fn fat_data_word(&self, base: &Value) -> u128 {
        let addr = self
            .pointer_address(&[], base, None)
            .or_else(|| self.intern_value_address(base, 16))
            .expect("fat pointer data word: guest address space exhausted");
        u128::from(addr)
    }

    pub(crate) fn flatten_scalar(
        &self,
        value: &Value,
        shape: &ScalarShape,
    ) -> InterpResult<u128> {
        match (shape, value) {
            // A union in its byte form flattens from its
            // storage bytes: a byte a write covered holds the
            // pattern there, and a byte no write covered reads
            // as zero, the convention the byte-form field read
            // keeps. (Shapes wider than a pattern have no
            // flattening; the structural byte rendering in
            // `union_field_bytes` is the path for those.)
            (shape, Value::UnionBytes { bytes }) if shape.bits() <= 128 => {
                let mut out: u128 = 0;
                for (i, b) in bytes.iter().enumerate().take(16) {
                    if let Some(b) = b {
                        out |= u128::from(*b) << (8 * i);
                    }
                }
                Ok(out & bit_mask(shape.bits()))
            }
            (ScalarShape::Int { bits, .. }, Value::Int(i)) => {
                Ok((*i as u128) & bit_mask(*bits))
            }
            (ScalarShape::Int { bits, .. }, Value::Uint(u)) => {
                Ok(*u & bit_mask(*bits))
            }
            (ScalarShape::Float { bits }, Value::Float(f)) => Ok(match bits {
                16 => u128::from(f64_to_f16_bits(*f)),
                32 => u128::from(crate::f128::f64_to_f32_bits_exact(*f)),
                _ => u128::from(f.to_bits()),
            }),
            // An `f128` value is stored as its exact bit
            // pattern, so flattening it is the identity.
            (ScalarShape::Float { bits: 128 }, Value::Float128(b)) => Ok(*b),
            (ScalarShape::Bool, Value::Bool(b)) => Ok(u128::from(*b)),
            (ScalarShape::Char, Value::Uint(u)) => Ok(*u & bit_mask(32)),
            (ScalarShape::Array(elem, n), Value::Tuple(items))
                if items.len() as u64 == *n =>
            {
                let eb = elem.bits();
                let mut out = 0u128;
                for (i, item) in items.iter().enumerate() {
                    out |= self.flatten_scalar(item, elem)? << (i as u32 * eb);
                }
                Ok(out)
            }
            // A byte-array constant's value is its bytes.
            (ScalarShape::Array(elem, n), Value::Bytes(b))
                if elem.bits() == 8 && b.len() as u64 == *n =>
            {
                let mut out = 0u128;
                for (i, byte) in b.iter().enumerate() {
                    out |= u128::from(*byte) << (8 * i);
                }
                Ok(out)
            }
            // A text value through a byte-array shape: the
            // string form and the byte form denote the same
            // storage, so the text form flattens through
            // its bytes exactly as the byte form above does
            // (a `b".."` guard in std's path parsing
            // flattens the file name -- held as text -- through
            // the `[u8; 2]` shape of the literal it is
            // compared against).
            (ScalarShape::Array(elem, n), Value::Str(text))
                if elem.bits() == 8 && text.len() as u64 == *n =>
            {
                let mut out = 0u128;
                for (i, byte) in text.bytes().enumerate() {
                    out |= u128::from(byte) << (8 * i);
                }
                Ok(out)
            }
            // A pointer payload stored bare (the model keeps a
            // wrapper's payload pointer as the value itself in
            // some slots — the same convention `project_value`
            // encodes for field 0 of a pointer value): flatten
            // the pointer through the payload shape directly.
            (
                ScalarShape::AdtField { index, inner, .. },
                Value::Ref(_) | Value::FatRef { .. } | Value::DynRef { .. },
            ) if *index == 0 => self.flatten_scalar(value, inner),
            (
                ScalarShape::AdtField { index, inner, .. },
                Value::Enum { fields, .. },
            ) => match fields.get(*index as usize) {
                // A union value holds the field it was last
                // written through and leaves every other slot
                // uninit: when the payload slot is the uninit
                // one, the aggregate is a union whose storage
                // its one live field holds, and the crossing
                // reads that field's bits at the payload's
                // width -- the same reinterpretation a union
                // field read performs (see `union_field_read`).
                // With no live field, or several, the payload
                // slot's own flattening stands (it reports the
                // uninit read). A one-payload wrapper never
                // presents a live sibling here: its remaining
                // fields are zero-sized fills.
                Some(Value::Uninit) => {
                    let mut live = fields.iter().enumerate().filter(
                        |(i, v)| *i as u32 != *index && **v != Value::Uninit,
                    );
                    let held = match (live.next(), live.next()) {
                        (Some((_, held)), None) => Some(held.clone()),
                        _ => None,
                    };
                    match held
                        .and_then(|h| self.flatten_loose_bits(&h, inner.bits()))
                    {
                        Some(bits) => Ok(bits & bit_mask(inner.bits())),
                        None => self.flatten_scalar(&Value::Uninit, inner),
                    }
                }
                Some(field) => self.flatten_scalar(field, inner),
                None => Err(InterpError::type_mismatch(
                    "transmute",
                    "an ADT value holding the payload field",
                    "an ADT value without it",
                )),
            },
            // The storage form of the same payload: a write
            // through a pointer cast to the payload field's type
            // (the `Simd::load` copy through a `*mut [T; N]`
            // into the union's slot) stores the field's own
            // value where the aggregate would sit. Its bits are
            // the payload's bits, so it flattens as the payload.
            (ScalarShape::AdtField { inner, .. }, value) => {
                self.flatten_scalar(value, inner)
            },
            (
                ScalarShape::NicheEnum {
                    inner,
                    untagged_variant,
                    niche_variants,
                    niche_start,
                    niche_shift,
                    niche_bits,
                },
                Value::Enum { variant, fields },
            ) => {
                if (niche_variants.0..=niche_variants.1).contains(variant) {
                    // The encoded value is taken at the niche
                    // scalar's width before shifting: a range
                    // starting near the scalar's maximum wraps
                    // (255 + 1 encodes as 0 in a u8 scalar)
                    // instead of spilling into the adjacent
                    // payload byte.
                    Ok(((*niche_start + u128::from(*variant - niche_variants.0))
                        & bit_mask(*niche_bits))
                        << niche_shift)
                } else if variant == untagged_variant {
                    match fields.first() {
                        Some(field) => self.flatten_scalar(field, inner),
                        None => Err(InterpError::type_mismatch(
                            "transmute",
                            "an enum value holding the payload field",
                            "an enum value without it",
                        )),
                    }
                } else {
                    Err(InterpError::type_mismatch(
                        "transmute",
                        "a variant of the niche-encoded enum",
                        format!("variant {variant}"),
                    ))
                }
            }
            (
                ScalarShape::NicheEnumFields {
                    fields,
                    untagged_variant,
                    niche_variants,
                    niche_start,
                    niche_shift,
                    niche_bits,
                    ..
                },
                Value::Enum { variant, fields: vals },
            ) => {
                if variant == untagged_variant {
                    let mut out = 0u128;
                    for (index, offset, shape) in fields {
                        let field = vals.get(*index as usize).ok_or_else(
                            || {
                                InterpError::type_mismatch(
                                    "transmute",
                                    "an ADT value holding every field",
                                    "an ADT value without one",
                                )
                            },
                        )?;
                        out |= (self.flatten_scalar(field, shape)?
                            & bit_mask(shape.bits()))
                            << offset;
                    }
                    Ok(out)
                } else if (niche_variants.0..=niche_variants.1)
                    .contains(variant)
                {
                    // As in the single-field niche shape, the
                    // encoded value is taken at the niche
                    // scalar's width before shifting.
                    Ok(((*niche_start
                        + u128::from(*variant - niche_variants.0))
                        & bit_mask(*niche_bits))
                        << niche_shift)
                } else {
                    Err(InterpError::type_mismatch(
                        "transmute",
                        "a variant of the niche-encoded enum",
                        format!("variant {variant}"),
                    ))
                }
            }
            (ScalarShape::Ptr | ScalarShape::FnPtr, _) => match self
                .pointer_address(&[], value, None)
            {
                Some(addr) => Ok(u128::from(addr) & bit_mask(64)),
                None => Err(InterpError::type_mismatch(
                    "transmute",
                    "a pointer value",
                    value.kind_name(),
                )),
            },
            (
                ScalarShape::FieldlessEnum {
                    bits,
                    discriminants,
                },
                Value::Enum { variant, .. },
            ) => match discriminants.get(*variant as usize) {
                Some(d) => Ok((*d as u128) & bit_mask(*bits)),
                None => Err(InterpError::type_mismatch(
                    "transmute",
                    "a variant of the fieldless enum",
                    format!("variant {variant}"),
                )),
            },
            (ScalarShape::FatPtr(meta), value) => {
                // A fat pointer held behind a value reference
                // (an element of a constant aggregate) flattens
                // as the fat value the reference denotes.
                let value = match value {
                    Value::Ref(RefTarget::Value(inner, projection))
                        if projection.is_empty() =>
                    {
                        inner.as_ref()
                    }
                    _ => value,
                };
                let (data, meta_word) = match (meta, value) {
                    (crate::ir::FatMeta::Len, Value::FatRef { base, len }) => {
                        (self.fat_data_word(base), *len & bit_mask(64))
                    }
                    (crate::ir::FatMeta::Len, Value::Str(s)) => {
                        (self.fat_data_word(&Value::Str(s.clone())), s.len() as u128)
                    }
                    (
                        crate::ir::FatMeta::Vtable,
                        Value::DynRef { base, vtable },
                    ) => (self.fat_data_word(base), u128::from(*vtable)),
                    (
                        crate::ir::FatMeta::Len,
                        Value::Ref(RefTarget::Alloc { id, projection }),
                    ) if projection.is_empty() => {
                        // A fat pointer whose pointee lives in
                        // an allocation (a box's pointer): the
                        // pointer itself is the thin allocation
                        // reference, and the length is the
                        // pointee's length.
                        let len = match self.alloc_value(*id) {
                            Some(Value::Tuple(items)) => {
                                items.len() as u128
                            }
                            Some(Value::FatRef { len, .. }) => len,
                            Some(Value::SparseVec { len, .. }) => len,
                            Some(Value::ByteVec { len, .. }) => len,
                            Some(Value::Str(s)) => s.len() as u128,
                            Some(Value::Bytes(b)) => b.len() as u128,
                            _ => {
                                return Err(InterpError::type_mismatch(
                                    "transmute",
                                    "a fat pointer into the allocation store",
                                    value.kind_name(),
                                ))
                            }
                        };
                        (self.fat_data_word(value), len)
                    }
                    _ => {
                        return Err(InterpError::type_mismatch(
                            "transmute",
                            "a fat pointer value of the shape's metadata kind",
                            value.kind_name(),
                        ))
                    }
                };
                let bits = (data & bit_mask(64)) | (meta_word << 64);
                // The pattern's words are the pointer's real
                // addresses, so constructing the same pattern
                // recovers the pointer from the words
                // themselves (see `construct_scalar`).
                Ok(bits)
            }
            (
                ScalarShape::AdtFields { fields, .. },
                Value::Enum { fields: vals, .. },
            ) => {
                let mut out = 0u128;
                for (index, offset, shape) in fields {
                    let field =
                        vals.get(*index as usize).ok_or_else(|| {
                            InterpError::type_mismatch(
                                "transmute",
                                "an ADT value holding every field",
                                "an ADT value without one",
                            )
                        })?;
                    out |= (self.flatten_scalar(field, shape)?
                        & bit_mask(shape.bits()))
                        << offset;
                }
                Ok(out)
            }
            (
                ScalarShape::TaggedEnum {
                    tag_offset,
                    tag_bits,
                    discriminants,
                    variants,
                    ..
                },
                Value::Enum { variant, fields },
            ) => {
                let disc =
                    discriminants.get(*variant as usize).ok_or_else(|| {
                        InterpError::type_mismatch(
                            "transmute",
                            "a variant of the tagged enum",
                            format!("variant {variant}"),
                        )
                    })?;
                let mut out =
                    (*disc & bit_mask(*tag_bits)) << tag_offset;
                for (index, offset, shape) in
                    &variants[*variant as usize].fields
                {
                    let field =
                        fields.get(*index as usize).ok_or_else(|| {
                            InterpError::type_mismatch(
                                "transmute",
                                "an enum value holding every field",
                                "an enum value without one",
                            )
                        })?;
                    out |= (self.flatten_scalar(field, shape)?
                        & bit_mask(shape.bits()))
                        << offset;
                }
                Ok(out)
            }
            (ScalarShape::Fields { fields, .. }, Value::Tuple(items))
                if items.len() == fields.len() =>
            {
                let mut out = 0u128;
                for (item, (offset, field)) in
                    items.iter().zip(fields.iter())
                {
                    out |= (self.flatten_scalar(item, field)?
                        & bit_mask(field.bits()))
                        << offset;
                }
                Ok(out)
            }
            (_, other) => {
                Err(InterpError::type_mismatch(
                    "transmute",
                    "a value of the source shape",
                    other.kind_name(),
                ))
            }
        }
    }

    /// The value of `shape` whose bit pattern is `bits`
    /// (the low `shape.bits()` bits; higher bits are ignored).
    /// The bit pattern of a value whose exact scalar shape
    /// is not at hand, read at `width` bits: the loose
    /// flattening a union crossing uses for the field that
    /// actually holds the union's storage (see the `AdtField`
    /// arm of `flatten_scalar`). The value's own kind fixes
    /// the reading: integers are their values, floats their
    /// bit patterns at the width, pointers their synthetic
    /// addresses, byte blocks and tuples the little-endian
    /// packing of their elements, and a wrapper aggregate the
    /// one field it holds. Anything else has no loose pattern.
    fn flatten_loose_bits(&self, value: &Value, width: u32) -> Option<u128> {
        if width > 128 {
            return None;
        }
        let bits = match value {
            Value::Int(i) => *i as u128,
            Value::Uint(u) => *u,
            Value::Bool(b) => u128::from(*b),
            Value::Float(f) => match width {
                16 => u128::from(f64_to_f16_bits(*f)),
                32 => u128::from(crate::f128::f64_to_f32_bits_exact(*f)),
                _ => u128::from(f.to_bits()),
            },
            Value::Float128(b) => *b,
            Value::Ref(_)
            | Value::FatRef { .. }
            | Value::DynRef { .. }
            | Value::FnPtr(_)
            | Value::Closure { .. } => {
                let addr = self.pointer_address(&[], value, None)?;
                u128::from(addr)
            }
            Value::Bytes(b) => {
                let mut out = 0u128;
                for (i, byte) in b.iter().enumerate().take(16) {
                    out |= u128::from(*byte) << (8 * i);
                }
                out
            }
            Value::UnionBytes { bytes } => {
                let mut out = 0u128;
                for (i, b) in bytes.iter().enumerate().take(16) {
                    if let Some(b) = b {
                        out |= u128::from(*b) << (8 * i);
                    }
                }
                out
            }
            Value::Tuple(items) => {
                if items.is_empty() {
                    0
                } else {
                    if width == 0 || width % items.len() as u32 != 0 {
                        return None;
                    }
                    let ew = width / items.len() as u32;
                    let mut out = 0u128;
                    for (i, item) in items.iter().enumerate() {
                        out |= (self.flatten_loose_bits(item, ew)?
                            & bit_mask(ew))
                            << (i as u32 * ew);
                    }
                    out
                }
            }
            Value::Enum { fields, .. } => {
                let mut live =
                    fields.iter().filter(|v| **v != Value::Uninit);
                match (live.next(), live.next()) {
                    (Some(held), None) => {
                        self.flatten_loose_bits(held, width)?
                    }
                    _ => return None,
                }
            }
            _ => return None,
        };
        Some(bits & bit_mask(width))
    }

    pub(crate) fn construct_scalar(
        &self,
        bits: u128,
        shape: &ScalarShape,
    ) -> InterpResult<Value> {
        match shape {
            ScalarShape::Int { bits: w, signed } => {
                if *signed {
                    Ok(Value::Int(wrap_signed(bits as i128, *w)))
                } else {
                    Ok(Value::Uint(wrap_unsigned(bits, *w)))
                }
            }
            ScalarShape::Float { bits: w } => match w {
                // An `f128` value is its exact bit pattern
                // (`Value::Float128`), so construction is the
                // identity on the pattern.
                128 => Ok(Value::Float128(bits)),
                _ => Ok(Value::Float(match w {
                    16 => crate::mir_convert::f16_to_f64(bits as u16),
                    // Rebuilding a value from its bit pattern is
                    // transport: widen exactly, as `flatten_scalar`
                    // narrows exactly, so a signaling NaN pattern
                    // survives a transmute round trip.
                    32 => crate::f128::f32_bits_to_f64_exact(bits as u32),
                    _ => f64::from_bits(bits as u64),
                })),
            }
            ScalarShape::Ptr => {
                // A data-pointer leaf constructs a data
                // pointer, even when the pattern is an address
                // a function value was exposed at: the callable
                // reading belongs to function-pointer
                // destinations (the `FnPtr` leaf below) only.
                Ok(self.ptr_from_address(&[], bits as u64))
            }
            ScalarShape::FnPtr => {
                // A pattern that is a function's code address
                // reconstructs that function value (see
                // `exposed_callable`); a pattern that is a
                // host function address the real FFI path
                // resolved out of a named library (a `dlsym`
                // answer, phase 3 increment P3-3)
                // reconstructs that function value too — the
                // call site routes it to the real call. Any
                // other pattern is an address-only pointer
                // as usual.
                if let Some(v) =
                    self.exposed_callable(&Value::Uint(u128::from(bits as u64)))
                {
                    return Ok(v);
                }
                if self.is_host_fn_addr(bits as u64) {
                    return Ok(Value::FnPtr(bits as u64));
                }
                Ok(self.ptr_from_address(&[], bits as u64))
            }
            ScalarShape::Bool => Ok(Value::Bool(bits != 0)),
            ScalarShape::Char => match char::from_u32(bits as u32) {
                Some(c) => Ok(Value::Uint(u128::from(c as u32))),
                None => Err(InterpError::type_mismatch(
                    "transmute to char",
                    "a valid Unicode code point",
                    format!("bit pattern {bits:#x}"),
                )),
            },
            ScalarShape::Array(elem, n) => {
                let eb = elem.bits();
                let mut items = Vec::with_capacity(*n as usize);
                for i in 0..*n {
                    let part = (bits >> (i as u32 * eb)) & bit_mask(eb);
                    items.push(self.construct_scalar(part, elem)?);
                }
                Ok(Value::Tuple(items))
            }
            ScalarShape::AdtField {
                index,
                count,
                fill,
                inner,
            } => {
                let mut fields = vec![Value::Uninit; *count];
                for (i, c) in fill {
                    fields[*i as usize] = self.eval_constant(c)?;
                }
                fields[*index as usize] = self.construct_scalar(bits, inner)?;
                Ok(Value::Enum {
                    variant: 0,
                    fields,
                })
            }
            ScalarShape::NicheEnum {
                inner,
                untagged_variant,
                niche_variants,
                niche_start,
                niche_shift,
                niche_bits,
            } => {
                let window =
                    (bits >> niche_shift) & bit_mask(*niche_bits);
                let span = u128::from(niche_variants.1 - niche_variants.0);
                // The niche range may wrap past the niche
                // scalar's maximum (a range starting at 255 in
                // a u8 scalar encodes its second variant as 0),
                // so the distance from the range's start is
                // taken at the scalar's width.
                let offset = window.wrapping_sub(*niche_start) & bit_mask(*niche_bits);
                if offset <= span {
                    Ok(Value::Enum {
                        variant: niche_variants.0 + offset as u32,
                        fields: Vec::new(),
                    })
                } else {
                    let payload = self.construct_scalar(bits, inner)?;
                    Ok(Value::Enum {
                        variant: *untagged_variant,
                        fields: vec![payload],
                    })
                }
            }
            ScalarShape::NicheEnumFields {
                count,
                fill,
                fields,
                untagged_variant,
                niche_variants,
                niche_start,
                niche_shift,
                niche_bits,
                ..
            } => {
                let window =
                    (bits >> niche_shift) & bit_mask(*niche_bits);
                let span =
                    u128::from(niche_variants.1 - niche_variants.0);
                // As in the single-field niche shape, the
                // distance from the range's start is taken at
                // the niche scalar's width (the range may wrap
                // past the scalar's maximum).
                let offset = window.wrapping_sub(*niche_start)
                    & bit_mask(*niche_bits);
                let decoded = niche_variants.0 + offset as u32;
                if offset <= span && decoded != *untagged_variant {
                    Ok(Value::Enum {
                        variant: decoded,
                        fields: Vec::new(),
                    })
                } else {
                    let mut vals = vec![Value::Uninit; *count];
                    for (i, c) in fill {
                        vals[*i as usize] = self.eval_constant(c)?;
                    }
                    for (index, offset, shape) in fields {
                        let part =
                            (bits >> offset) & bit_mask(shape.bits());
                        vals[*index as usize] =
                            self.construct_scalar(part, shape)?;
                    }
                    Ok(Value::Enum {
                        variant: *untagged_variant,
                        fields: vals,
                    })
                }
            }
            ScalarShape::AdtFields {
                count,
                fill,
                fields,
                ..
            } => {
                let mut vals = vec![Value::Uninit; *count];
                for (i, c) in fill {
                    vals[*i as usize] = self.eval_constant(c)?;
                }
                for (index, offset, shape) in fields {
                    let part =
                        (bits >> offset) & bit_mask(shape.bits());
                    vals[*index as usize] =
                        self.construct_scalar(part, shape)?;
                }
                Ok(Value::Enum {
                    variant: 0,
                    fields: vals,
                })
            }
            ScalarShape::TaggedEnum {
                tag_offset,
                tag_bits,
                discriminants,
                variants,
                ..
            } => {
                let pattern =
                    (bits >> tag_offset) & bit_mask(*tag_bits);
                let Some(variant) = discriminants
                    .iter()
                    .position(|d| *d & bit_mask(*tag_bits) == pattern)
                else {
                    return Err(InterpError::type_mismatch(
                        "transmute to a tagged enum",
                        "a discriminant value of the target enum",
                        format!("bit pattern {pattern:#x}"),
                    ));
                };
                let vshape = &variants[variant];
                let mut vals = vec![Value::Uninit; vshape.count];
                for (i, c) in &vshape.fill {
                    vals[*i as usize] = self.eval_constant(c)?;
                }
                for (index, offset, shape) in &vshape.fields {
                    let part =
                        (bits >> offset) & bit_mask(shape.bits());
                    vals[*index as usize] =
                        self.construct_scalar(part, shape)?;
                }
                Ok(Value::Enum {
                    variant: variant as u32,
                    fields: vals,
                })
            }
            ScalarShape::FatPtr(meta) => {
                // The pattern's words are the pointer's real
                // addresses (migration increment M1-2): the
                // data word is the base's address, which
                // `ptr_from_address` turns back into the
                // pointer denoting that storage, and a vtable
                // word is the vtable's const-region address,
                // whose identity record the address-keyed side
                // table holds (see `vtable_templates`).
                match meta {
                    crate::ir::FatMeta::Len => Ok(Value::FatRef {
                        base: Box::new(self.ptr_from_address(&[], bits as u64)),
                        len: bits >> 64,
                    }),
                    crate::ir::FatMeta::Vtable => {
                        let word = (bits >> 64) as u64;
                        match self.vtable_template_at(word) {
                            Some(_) => Ok(Value::DynRef {
                                base: Box::new(
                                    self.ptr_from_address(&[], bits as u64),
                                ),
                                vtable: word,
                            }),
                            None => Err(InterpError::type_mismatch(
                                "transmute to a dyn fat pointer",
                                "a vtable address a flattened dyn value registered",
                                format!("bit pattern {bits:#x}"),
                            )),
                        }
                    }
                }
            }
            ScalarShape::Fields { fields, .. } => {
                let mut items = Vec::with_capacity(fields.len());
                for (offset, field) in fields {
                    let part = (bits >> offset) & bit_mask(field.bits());
                    items.push(self.construct_scalar(part, field)?);
                }
                Ok(Value::Tuple(items))
            }
            ScalarShape::FieldlessEnum {
                bits: width,
                discriminants,
            } => {
                let pattern = bits & bit_mask(*width);
                match discriminants
                    .iter()
                    .position(|d| (*d as u128) & bit_mask(*width) == pattern)
                {
                    Some(variant) => Ok(Value::Enum {
                        variant: variant as u32,
                        fields: Vec::new(),
                    }),
                    None => Err(InterpError::type_mismatch(
                        "transmute to a fieldless enum",
                        "a discriminant value of the target enum",
                        format!("bit pattern {pattern:#x}"),
                    )),
                }
            }
        }
    }

    /// The `DynRef` a vtable identity number denotes over the
    /// given data-pointer value, resolved through the program's
    /// vtable identity table (see
    /// `ir::Program::vtable_identities`): `None` when the
    /// identity is not one the driver recorded.
    pub(crate) fn dyn_ref_from_vtable(&self, id: u64, base: Value) -> Option<Value> {
        if !self.program.vtable_identities.contains_key(&id) {
            return None;
        }
        Some(Value::DynRef {
            base: Box::new(base),
            vtable: self.vtable_address_for(id),
        })
    }

    /// The concrete type a vtable word names, if the word is
    /// a vtable's address with an identity record in the side
    /// table (see the `vtable_templates` field).
    pub(crate) fn vtable_word_concrete(&self, word: u128) -> Option<String> {
        self.vtable_template_at(word as u64)
            .map(|t| t.concrete)
    }

    /// The vtable identity a metadata value names, if any: a
    /// `DynMetadata` value is an aggregate whose vtable word is
    /// a leaf under one-field wrappers, and a bare vtable
    /// pointer is the address itself. Only an address the
    /// driver recorded as a vtable identity counts -- the
    /// search descends aggregate fields, but an address is a
    /// vtable identity only when the table names it one.
    pub(crate) fn vtable_id_in_metadata(&self, value: &Value) -> Option<u64> {
        match value {
            Value::Ref(RefTarget::Address(addr)) => {
                self.vtable_ids.borrow().get(addr).copied()
            }
            Value::Enum { fields, .. } | Value::Tuple(fields) => {
                fields.iter().find_map(|f| self.vtable_id_in_metadata(f))
            }
            _ => None,
        }
    }

    /// Rebase a metadata value onto a data pointer: a `DynRef`
    /// metadata (the form the pointer-metadata model hands
    /// back for a `dyn` pointee) keeps its identity over the
    /// new base; a `DynMetadata` aggregate or bare vtable
    /// pointer resolves through the vtable identity table.
    /// `None` when the metadata names no vtable (a length, a
    /// unit, or an unrecorded identity).
    pub(crate) fn dyn_ref_from_metadata(&self, meta: &Value, base: Value) -> Option<Value> {
        match meta {
            Value::DynRef { vtable, .. } => Some(Value::DynRef {
                base: Box::new(base),
                vtable: *vtable,
            }),
            _ => {
                let id = self.vtable_id_in_metadata(meta)?;
                self.dyn_ref_from_vtable(id, base)
            }
        }
    }

    /// The metadata of a pointer value (`PtrMetadata` rvalue):
    /// a slice or string pointer's length, a dyn pointer's vtable
    /// (the fat value itself in this model, only ever passed along
    /// or compared opaquely), and the unit value for a sized
    /// pointee. A reference to a constant slice value (a static
    /// slice, materialised as a reference to the fat value) and a
    /// reference naming a place whose contents are a fat value (a
    /// slice reference formed as `&*box`, stored as a place
    /// reference) both carry that fat value's metadata.
    pub(crate) fn ptr_metadata(
        &self,
        frames: &[Frame],
        v: &Value,
        dest_ty: Option<&Ty>,
    ) -> InterpResult<Value> {
        match v {
            Value::FatRef { len, .. } => Ok(Value::Uint(*len)),
            Value::Str(s) => Ok(Value::Uint(s.len() as u128)),
            // A bare byte value in pointer position is a byte
            // slice's data itself (see `deref_value`: a
            // byte-array reference local holds the byte data),
            // so its metadata is its byte length, exactly as a
            // string value's is. A byte-string constant that
            // reaches an rvalue in this form (a `&[u8]` constant
            // decoded as the block's bytes where the slice
            // pointer was expected) otherwise stops here.
            Value::Bytes(b) => Ok(Value::Uint(b.len() as u128)),
            Value::DynRef { .. } => Ok(v.clone()),
            Value::Ref(target) => {
                // A byte-displaced thin pointer's metadata is the
                // unit value: the pointer itself is thin whatever
                // it points into, and the displaced position is not
                // readable in this model, so the pointee read below
                // does not apply to it.
                let projection = match target {
                    RefTarget::Place { projection, .. }
                    | RefTarget::Static { projection, .. }
                    | RefTarget::Alloc { projection, .. } => Some(projection),
                    _ => None,
                };
                if let Some(projection) = projection {
                    if let Some(RefProj::ByteOffset(d)) = projection.last() {
                        if *d != 0 {
                            // A length-typed destination
                            // means the guest pointer is a
                            // fat pointer scalarised to its
                            // data part (a byte slice formed
                            // at a byte displacement into
                            // its buffer): the allocation's
                            // denomination names the
                            // remaining length, as in the
                            // undisplaced fallback below.
                            if matches!(dest_ty, Some(Ty::Uint(_))) {
                                let target =
                                    self.deref_value(frames, v)?;
                                if let Some(len) =
                                    self.alloc_slice_len(&target)
                                {
                                    return Ok(Value::Uint(len));
                                }
                            }
                            return Ok(Value::Unit);
                        }
                    }
                }
                let target = self.deref_value(frames, v)?;
                let pointee = self.read_resolved(frames, &target)?;
                let meta =
                    self.metadata_of_pointee(frames, &pointee, dest_ty)?;
                // A fat pointer scalarised to a thin
                // reference over its allocation (the shape
                // an opt-level-3 box deref transmute
                // yields) carries no length in the value:
                // the pointee read names an element, whose
                // metadata is the unit value, while the
                // slice the pointer denotes spans the
                // allocation from the projection's
                // displacement to its end -- the count the
                // allocation's recorded denomination
                // names (see `alloc_slice_len`).
                if meta == Value::Unit
                    && matches!(dest_ty, Some(Ty::Uint(_)))
                {
                    if let Some(len) = self.alloc_slice_len(&target) {
                        return Ok(Value::Uint(len));
                    }
                    // A data pointer extracted through an
                    // aggregate's fields (an `OsStr`'s
                    // byte pointer out of its owning
                    // `OsString` value, stored in an
                    // allocation): the aggregate the field
                    // steps descend from carries the
                    // length -- in its own metadata search
                    // (a byte-string field's length, a
                    // sibling length field) -- so read the
                    // value at the field steps' base and
                    // ask it, then the allocation's whole
                    // value.
                    if let Resolved::Alloc { id, projection } =
                        &target
                    {
                        let mut prefix = projection.clone();
                        while matches!(
                            prefix.last(),
                            Some(RefProj::Field(_))
                                | Some(RefProj::Downcast(_))
                        ) {
                            prefix.pop();
                        }
                        let mut candidates: Vec<Value> = Vec::new();
                        if prefix.len() < projection.len() {
                            let base = Resolved::Alloc {
                                id: *id,
                                projection: prefix,
                            };
                            if let Ok(value) =
                                self.read_resolved(frames, &base)
                            {
                                candidates.push(value);
                            }
                        }
                        if let Some(whole) = self.alloc_value(*id) {
                            candidates.push(whole);
                        }
                        for whole in candidates {
                            if let Ok(found) = self
                                .metadata_of_pointee(
                                    frames,
                                    &whole,
                                    dest_ty,
                                )
                            {
                                if matches!(found, Value::Uint(_)) {
                                    return Ok(found);
                                }
                            }
                        }
                    }
                }
                Ok(meta)
            }
            // A built box (a one-field aggregate whose field is
            // the allocation pointer) carries its pointee's
            // metadata, as the box pointer does.
            Value::Enum { fields, .. } if fields.len() == 1 => {
                let target = self.deref_value(frames, v)?;
                let pointee = self.read_resolved(frames, &target)?;
                let meta =
                    self.metadata_of_pointee(frames, &pointee, dest_ty)?;
                if meta == Value::Unit
                    && matches!(dest_ty, Some(Ty::Uint(_)))
                {
                    if let Some(len) = self.alloc_slice_len(&target) {
                        return Ok(Value::Uint(len));
                    }
                }
                Ok(meta)
            }
            other => Err(InterpError::type_mismatch(
                "PtrMetadata",
                "fat pointer",
                other.kind_name(),
            )),
        }
    }

    /// The slice length a reference into an allocation
    /// denotes, from the allocation's recorded denomination:
    /// an array record's element count, or the block's
    /// extent over its recorded element size (a slice record
    /// or the recorded element width), less the projection's
    /// element displacement (index steps, or byte offsets
    /// that are whole elements). `None` when the target is
    /// not an allocation, carries no denomination, or its
    /// projection steps sideways off the element sequence.
    fn alloc_slice_len(&self, target: &Resolved) -> Option<u128> {
        let Resolved::Alloc { id, projection } = target else {
            return None;
        };
        let (count, elem_size) = match self.alloc_ty(*id) {
            Some(Ty::Array(elem, n)) => {
                (u128::from(n), self.ty_size(&elem)?)
            }
            Some(Ty::Slice(elem)) => {
                let size = self.ty_size(&elem)?;
                if size == 0 {
                    return None;
                }
                let extent = self.alloc_entry(*id)?.size;
                (u128::from(extent) / u128::from(size), size)
            }
            _ => {
                let size = self.elem_block_width(*id)?;
                if size == 0 {
                    return None;
                }
                let extent = self.alloc_entry(*id)?.size;
                (u128::from(extent) / u128::from(size), size)
            }
        };
        if elem_size == 0 {
            return None;
        }
        let mut disp: u128 = 0;
        for step in projection {
            match step {
                RefProj::Index(k) => disp += *k as u128,
                RefProj::ByteOffset(d) => {
                    if *d < 0 || (*d as u128) % u128::from(elem_size) != 0
                    {
                        return None;
                    }
                    disp += (*d as u128) / u128::from(elem_size);
                }
                _ => return None,
            }
        }
        count.checked_sub(disp)
    }

    /// The metadata denoted by a pointee value (see
    /// [`Self::ptr_metadata`]). A value with a dynamically sized
    /// tail — a custom DST struct value, or the array value a
    /// slice pointer names — carries the tail's metadata: the
    /// metadata of the field that carries the length (searched
    /// from the last field backwards), recursively, the element
    /// count, or a sparse vector's own length.
    /// The recursion is gated on the destination being
    /// length-typed: MIR types a sized pointee's metadata as
    /// `()`, so a `usize` destination is exactly the case where
    /// the metadata is a length; every other shape's metadata is
    /// the unit value.
    fn metadata_of_pointee(
        &self,
        frames: &[Frame],
        pointee: &Value,
        dest_ty: Option<&Ty>,
    ) -> InterpResult<Value> {
        match pointee {
            Value::FatRef { len, .. } => Ok(Value::Uint(*len)),
            Value::Str(s) => Ok(Value::Uint(s.len() as u128)),
            Value::DynRef { .. } => Ok(pointee.clone()),
            Value::Ref(_) => self.ptr_metadata(frames, pointee, dest_ty),
            Value::Tuple(items) => {
                if matches!(dest_ty, Some(Ty::Uint(_))) {
                    Ok(Value::Uint(items.len() as u128))
                } else {
                    Ok(Value::Unit)
                }
            }
            // A byte-string pointee (the storage a byte-slice
            // or C-string pointer names, e.g. the `[c_char]`
            // field of a `CStr` value over a byte-string
            // constant): the same length metadata as an array
            // value's, under the same destination gate.
            Value::Bytes(b) => {
                if matches!(dest_ty, Some(Ty::Uint(_))) {
                    Ok(Value::Uint(b.len() as u128))
                } else {
                    Ok(Value::Unit)
                }
            }
            Value::Enum { variant, fields } => {
                if matches!(dest_ty, Some(Ty::Uint(_))) {
                    // The byte-element form of a byte
                    // sequence's storage (the form a string's
                    // storage takes under its byte view, see
                    // `ir::Rvalue::StrToBytes`): every field
                    // is one byte element, so the metadata is
                    // the element count, exactly as a tuple
                    // value's is above. A struct value's fields
                    // are not all byte-valued (its pointer and
                    // bookkeeping fields come first), so the
                    // length search below still owns it.
                    if *variant == 0
                        && fields
                            .iter()
                            .all(|f| matches!(f, Value::Uint(n) if *n <= 0xFF))
                    {
                        return Ok(Value::Uint(fields.len() as u128));
                    }
                    // The length lives in whichever field
                    // carries it: the last field first (a slice
                    // struct's buffer), then the rest — a
                    // vector value's length is its first field,
                    // behind the buffer and capacity fields.
                    // The first field (from the right) whose
                    // own metadata is a length wins; a field
                    // with no length metadata does not stop the
                    // search.
                    let mut found = Value::Unit;
                    for field in fields.iter().rev() {
                        let field = field.clone();
                        let meta =
                            self.metadata_of_pointee(frames, &field, dest_ty)?;
                        if matches!(meta, Value::Uint(_)) {
                            found = meta;
                            break;
                        }
                    }
                    Ok(found)
                } else {
                    Ok(Value::Unit)
                }
            }
            // A sparse vector value's own length is its slice
            // metadata, under the same destination gate.
            Value::SparseVec { len, .. } => {
                if matches!(dest_ty, Some(Ty::Uint(_))) {
                    Ok(Value::Uint(*len))
                } else {
                    Ok(Value::Unit)
                }
            }
            // A dense byte vector value's own length is its
            // slice metadata the same way.
            Value::ByteVec { len, .. } => {
                if matches!(dest_ty, Some(Ty::Uint(_))) {
                    Ok(Value::Uint(*len))
                } else {
                    Ok(Value::Unit)
                }
            }
            _ => Ok(Value::Unit),
        }
    }

    // ----- rvalues -----------------------------------------------------------



    /// The wrapper ADT value holding the pointer materialised
    /// from `addr` (see [`Self::ptr_from_address`]) in its
    /// payload field, with the unique values in its zero-sized
    /// fields: the result of the
    /// integer/enum-to-pointer-wrapper transmutes.
    pub(crate) fn ptr_wrapped_value(
        &self,
        addr: u64,
        payload_index: u32,
        field_count: usize,
        fill: &[(u32, Constant)],
    ) -> InterpResult<Value> {
        let mut fields = vec![Value::Uninit; field_count];
        fields[payload_index as usize] = self.ptr_from_address(&[], addr);
        for (index, constant) in fill {
            fields[*index as usize] = self.eval_constant(constant)?;
        }
        Ok(Value::Enum {
            variant: 0,
            fields,
        })
    }

    /// The thin data pointer a trait-object value denotes: the
    /// pointer word of the fat pointer, with the metadata
    /// dropped (the extraction a cast from a `dyn` pointer to a
    /// sized pointer performs). The base a `DynRef` records is
    /// the data pointer in the shape the sized value had: a
    /// reference base is the pointer itself; a box-shaped base
    /// holds it in its field-0 wrapper chain, or holds the
    /// pointee itself as the only field of a one-field box; an
    /// upcast chain (a box whose field is itself a `DynRef`)
    /// unwraps one layer at a time; a slice base unwraps to its
    /// own data pointer. A reference-counted handle's data
    /// pointer is the pointee slot inside its inner allocation
    /// — the same position `deref_value` resolves for the
    /// handle.
    pub(crate) fn dyn_data_pointer(&self, base: &Value) -> Value {
        // The handle reading is licensed by the allocation's
        // contents (`rc_inner_id`), not by the base's shape
        // alone: a plain aggregate can share the handle's shape
        // (a `CString` value, above all), and reading it as a
        // handle would name a position inside its buffer
        // instead of the value itself.
        if let Some((id, mut projection)) = self.rc_inner_loc(base) {
            projection.push(RefProj::Field(2));
            return Value::Ref(RefTarget::Alloc { id, projection });
        }
        // The outermost aggregate decides what the base is (the
        // discrimination `deref_value` applies to a `DynRef`
        // base). A one-field aggregate whose only field is an
        // allocation pointer is a built box, and that pointer is
        // the data pointer. A one-field aggregate holding any
        // other value holds the pointee itself inline — the
        // shape the panic-cleanup and thread-join models
        // fabricate for a caught payload, and the shape an
        // aggregate-built sized box has — so the data pointer
        // denotes that field's slot and the walk stops there:
        // descending further would name a position inside the
        // payload, not the payload. Any other aggregate is a
        // pointer wrapper (`Unique`, `NonNull`, an
        // aggregate-built `Box` with its `Unique` at field 0
        // beside the allocator field): follow its field 0 until
        // the walk reaches the pointer itself, or a value stored
        // inline at the position the walk reached. An upcast or
        // slice layer restarts the walk at the value it denotes,
        // which is a self-contained value in this model.
        let mut root = base.clone();
        let mut cur = base.clone();
        let mut path: Vec<RefProj> = Vec::new();
        loop {
            // The aggregate forms the walk descends, as a field
            // list: an ADT value or a tuple value.
            let fields = match &cur {
                Value::Enum { fields, .. } if !fields.is_empty() => Some(fields.clone()),
                Value::Tuple(items) if !items.is_empty() => Some(items.clone()),
                _ => None,
            };
            if let Some(fields) = fields {
                if path.is_empty() && fields.len() == 1 {
                    match &fields[0] {
                        // A built box: its only field is the
                        // allocation pointer, which is the data
                        // pointer itself.
                        Value::Ref(RefTarget::Alloc { .. }) => {
                            return fields[0].clone();
                        }
                        // An upcast layer sits in the box: keep
                        // walking from the value it denotes.
                        Value::DynRef { .. } | Value::FatRef { .. } => {
                            cur = fields[0].clone();
                            continue;
                        }
                        // An inline pointee: the field is the
                        // payload itself, so the data pointer
                        // denotes that field's slot in the base.
                        _ => {
                            return Value::Ref(RefTarget::Value(
                                Box::new(root),
                                vec![RefProj::Field(0)],
                            ));
                        }
                    }
                }
                path.push(RefProj::Field(0));
                cur = fields[0].clone();
                continue;
            }
            match cur {
                Value::DynRef { base, .. } | Value::FatRef { base, .. } => {
                    root = (*base).clone();
                    cur = (*base).clone();
                    path.clear();
                }
                Value::Ref(_) => return cur,
                other => {
                    // The pointee is stored inline in the base
                    // value (an aggregate-shaped box): the data
                    // pointer denotes the position the walk
                    // reached inside that value.
                    return if path.is_empty() {
                        other
                    } else {
                        Value::Ref(RefTarget::Value(Box::new(root), path))
                    };
                }
            }
        }
    }
}

/// Whether `value` has the shape of a value of type `ty`, for the
/// shapes the copy machinery must tell apart: scalars directly,
/// tuples and arrays element by element, ADT values as variant
/// aggregates, references as resolved pointers. Anything
/// unrecognised does not fit, so callers fall back to treating
/// the value by its own shape.
/// Whether `ty` is a `MaybeUninit` union. A `MaybeUninit`
/// value's canonical form is the union form -- a one-field
/// `Enum` holding the payload -- and the payload itself may be
/// uninitialized: uninitialized content is this type's ordinary
/// content, not an unwritten place. The places that move
/// `MaybeUninit` values therefore judge them by this type (see
/// `normalize_for_ty`, `exec_return` and
/// `exec_copy_nonoverlapping`), never by whether the payload
/// happens to be initialized.
pub(crate) fn is_maybe_uninit_ty(ty: &Ty) -> bool {
    matches!(
        ty,
        Ty::Adt(name)
            if name.starts_with("std::mem::MaybeUninit")
                || name.starts_with("core::mem::MaybeUninit")
    )
}

/// The canonical union form of a `MaybeUninit` element value:
/// storage read for a `MaybeUninit` place holds the payload in
/// whatever form it was stored (the union form itself, the bare
/// payload a byte-wise write left, or the uninitialized
/// marker); the value of the `MaybeUninit` place is the union
/// value over that content.
pub(crate) fn maybe_uninit_form(value: Value) -> Value {
    match &value {
        Value::Enum { variant: 0, fields } if fields.len() == 1 => value,
        _ => Value::Enum {
            variant: 0,
            fields: vec![value],
        },
    }
}

pub(crate) fn value_fits_ty(value: &Value, ty: &Ty) -> bool {
    match (value, ty) {
        (Value::Unit, Ty::Unit) => true,
        (Value::Bool(_), Ty::Bool) => true,
        (Value::Int(_), Ty::Int(_)) => true,
        (Value::Uint(_), Ty::Uint(_)) => true,
        (Value::Float(_), Ty::Float(_)) => true,
        (Value::Float128(_), Ty::Float(_)) => true,
        (Value::Tuple(items), Ty::Tuple(tys)) => {
            items.len() == tys.len()
                && items
                    .iter()
                    .zip(tys.iter())
                    .all(|(v, t)| value_fits_ty(v, t))
        }
        (Value::Tuple(items), Ty::Array(elem, n)) => {
            items.len() as u64 == *n
                && items.iter().all(|v| value_fits_ty(v, elem))
        }
        (Value::Bytes(b), Ty::Array(elem, n)) => {
            matches!(&**elem, Ty::Uint(UintTy::U8)) && b.len() as u64 == *n
        }
        (Value::Enum { .. }, Ty::Adt(_)) => true,
        (Value::Str(_), Ty::Str) => true,
        // A string value is the value model's representation of
        // the `String` ADT itself (the owned buffer's contents,
        // with no separate aggregate): a `Str` value under an
        // ADT-typed position is one `String` element, not a byte
        // sequence to index into. No other ADT is represented by
        // a bare `Str`, so the arm cannot bless a value of the
        // wrong type in a well-typed program.
        (Value::Str(_), Ty::Adt(_)) => true,
        // The same representation serves an `&str` value stored
        // in an aggregate: the element is the string data,
        // re-formed as a reference by the declared type on
        // ordinary reads.
        (Value::Str(_), Ty::Ref(pointee)) if matches!(&**pointee, Ty::Str) => {
            true
        }
        // The unsized byte-string ADT pointees share that
        // representation: a UTF-8 `&OsStr` / `&Path` value is
        // the string data itself in this model (its non-UTF-8
        // form is a `FatRef`, which the reference arm below
        // covers), so a `Str` value under a reference to one
        // of those types is one element, not a byte sequence
        // to index into. Without this arm the copy machinery
        // judged a single-element `&OsStr` source by shape
        // alone and read its first byte as the element (the
        // `Vec<&OsStr>` sort failure pinned on #513).
        (Value::Str(_), Ty::Ref(pointee)) => match &**pointee {
            Ty::Adt(name) => {
                name == "std::ffi::OsStr" || name == "std::path::Path"
            }
            _ => false,
        },
        (Value::Ref(_) | Value::FatRef { .. } | Value::DynRef { .. }, Ty::Ref(_)) => {
            true
        }
        (Value::FnPtr(_), Ty::FnPtr) => true,
        (Value::FnPtr(_), Ty::FnDef(_)) => true,
        (Value::Closure { .. }, Ty::Closure(..)) => true,
        (Value::Coroutine { .. }, Ty::Coroutine(_)) => true,
        _ => false,
    }
}


/// A vtable's identity record, held in the address-keyed
/// vtable side table (see the `vtable_templates` field on
/// the interpreter): what a `dyn` value flattened to a
/// metadata word must recover when the word — the vtable's
/// real address in the const region — is all a later
/// construction holds. Mirrors `ir::VTableIdentity`, keyed
/// by address instead of by identity number, plus the
/// records of (concrete, traits) pairs no conversion
/// identity covers, registered when such a value flattens.
/// The first destructor body a drop plan names, walking the
/// plan's sequencing and projection structure: the function a
/// vtable's drop word denotes. `None` when the plan names no
/// destructor call (a trivial or purely structural plan).
fn first_dtor_call(plan: &crate::ir::DropPlan) -> Option<&str> {
    use crate::ir::DropPlan;
    match plan {
        DropPlan::CallDtor { func } | DropPlan::GuardDtor { func } => Some(func),
        DropPlan::Seq(plans) => plans.iter().find_map(first_dtor_call),
        DropPlan::At { plan, .. }
        | DropPlan::AlignedTemp { plan }
        | DropPlan::Each { elem: plan }
        | DropPlan::OptionIntoIter { elem: plan }
        | DropPlan::ArrayIntoIter { elem: plan } => first_dtor_call(plan),
        _ => None,
    }
}

/// The vtable address the default panic-hook marker carries:
/// a sentinel no const-region carve can produce (the region
/// bases sit far below the top of the address space), resolved
/// to its identity record by `vtable_template_at`. The hook
/// markers are interpreter fabrications with no guest vtable;
/// the sentinel keeps them recognisable to the pure predicates
/// that inspect hook values without an interpreter at hand.
pub(crate) const DEFAULT_HOOK_VTABLE: u64 = u64::MAX - 15;

/// The vtable address an `update_hook` marker carries; see
/// [`DEFAULT_HOOK_VTABLE`].
pub(crate) const UPDATED_HOOK_VTABLE: u64 = u64::MAX - 31;

/// The vtable address of the trait object the `Formatter`
/// field projection synthesises for a captured formatter's
/// `buf` field: another interpreter fabrication with a fixed
/// identity, resolved by `vtable_template_at` like the hook
/// sentinels.
pub(crate) const FORMATTER_VTABLE: u64 = u64::MAX - 47;

#[derive(Clone)]
pub(crate) struct VtableTemplate {
    pub concrete: String,
    pub traits: Vec<String>,
    pub glue: Option<crate::ir::DropGlue>,
    pub type_id: Option<(u64, u64)>,
    pub vtable_methods: Vec<String>,
}

/// Whether a held vtable record can serve an incoming
/// formation's template: the two records name the same
/// vtable only when nothing they both name disagrees.
/// The method table is the vtable — two different ones
/// are two vtables, however the (concrete type, bounds)
/// pair is spelled — while a side that names no methods
/// (a formation site the driver resolved no vtable for)
/// is compatible with either and merges into the held
/// record (see `merge_vtable_template`). A `TypeId` both
/// sides name must agree: it names the concrete type
/// exactly, where the rendered tag erases regions.
fn vtable_records_compatible(
    held_type_id: Option<(u64, u64)>,
    held_methods: &[String],
    incoming: &VtableTemplate,
) -> bool {
    if let (Some(a), Some(b)) = (held_type_id, incoming.type_id) {
        if a != b {
            return false;
        }
    }
    held_methods.is_empty()
        || incoming.vtable_methods.is_empty()
        || held_methods == incoming.vtable_methods.as_slice()
}

/// The stride between neighbouring function slots in the
/// code range: wide enough to leave room for a function's
/// code image below the next function's slot (see
/// `fn_code_deref` in `interp/memory.rs`), narrowed when the
/// name count would overflow the range.
pub(crate) fn code_slot_stride(count: u64) -> u64 {
    if count.saturating_mul(0x1_0000) <= crate::interp::guestmem::CODE_LEN {
        0x1_0000
    } else {
        0x1000
    }
}

/// The code-address table of a set of function names: each
/// name's slot in the unmapped code range, assigned in sorted
/// name order at [`code_slot_stride`] intervals from the code
/// base. One assignment shared by the converter (over the
/// source program's instance names, recorded on the converted
/// program) and the interpreter (over a hand-built program's
/// own function names), so a function pointer value denotes
/// the same address whichever side formed it.
pub(crate) fn code_address_table(
    names: &[String],
) -> sparagmos_mir::FastMap<String, u64> {
    let mut sorted: Vec<&String> = names.iter().collect();
    sorted.sort();
    sorted.dedup();
    let stride = code_slot_stride(sorted.len() as u64);
    sorted
        .iter()
        .enumerate()
        .map(|(i, name)| {
            (
                (*name).clone(),
                crate::interp::guestmem::CODE_BASE + (i as u64) * stride,
            )
        })
        .collect()
}

impl<'a> Interpreter<'a> {
    /// The code-region address of a function value's target:
    /// the slot `init_address_space` assigned, or — for a
    /// function the program holds no converted body for (a
    /// hook or callback value named only as data, whose
    /// address a guest can still expose) — a fresh slot past
    /// the assigned ones, memoised in the same side tables so
    /// the address is stable for the run and `from_ptr`
    /// recovers the name from it.
    pub(crate) fn fn_address(&self, name: &str) -> u64 {
        if let Some(a) = self.fn_addrs.borrow().get(name) {
            return *a;
        }
        let stride = self.fn_slot_stride();
        let idx = self.fn_addrs.borrow().len() as u64;
        let addr = crate::interp::guestmem::CODE_BASE + idx * stride;
        self.fn_addrs
            .borrow_mut()
            .insert(name.to_string(), addr);
        self.fn_by_addr
            .borrow_mut()
            .insert(addr, name.to_string());
        addr
    }
}


impl<'a> Interpreter<'a> {
    /// The const-region address of the vtable identity `id`,
    /// assigning it (and registering its identity record in
    /// the side table) on first demand. The block holds the
    /// vtable's words: drop glue, size, align, then one word
    /// per method — the layout the M1-5 const encoder fills;
    /// this increment assigns the address and keeps the
    /// record in the side table.
    pub(crate) fn vtable_address_for(&self, id: u64) -> u64 {
        if let Some(a) = self.vtable_addrs.borrow().get(&id) {
            return *a;
        }
        let identity = self.program().vtable_identities.get(&id).cloned();
        let words = match &identity {
            Some(i) => 3 + i.vtable_methods.len(),
            None => 3,
        };
        let addr = {
            let mut mem = self.memory.borrow_mut();
            mem.alloc_const((words as u64) * 8, 8)
                .or_else(|| mem.alloc((words as u64) * 8, 8))
                .expect("guest address space exhausted for a vtable")
        };
        self.vtable_addrs.borrow_mut().insert(id, addr);
        self.vtable_ids.borrow_mut().insert(addr, id);
        if let Some(i) = identity {
            let template = VtableTemplate {
                concrete: i.concrete,
                traits: i.traits,
                glue: i.glue,
                type_id: i.type_id,
                vtable_methods: i.vtable_methods,
            };
            self.vtable_templates
                .borrow_mut()
                .insert(addr, template.clone());
            self.fill_vtable_words(addr, &template);
        }
        addr
    }

    /// The vtable word of a `dyn` pointer value: the
    /// const-region address [`Self::vtable_address_for_pair`]
    /// assigns its (concrete type, trait set) pair. This is
    /// the word the pointer flattens to -- the word a guest
    /// reads back through a transmute or a raw load -- and
    /// therefore the word the wide-pointer comparison in
    /// `eval_binary` orders by. `None` for a value that is
    /// not a `dyn` pointer.
    pub(crate) fn dyn_vtable_word(&self, value: &Value) -> Option<u128> {
        let Value::DynRef { vtable, .. } = value else {
            return None;
        };
        Some(u128::from(*vtable))
    }

    /// The const-region address of the vtable serving
    /// (`concrete`, `traits`): the recorded identity's
    /// address when the conversion recorded a compatible
    /// one for the pair (its record is authoritative), else
    /// the address a previous flattening of the same pair
    /// carved, else a fresh block whose identity record is
    /// the flattening value's own. The pair alone does not
    /// identify a vtable — the rendered concrete tag
    /// erases the regions distinguishing two impls of one
    /// trait for region variants of one type — so a held
    /// record serves a formation only when the two records
    /// do not disagree on anything they both name (see
    /// `vtable_records_compatible`).
    pub(crate) fn vtable_address_for_pair(
        &self,
        concrete: &str,
        traits: &[String],
        template: VtableTemplate,
    ) -> u64 {
        // Among the recorded identities for the pair, only
        // a compatible one names this formation's vtable
        // (see `vtable_records_compatible`): prefer one
        // carrying a method table, else an unresolved one.
        let found = {
            let mut resolved: Option<u64> = None;
            let mut unresolved: Option<u64> = None;
            for (id, i) in self.program().vtable_identities.iter() {
                if i.concrete != concrete || i.traits != traits {
                    continue;
                }
                if !vtable_records_compatible(i.type_id, &i.vtable_methods, &template) {
                    continue;
                }
                if i.vtable_methods.is_empty() {
                    unresolved.get_or_insert(*id);
                } else {
                    resolved.get_or_insert(*id);
                }
            }
            resolved.or(unresolved)
        };
        if let Some(id) = found {
            let addr = self.vtable_address_for(id);
            self.merge_vtable_template(addr, &template);
            return addr;
        }
        {
            let templates = self.vtable_templates.borrow();
            for (addr, t) in templates.iter() {
                if t.concrete == concrete
                    && t.traits == traits
                    && vtable_records_compatible(
                        t.type_id,
                        &t.vtable_methods,
                        &template,
                    )
                {
                    let addr = *addr;
                    drop(templates);
                    self.merge_vtable_template(addr, &template);
                    return addr;
                }
            }
        }
        let words = 3 + template.vtable_methods.len();
        let addr = {
            let mut mem = self.memory.borrow_mut();
            mem.alloc_const((words as u64) * 8, 8)
                .or_else(|| mem.alloc((words as u64) * 8, 8))
                .expect("guest address space exhausted for a vtable")
        };
        self.vtable_templates
            .borrow_mut()
            .insert(addr, template.clone());
        self.fill_vtable_words(addr, &template);
        addr
    }

    /// The identity record a vtable address names, if any.
    /// The two panic-hook sentinel addresses resolve to their
    /// fabricated records.
    pub(crate) fn vtable_template_at(&self, addr: u64) -> Option<VtableTemplate> {
        match addr {
            DEFAULT_HOOK_VTABLE => {
                return Some(VtableTemplate {
                    concrete: "std::panic::default_hook".to_string(),
                    traits: vec![
                        "std::ops::Fn".to_string(),
                        "std::marker::Send".to_string(),
                        "std::marker::Sync".to_string(),
                    ],
                    glue: None,
                    type_id: None,
                    vtable_methods: Vec::new(),
                });
            }
            FORMATTER_VTABLE => {
                return Some(VtableTemplate {
                    concrete: "core::fmt::Formatter".to_string(),
                    traits: vec!["std::fmt::Write".to_string()],
                    glue: None,
                    type_id: None,
                    vtable_methods: Vec::new(),
                });
            }
            UPDATED_HOOK_VTABLE => {
                return Some(VtableTemplate {
                    concrete: super::call::UPDATED_HOOK_CONCRETE.to_string(),
                    traits: vec![
                        "std::ops::Fn".to_string(),
                        "std::marker::Send".to_string(),
                        "std::marker::Sync".to_string(),
                    ],
                    glue: None,
                    type_id: None,
                    vtable_methods: Vec::new(),
                });
            }
            _ => {}
        }
        self.vtable_templates.borrow().get(&addr).cloned()
    }

    /// The identity record of a `dyn` value's vtable, resolved
    /// through the side table at the value's vtable address.
    pub(crate) fn dyn_template(&self, value: &Value) -> Option<VtableTemplate> {
        let Value::DynRef { vtable, .. } = value else {
            return None;
        };
        self.vtable_template_at(*vtable)
    }

    /// A `dyn` value over `base` for the identity `template`
    /// records: the value carries the address of the pair's
    /// vtable block, and the record lives in the side table at
    /// that address.
    pub(crate) fn dyn_ref_with(&self, base: Value, template: VtableTemplate) -> Value {
        let concrete = template.concrete.clone();
        let traits = template.traits.clone();
        let vtable = self.vtable_address_for_pair(&concrete, &traits, template);
        Value::DynRef {
            base: Box::new(base),
            vtable,
        }
    }

    /// Merge a formation site's identity record into the
    /// record a vtable address already holds: a field the
    /// held record could not name (a `TypeId` the recorded
    /// identity lacks, a method list one site resolved and
    /// another did not) is filled from the incoming record, so
    /// the one vtable for a (concrete type, bounds) pair
    /// carries the union of what its formation sites knew —
    /// the fields are properties of the vtable, not of the
    /// site that happened to form a pointer to it. The block's
    /// words are rewritten from the merged record.
    fn merge_vtable_template(&self, addr: u64, incoming: &VtableTemplate) {
        let merged = {
            let mut templates = self.vtable_templates.borrow_mut();
            let Some(t) = templates.get_mut(&addr) else {
                return;
            };
            if t.type_id.is_none() {
                t.type_id = incoming.type_id;
            }
            if t.vtable_methods.is_empty() {
                t.vtable_methods = incoming.vtable_methods.clone();
            }
            if t.glue.is_none() {
                t.glue = incoming.glue.clone();
            }
            t.clone()
        };
        self.fill_vtable_words(addr, &merged);
    }

    /// Encode a vtable's words into its const-region block:
    /// word 0 is the drop function's code address (the first
    /// destructor call the identity's glue plan names, or zero
    /// when the plan names none — the interpreter's own drop
    /// path consults the side table's plan, never the word),
    /// then the concrete type's size and alignment, then one
    /// code address per method, in the platform's vtable
    /// layout. The interpreter's dispatch decisions read the
    /// side table; the words are what a guest that reads the
    /// vtable (a `size_of_val` over the header, a transmuted
    /// word) observes.
    pub(crate) fn fill_vtable_words(&self, addr: u64, template: &VtableTemplate) {
        let (size, align) = self
            .layout_of(&template.concrete)
            .map(|(s, a)| (s as u64, a as u64))
            .unwrap_or((0, 0));
        let mut words: Vec<u64> = vec![0, size, align];
        if let Some(glue) = &template.glue {
            if let Some(func) = first_dtor_call(&glue.root) {
                words[0] = self.fn_address(func);
            }
        }
        for method in &template.vtable_methods {
            words.push(self.fn_address(method));
        }
        let mut bytes = Vec::with_capacity(words.len() * 8);
        for w in &words {
            bytes.extend_from_slice(&w.to_le_bytes());
        }
        let _ = self.memory.borrow_mut().write_bytes(addr, &bytes);
    }

    /// The stride of the code-range slots
    /// [`Self::init_address_space`] assigned: every
    /// function's slot spans this many bytes, and a code
    /// address's in-slot displacement is below it.
    pub(crate) fn fn_slot_stride(&self) -> u64 {
        let count = if self.program().fn_addrs.is_empty() {
            self.program().functions.len()
        } else {
            self.program().fn_addrs.len()
        };
        code_slot_stride(count as u64)
    }

    /// The function instance name a code address denotes, when
    /// the address is one the run has assigned (a program slot
    /// or an appended slot for a name with no converted body).
    pub(crate) fn fn_name_at(&self, addr: u64) -> Option<String> {
        self.fn_by_addr.borrow().get(&addr).cloned()
    }

    /// The name a call through a code address resolves to: the
    /// registered instance name, or the address's display form
    /// when the address is not one the run assigned (a
    /// guest-forged pointer: the call machinery then reports
    /// that form as the unknown function it is).
    pub(crate) fn fn_name_or_display(&self, addr: u64) -> String {
        self.fn_name_at(addr)
            .unwrap_or_else(|| format!("<fn @{addr:#x}>"))
    }

    /// The pointer value an integer address denotes: the
    /// pointer into the storage the address belongs to (see
    /// `resolve_address` in `interp/memory.rs`), the model's
    /// vtable-pointer form for a vtable's address, or an
    /// address-only pointer for an address no storage owns.
    /// Zero is such an address: it materialises as the
    /// address-only pointer carrying the word 0, not as the
    /// null pointer — the two forms are distinct in this
    /// model (equality equates them), the null form comes
    /// only from null constructions, and a zero word can
    /// carry a meaning of its own (a zero-sized slice
    /// iterator's end pointer stores its terminal index in
    /// the word). The byte-model replacement for the
    /// exposure registries: the integer IS the address, so
    /// materialising a pointer from it needs no record of
    /// its exposure — a pointer -> integer -> pointer round
    /// trip recovers the pointer into the same storage
    /// because the address never stopped denoting it.
    pub(crate) fn ptr_from_address(&self, frames: &[Frame], addr: u64) -> Value {
        // A vtable address materialises as the address itself:
        // the block it denotes is the vtable's const-region
        // allocation, and the side table at that address holds
        // its identity for the consumers that need it.
        if self.vtable_ids.borrow().contains_key(&addr) {
            return Value::Ref(RefTarget::Address(addr));
        }
        match self.resolve_address(frames, addr) {
            Some(Resolved::Place {
                frame_pos,
                local,
                projection,
            }) => match frames.get(frame_pos) {
                Some(frame) => Value::Ref(RefTarget::Place {
                    frame: frame.id,
                    local,
                    projection,
                }),
                None => Value::Ref(RefTarget::Address(addr)),
            },
            Some(Resolved::Static { name, projection }) => {
                Value::Ref(RefTarget::Static { name, projection })
            }
            Some(Resolved::Alloc { id, projection }) => {
                Value::Ref(RefTarget::Alloc { id, projection })
            }
            Some(Resolved::Value(v, projection)) => {
                Value::Ref(RefTarget::Value(Box::new(v), projection))
            }
            None => Value::Ref(RefTarget::Address(addr)),
        }
    }
}
