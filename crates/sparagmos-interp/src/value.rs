//! The interpreter's value model.
//!
//! Scalars are stored widened (`i128` / `u128`); the declared width
//! and signedness of a place are applied from its [`crate::ir::Ty`]
//! when the value is written (see `normalize_for_ty` in `interp`).
//!
//! Composite and reference values (added for the print/format path):
//!
//! - [`Value::Str`] is the string data of `str` / `String` values and
//!   of `&str` values. The driver materialises `&str` constants to
//!   `ConstValue::Str`, so a string constant *is* this value; taking a
//!   reference to a place holding one yields a [`Value::Ref`] as usual.
//! - [`Value::Bytes`] is raw byte data: byte-array constants such as
//!   the `&[u8; N]` pieces template that `core::fmt` passes to
//!   `Arguments::new`.
//! - [`Value::ErasedBlock`] is a type-erased constant allocation: the
//!   bytes and provenance relocations of a constant whose reference
//!   declares a zero-sized pointee, preserved exactly until a pointer
//!   cast materialises the block into the cast target's type.
//! - [`Value::Ref`] is a reference (or raw pointer) resolved at
//!   creation time to the frame, local and constant projection it
//!   points at. Frames carry unique ids so a reference stays valid
//!   while its frame is on the stack, across calls in both
//!   directions. The stored projection never contains a `Deref` step:
//!   dereferences are followed eagerly when the reference is created.
//! - [`Value::FatRef`] is a fat pointer: a base value plus the slice
//!   length metadata that `PtrMetadata` reads. The base is the
//!   [`Value::Ref`] of an array place (from an unsizing cast) or the
//!   aggregate value itself (from a slice constant).
//! - [`Value::DynRef`] is a fat pointer to a `dyn Trait` value: a
//!   base value plus the vtable identity (concrete type name and
//!   trait bounds). A method call through it resolves the concrete
//!   type's impl body in the program — the vtable lookup, with the
//!   (concrete type, trait) pair standing in for the vtable pointer
//!   the driver does not materialise.
//! - [`Value::Enum`] is every ADT aggregate: structs use variant 0,
//!   enums carry their variant index. Field projections read
//!   `fields`, `Downcast` checks the variant, `Discriminant` reads it.
//! - [`Value::FmtArg`] is one `core::fmt::rt::Argument`: the reference
//!   handed to a `new_display` / `new_debug` / ... constructor, the
//!   formatting trait it selects, and the pointee type tag. Like the
//!   real `format_args!`, the pointee is read through the reference
//!   when the arguments are formatted, not when the argument is
//!   built. The formatter function pointer of the real type cannot
//!   exist here (its target is std code with no converted body), so
//!   the trait + type tag pair stands in for it; that pair is exactly
//!   what the formatter dispatch in core keys on.
//! - [`Value::FmtCount`] is an `rt::Argument` built by
//!   `Argument::from_usize`: a width/precision count, not a value.
//! - [`Value::FnPtr`] is a function item or function pointer value:
//!   the name of the target function in the program. Function items
//!   are zero-sized in rustc MIR and reifying one into a function
//!   pointer does not change the value, so both share this form.
//! - [`Value::Closure`] is a closure value: the closure body's name
//!   plus the captured environment in field order. A closure body
//!   receives a reference to this value as its first argument and
//!   reads its captures through field projections on it, exactly as
//!   it reads `(*env).<field>` in rustc MIR.
//!
//! - [`Value::Coroutine`] is a coroutine state object (the value of
//!   a future / generator): a state discriminant plus two storage
//!   areas the coroutine transform addresses separately. `fields`
//!   is the upvar storage - the captures the creation aggregate
//!   stored - addressed by field projections with no preceding
//!   downcast, in any state. `saved` holds one field vector per
//!   state, addressed by field projections through a downcast to
//!   that state: the body writes a state's fields through its
//!   downcast *before* the discriminant is set to that state, and
//!   setting the discriminant never clears either storage. State
//!   0 is the exception: the unresumed state's fields ARE the
//!   upvars, so a downcast to state 0 addresses `fields` too. The two
//!   areas are distinct even where their indices coincide (an
//!   async block's upvar at field 0 and its first saved field at
//!   (state, 0) are different slots); whenever a value lives in
//!   both, the transform moves it with an explicit copy.
//!
//! - [`Value::PanicPayload`] is a raw panic payload in flight: the
//!   value the panic runtime hands to `catch_unwind`'s catch
//!   function as a `*mut u8`. It exists only between the
//!   `catch_unwind` intrinsic (which produces it when the tried
//!   function panics) and `std::panicking::catch_unwind::cleanup`
//!   (which boxes it into a [`Value::DynRef`], the model's
//!   `Box<dyn Any + Send>`).
//!
//! - [`Value::FmtArguments`] is a built `std::fmt::Arguments` value:
//!   either a plain string (`from_str`) or a pieces template plus the
//!   snapshot of its argument array (`Arguments::new`).

use std::fmt;

use crate::ir::Ty;

/// One step of a resolved reference target. Indices are constants:
/// an `Index` projection through a local is evaluated against the
/// frame that syntactically contains the place when the reference is
/// created, which is the only frame it can refer to.
#[derive(Clone, Debug, PartialEq)]
pub enum RefProj {
    Field(usize),
    /// The length slot of a vector value: the position a
    /// reference to a `Vec`'s `len` field denotes (`&mut vec.len`
    /// — the reference `Vec::extend_with` hands its
    /// `SetLenOnDrop` guard, which writes the final length
    /// through it when it drops). The value model holds a
    /// vector as its element list, so the slot is not storage
    /// inside the value: reading the step answers the declared
    /// length, and writing it applies the `Vec::set_len`
    /// storage change to the vector value the preceding steps
    /// denote (see `assign_projected`). The step only ever
    /// appears as the last step of a target's projection:
    /// nothing projects through a `usize`.
    VecLen,
    /// A field access on a union value (the resolved form of
    /// `ProjectionElem::UnionField`): reading reinterprets the
    /// held field's bits as field `idx`'s type, through the
    /// scalar shapes of union table `table`.
    UnionField { idx: usize, table: usize },
    Index(usize),
    Downcast(u32),
    /// A sub-slice of the value's element sequence, resolved to
    /// an absolute offset and element count against the base
    /// value's length at resolution time. Reads materialise the
    /// sub-sequence; writes navigate into it element-wise.
    Subslice { offset: usize, len: usize },
    /// A byte displacement from the position the preceding steps
    /// denote, produced by pointer arithmetic (`BinaryOp::Offset`,
    /// the `arith_offset` intrinsic) whose result does not coincide
    /// with a structural position in the value tree — a `byte_add`
    /// into the middle of a scalar's or struct's storage is the
    /// canonical case. The step faithfully denotes the position (it
    /// participates in pointer identity and in further offsets,
    /// which accumulate). Reading or writing through it resolves
    /// through the interpreter's byte view of the target value's
    /// storage when the target is a place or static whose declared
    /// type and recorded field layouts determine the position's
    /// byte exactly; where they do not, the access is an explicit
    /// error at the use site. A zero displacement never appears;
    /// offset evaluation absorbs or drops it.
    ByteOffset(i128),
    /// The denomination a dereference recorded for the
    /// steps that follow it: those steps price
    /// through this type (the dereference's pointee), not
    /// through the type of the storage the target's root names,
    /// because the pointer's formation regrouped the storage's
    /// elements under the pointee's shape (a `[[u8; 3]; 2]`
    /// storage ranged over as `[[u8; 2]]`). The step does not
    /// move the position: it names the type of the value the
    /// preceding steps denote, and the byte view prices the
    /// steps after it through that type (see
    /// `Interpreter::view_span`). It is recorded only where the
    /// two denominations provably differ (see
    /// `Interpreter::denominate_fat_deref`); structural
    /// projections skip it, keeping the birth reading they have
    /// today for the consumers the byte view does not judge.
    View(Ty),
}

/// Where a [`Value::Ref`] points.
#[derive(Clone, Debug, PartialEq)]
pub enum RefTarget {
    /// A place in a live frame, identified by the frame's unique id.
    Place {
        frame: u64,
        local: usize,
        projection: Vec<RefProj>,
    },
    /// An immutable constant aggregate (the base of a constant slice
    /// or array), projected by the stored projection: the target is
    /// the sub-value of the aggregate the projection reaches (the
    /// projection is applied when the reference is resolved, as for
    /// the other targets). An empty projection denotes the whole
    /// aggregate. Reads resolve against the stored value; writes
    /// through it are an error. The (aggregate, projection) pair is
    /// the pointer's identity, which is what lets a value target
    /// denote one element of the aggregate — the element pointers
    /// a `slice::Iter` value carries, for instance.
    Value(Box<Value>, Vec<RefProj>),
    /// A `static` item's program-level storage, identified by the
    /// static's program key. The interpreter holds one value per
    /// static (see `Interpreter`'s statics store), seeded from the
    /// static's initializer; reads copy out of the store and writes
    /// store back, so a write through any reference to the static
    /// is observed by every later read — the read-after-write
    /// consistency `static mut` and interior-mutable statics rely
    /// on. The stored projection never contains a `Deref` step, as
    /// for [`RefTarget::Place`].
    Static {
        name: String,
        projection: Vec<RefProj>,
    },
    /// A heap allocation's storage in the interpreter's
    /// program-level allocation store, identified by the
    /// allocation id a `Box` value carries as its single field.
    /// A box's pointee lives in the store, not inside the box
    /// aggregate, so copying or moving the box value (into a
    /// callee frame, a pattern scrutinee, a return slot) copies
    /// only the id — the pointer — and a reference to the pointee
    /// denotes `(id, projection)` here, never a place in the
    /// frame that happened to hold a copy of the box. That is
    /// what lets a pointee reference outlive the frame that
    /// formed it, exactly as a real heap pointer does. Reads and
    /// writes resolve against the store entry; the entry is
    /// removed when the owning box's drop glue completes.
    Alloc {
        id: u64,
        projection: Vec<RefProj>,
    },
    /// The null pointer: denotes no place and no value. Produced by
    /// `ptr::null` / `ptr::null_mut`; equal only to itself, and any
    /// dereference of it is an explicit error.
    Null,
    /// A pointer known only by its address: a null or dangling
    /// pointer constant (a `without_provenance` address, an empty
    /// allocation's buffer pointer). It denotes no readable place;
    /// address identity is its only observable property, and
    /// address 0 is the null address (equal to `Null`).
    Address(u64),
}

impl RefTarget {
    /// A reference to a whole constant aggregate value (an empty
    /// projection).
    pub fn value(value: Value) -> RefTarget {
        RefTarget::Value(Box::new(value), Vec::new())
    }

    pub fn place(frame: u64, local: usize, projection: Vec<RefProj>) -> RefTarget {
        RefTarget::Place {
            frame,
            local,
            projection,
        }
    }

    /// This target with one more projection step appended: the
    /// target denoting the sub-value the step reaches within
    /// the value this target denotes. `None` for the targets
    /// that denote no storage (the null and address-only
    /// pointers).
    pub fn projected(&self, step: RefProj) -> Option<RefTarget> {
        match self {
            RefTarget::Place {
                frame,
                local,
                projection,
            } => {
                let mut projection = projection.clone();
                projection.push(step);
                Some(RefTarget::Place {
                    frame: *frame,
                    local: *local,
                    projection,
                })
            }
            RefTarget::Value(value, projection) => {
                let mut projection = projection.clone();
                projection.push(step);
                Some(RefTarget::Value(value.clone(), projection))
            }
            RefTarget::Static { name, projection } => {
                let mut projection = projection.clone();
                projection.push(step);
                Some(RefTarget::Static {
                    name: name.clone(),
                    projection,
                })
            }
            RefTarget::Alloc { id, projection } => {
                let mut projection = projection.clone();
                projection.push(step);
                Some(RefTarget::Alloc {
                    id: *id,
                    projection,
                })
            }
            RefTarget::Null | RefTarget::Address(_) => None,
        }
    }
}

/// Which formatting trait an `rt::Argument` was built for; mirrors
/// the `new_*` constructor family in `core::fmt::rt`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FmtTrait {
    Display,
    Debug,
    /// `new_debug_noop`: formats as the empty string.
    DebugNoop,
    Octal,
    LowerHex,
    UpperHex,
    Pointer,
    Binary,
    LowerExp,
    UpperExp,
}

/// A built `std::fmt::Arguments` value.
#[derive(Clone, Debug, PartialEq)]
pub enum FmtArguments {
    /// `Arguments::from_str`: printed verbatim.
    Plain(String),
    /// `Arguments::new`: the encoded pieces template (see the parser
    /// in `builtins`) plus the argument values, snapshotted from the
    /// argument array when `new` runs, as the real call snapshots
    /// the array reference's elements.
    Template { template: Vec<u8>, args: Vec<Value> },
}

/// A guest panic's payload: the concrete value the panic carries
/// (the argument of `panic_any`, the message of a `panic!`), with
/// the rendered name of its concrete type — the same rendering
/// `builtins::ty_tag` produces for a generic argument, which is
/// what `dyn Any` downcasts compare against. The interpreter's
/// panic error carries one of these from the panic site to the
/// `catch_unwind` that observes it.
#[derive(Clone, Debug, PartialEq)]
pub struct PanicPayload {
    /// Rendered concrete type name, e.g. `&str`,
    /// `std::string::String`, `i32`.
    pub ty: String,
    /// The payload value itself.
    pub value: Box<Value>,
    /// The payload type's `TypeId` segments, when the raise
    /// recorded them (a `panic_any` call's generic arguments, or
    /// the segments of the `dyn Any` box a resumed payload was
    /// read out of): the box the payload is later rebuilt into
    /// carries them, so a downcast of the caught payload
    /// compares exactly. `None` for payloads the interpreter
    /// fabricates itself (a string panic, an allocation
    /// failure), whose types are region-free scalars and
    /// strings in practice.
    pub type_id: Option<(u64, u64)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// The slot was never written (or was moved out of).
    Uninit,
    Unit,
    Bool(bool),
    /// Signed integer, stored sign-extended to 128 bits.
    Int(i128),
    /// Unsigned integer (also `char`, stored as its code point).
    Uint(u128),
    /// A floating-point value, stored as `f64`. An `f32` value is
    /// stored as its exact `f64` widening; writes to an `f32` place
    /// round back (see `normalize_for_ty` in `interp`), and `f32`
    /// arithmetic rounds each result, which is exact for + - * / %
    /// by the double-rounding theorem (53 intermediate bits is more
    /// than twice 24).
    Float(f64),
    /// An `f128` value: the raw IEEE 754 binary128 bit pattern.
    /// Arithmetic on it is exact (see [`crate::f128`]); it is never
    /// rounded through `f64`.
    Float128(u128),
    /// A tuple, or an array (arrays ride as tuples of their elements;
    /// the length lives in the declared type).
    Tuple(Vec<Value>),
    /// String data: the value of `str`, `String` and `&str` places.
    Str(String),
    /// Raw bytes (byte-array constants, e.g. fmt pieces templates).
    Bytes(Vec<u8>),
    /// A type-erased constant allocation, not yet materialised
    /// into a type (see `crate::ir::Constant::ErasedAlloc`): the
    /// block's bytes verbatim, plus the values its provenance
    /// relocations decoded to. The block is the pointee's
    /// identity - two references to the same constant block are
    /// equal, as for [`RefTarget::Value`] snapshots - and the
    /// only operation on it is materialisation by a pointer
    /// cast (see `crate::ir::Rvalue::Materialize`); reading it
    /// as any other kind of value is an explicit error.
    ErasedBlock {
        bytes: Vec<Option<u8>>,
        relocs: Vec<(u32, Value)>,
    },
    /// A union value held as its storage bytes: the form a
    /// union takes once a write through one field must compose
    /// with bytes an earlier write through another field left
    /// behind (see `Interpreter::union_field_read` and the
    /// cross-field union write path in `interp`). Each entry
    /// is the byte the last write covering that offset stored,
    /// or `None` where no write has covered it (an
    /// uninitialised byte). A field read reinterprets the
    /// bytes through the field's scalar shape; a field write
    /// splices the written field's byte image over the prefix
    /// it covers. The vector's length is the widest span any
    /// conversion or write has accounted for so far; storage
    /// past it is uninitialised by definition. Unlike
    /// [`Value::ErasedBlock`] no relocations are recorded:
    /// pointer payloads round-trip through synthetic addresses
    /// exactly as they do for the aggregate union form (the
    /// scalar flattening path records the exposure).
    UnionBytes { bytes: Vec<Option<u8>> },
    /// A reference or raw pointer.
    Ref(RefTarget),
    /// A fat pointer (slice reference): base + element count.
    FatRef { base: Box<Value>, len: u128 },
    /// A fat pointer to a `dyn Trait` value: the data pointer plus
    /// the address of its vtable in the guest const region. The
    /// vtable's identity — the concrete type's name (matching the
    /// `Self` spelling of its impl method names in the program),
    /// the trait bounds the pointer was formed for, the concrete
    /// type's drop glue and `TypeId` segments, and the vtable's
    /// method instance names — lives in the interpreter's vtable
    /// side table keyed by that address (see
    /// `Interpreter::vtable_template_at`), and the vtable's words
    /// (drop function, size, align, method functions) are encoded
    /// in the const region at the address itself. `base` is the
    /// data pointer in the shape the sized value had: a
    /// [`Value::Ref`] for a reference coercion, a [`Value::FatRef`]
    /// for a slice pointee, the box aggregate itself for a `Box`
    /// coercion.
    DynRef {
        base: Box<Value>,
        /// The vtable's address in the guest const region.
        vtable: u64,
    },
    /// An ADT value: variant index + field values.
    Enum { variant: u32, fields: Vec<Value> },
    /// A `Vec` value whose declared length differs from the
    /// element list the value model materialises, in either
    /// direction. `elems` holds the stored elements. When `len`
    /// runs past them — the shape a `Vec::set_len` growth past
    /// the materialisation limit produces (the element list is
    /// stored value by value, so an astronomical length is not
    /// a value this model can hold element by element) — every
    /// slot from `elems.len()` up to `len` is uninitialised.
    /// When the stored elements run past `len` — the shape a
    /// length shrink (`set_len`, a length-slot write) produces —
    /// the tail past `len` is the vector's spare capacity: the
    /// slots keep their values and stay reachable as storage
    /// (through the buffer pointer, and as the slots the next
    /// append overwrites), but they are not elements: length
    /// questions, slice views, equality and the drop glue all
    /// stop at `len`, and the capacity the model reports is
    /// the storage extent, `max(len, elems.len())`. The
    /// unmaterialised slots behave exactly like the
    /// uninitialised slots a materialised `set_len` leaves:
    /// reading one is an uninitialised read, dropping one is a
    /// no-op, and only the length, the stored elements, and
    /// bounded prefixes of the whole are observable.
    ///
    /// `cap` is the storage extent the value accounts beyond
    /// what `len` and the stored list already imply: the
    /// capacity a `Vec::with_capacity` past the materialisation
    /// limit requested, which the value holds as accounted
    /// storage without holding it element by element. It is
    /// always at least `max(len, elems.len())` — every
    /// constructor and rewrite maintains that — so the storage
    /// extent (see `vec_stored_len`) is `cap` itself, and the
    /// slots from the stored end up to `cap` are spare
    /// capacity: reachable through the buffer pointer as
    /// uninitialised slots, exactly like the slots a
    /// materialised `with_capacity` holds. Without the record,
    /// a length shrink would collapse the reported capacity
    /// onto the new length and break the `len < capacity`
    /// invariant guest code relies on (the assertion inside
    /// `Vec::pop`, for one).
    SparseVec {
        elems: Vec<Value>,
        len: u128,
        cap: u128,
    },
    /// A `Vec<u8>` value (a byte vector) whose elements are
    /// held as one dense byte block instead of one [`Value`]
    /// per byte: the denomination a large byte buffer keeps
    /// across the return boundary (see
    /// `Interpreter::vec_from_real_form`), where the element
    /// form would cost one host `Value` (tens of bytes) per
    /// guest byte and every wholesale clone of the element
    /// list would copy that expansion. `bytes` holds the
    /// stored bytes: the elements `0..min(len, bytes.len())`.
    /// When `len` runs past the stored bytes -- the shape a
    /// `Vec::set_len` growth leaves -- the slots from
    /// `bytes.len()` up to `len` are uninitialised, exactly
    /// the slots a [`Value::SparseVec`]'s stored prefix
    /// leaves; when the stored bytes run past `len` (a length
    /// shrink), the tail is spare capacity, reachable as
    /// storage but not elements. `cap` is the storage extent
    /// the value accounts, under the same invariant as
    /// [`Value::SparseVec`]: always at least
    /// `max(len, bytes.len())`. Consumers that read elements
    /// borrow the block (a byte element is constructed as an
    /// integer on demand); only a consumer that genuinely
    /// needs the element form materialises it, under the
    /// standing materialisation limit. A byte has no drop
    /// glue, so the form's drop accounting is the length and
    /// capacity alone.
    ByteVec {
        bytes: Vec<u8>,
        len: u128,
        cap: u128,
    },
    /// A `core::fmt::rt::Argument` formatting a pointee.
    FmtArg {
        /// The reference passed to the `new_*` constructor.
        target: Box<Value>,
        trait_: FmtTrait,
        /// Rendered pointee type (the constructor's generic
        /// argument), e.g. `i32`, `&str`, `char`.
        ty: String,
    },
    /// An `rt::Argument` count (`Argument::from_usize`).
    FmtCount(u16),
    /// A built `std::fmt::Arguments`.
    FmtArguments(FmtArguments),
    /// A `core::fmt::Formatter` that captures what guest code
    /// writes: the id of its state in the interpreter's formatter
    /// table. A guest `Debug`/`Display` implementation body
    /// receives this value behind its `&mut Formatter` parameter
    /// when the fmt engine runs the body (see `builtins`); the
    /// `Formatter` methods are builtins that append to the
    /// captured buffer.
    Formatter(u64),
    /// A `core::fmt` builder under construction (`DebugList`,
    /// `DebugSet`, `DebugMap`, `DebugStruct`, `DebugTuple`): the
    /// id of its state in the interpreter's builder table. The
    /// builder methods are builtins over this handle, so no
    /// builder aggregate ever materializes.
    FmtBuilder(u64),
    /// A C variable argument list (`std::ffi::VaList`): the id of
    /// its state in the interpreter's va-list table. The state is
    /// the ordered tail arguments of one variadic call plus the
    /// cursor `va_arg` reads from; the platform `va_list` struct
    /// (register save areas and offsets) is not modelled, only
    /// the argument sequence it walks. Cloning a list (C
    /// `va_copy`) registers a second state with the same cursor,
    /// so the two advance independently.
    VaList(u64),
    /// A function item or function pointer value: the name of the
    /// target function in the program.
    /// A function pointer: the target's code address — a slot
    /// in the unmapped code range (see `guestmem::CODE_BASE`)
    /// that identifies the function instance. The interpreter's
    /// `fn_by_addr` side table resolves the address back to the
    /// instance name when a call (or a name-needing consumer)
    /// goes through it; equality and ordering are over the
    /// address itself, as on a real machine.
    FnPtr(u64),
    /// A closure value: the closure body's name plus the captured
    /// environment, in the field order of the closure aggregate.
    Closure { def: String, env: Vec<Value> },
    /// A coroutine state object: the state discriminant (0 =
    /// unresumed, then one per suspension point, then the returned
    /// and panicked states - the exact numbering is the coroutine
    /// layout's, read back by the body's entry `SwitchInt`), the
    /// upvar storage `fields`, and the per-state saved storage
    /// `saved` (indexed by state; entry 0 is never used - the
    /// unresumed state's fields are the upvars in `fields` - and
    /// states with no saved fields, including the returned and
    /// panicked states, hold an empty or absent vector). See the
    /// module docs for how this differs from [`Value::Enum`].
    Coroutine {
        variant: u32,
        fields: Vec<Value>,
        saved: Vec<Vec<Value>>,
    },
    /// A raw panic payload in flight between the `catch_unwind`
    /// intrinsic and `std::panicking::catch_unwind::cleanup` (see
    /// the module docs). Anywhere else the value is meaningless;
    /// operations on it are explicit errors.
    PanicPayload(PanicPayload),
    /// An array value built by `Rvalue::Repeat` whose element count
    /// is too large to materialise element by element (see
    /// `mir_convert::MAX_REPEAT_ELEMENTS`): every element is `elem`
    /// except the slots listed in `overrides`, which hold the value
    /// written through an index projection after the repeat was
    /// built. `len` is the element count. Reads answer from
    /// `overrides` first and fall back to `elem`; a write that
    /// stores a value bit-identical to `elem` removes the override
    /// instead of adding one, so the override list stays bounded by
    /// the number of distinct writes, never by `len`. This is the
    /// array analogue of [`Value::SparseVec`]: only the length, the
    /// repeated element, and the overridden slots are observable
    /// without materialising the whole, and operations that would
    /// need every element decline or materialise only when `len`
    /// is small enough to do so honestly.
    Repeated {
        elem: Box<Value>,
        len: u128,
        overrides: Vec<(u128, Value)>,
    },
}

impl Value {
    /// The element at `idx` of a [`Value::Repeated`] array: the
    /// override stored for that slot, or the repeated element.
    /// `None` when this value is not a repeated array or `idx` is
    /// out of bounds.
    pub fn repeated_at(&self, idx: u128) -> Option<Value> {
        match self {
            Value::Repeated { elem, len, overrides } => {
                if idx >= *len { return None; }
                Some(overrides.iter().find(|(i, _)| *i == idx).map_or_else(|| (**elem).clone(), |(_, v)| v.clone()))
            }
            _ => None,
        }
    }
    /// Store `value` at `idx` of a [`Value::Repeated`] array,
    /// keeping the override list canonical (a store of the repeated
    /// element itself drops any override for the slot).
    pub fn repeated_store(&mut self, idx: u128, value: Value) -> bool {
        match self {
            Value::Repeated { elem, len, overrides } => {
                if idx >= *len { return false; }
                overrides.retain(|(i, _)| *i != idx);
                if !value.bit_identical(elem) {
                    overrides.push((idx, value));
                }
                true
            }
            _ => false,
        }
    }
}

impl Value {
    pub fn kind_name(&self) -> &'static str {
        match self {
            Value::Uninit => "uninitialized",
            Value::Unit => "unit",
            Value::Bool(_) => "bool",
            Value::Int(_) => "signed integer",
            Value::Uint(_) => "unsigned integer",
            Value::Float(_) => "float",
            Value::Float128(_) => "f128",
            Value::Tuple(_) => "tuple",
            Value::Str(_) => "string",
            Value::Bytes(_) => "bytes",
            Value::ErasedBlock { .. } => "erased constant block",
            Value::UnionBytes { .. } => "union byte storage",
            Value::Ref(_) => "reference",
            Value::FatRef { .. } => "slice reference",
            Value::DynRef { .. } => "dyn reference",
            Value::Enum { .. } => "ADT value",
            Value::SparseVec { .. } => "vector value",
            Value::ByteVec { .. } => "vector value",
            Value::Repeated { .. } => "repeated array value",
            Value::FmtArg { .. } => "fmt argument",
            Value::FmtCount(_) => "fmt count",
            Value::FmtArguments(_) => "fmt arguments",
            Value::Formatter(_) => "fmt formatter",
            Value::FmtBuilder(_) => "fmt builder",
            Value::VaList(_) => "va list",
            Value::FnPtr(_) => "function pointer",
            Value::Closure { .. } => "closure",
            Value::Coroutine { .. } => "coroutine",
            Value::PanicPayload(_) => "panic payload",
        }
    }

    /// Whether two values are identical bit for bit: the
    /// derived `PartialEq` comparison, except that a float
    /// compares by its bit pattern, recursively through
    /// every aggregate that can hold one. The derived
    /// equality is the guest's `==`, under which a NaN is
    /// unequal to everything including itself (and -0.0
    /// equals 0.0), so it cannot witness that a value read
    /// back from storage is the very value that was
    /// snapshotted from it: a NaN read back from its own
    /// storage is bit-identical to the snapshot, while a
    /// -0.0 in storage is not the 0.0 a canonicalised
    /// snapshot may hold. Callers that need an identity
    /// witness rather than the guest's equality use this;
    /// everything else keeps `==`.
    pub fn bit_identical(&self, other: &Value) -> bool {
        fn elems_identical(a: &[Value], b: &[Value]) -> bool {
            a.len() == b.len()
                && a.iter().zip(b.iter()).all(|(x, y)| x.bit_identical(y))
        }
        match (self, other) {
            (Value::Float(a), Value::Float(b)) => a.to_bits() == b.to_bits(),
            (Value::Tuple(a), Value::Tuple(b)) => elems_identical(a, b),
            (
                Value::Enum { variant: va, fields: fa },
                Value::Enum { variant: vb, fields: fb },
            ) => va == vb && elems_identical(fa, fb),
            (
                Value::SparseVec { elems: ea, len: la, cap: ca },
                Value::SparseVec { elems: eb, len: lb, cap: cb },
            ) => la == lb && ca == cb && elems_identical(ea, eb),
            (
                Value::ByteVec { bytes: ba, len: la, cap: ca },
                Value::ByteVec { bytes: bb, len: lb, cap: cb },
            ) => la == lb && ca == cb && ba == bb,
            (
                Value::Repeated { elem: ea, len: la, overrides: oa },
                Value::Repeated { elem: eb, len: lb, overrides: ob },
            ) => {
                la == lb && ea.bit_identical(eb) && oa.len() == ob.len()
                    && oa.iter().all(|(i, v)| ob.iter().find(|(j, _)| j == i).is_some_and(|(_, w)| v.bit_identical(w)))
            }
            // A repeated array and a materialised tuple of the same
            // length are identical when every element is: compare
            // elementwise without materialising the repeated side
            // past the tuple's (already materialised) length.
            (Value::Repeated { .. }, Value::Tuple(items))
            | (Value::Tuple(items), Value::Repeated { .. }) => {
                let repeated = if matches!(self, Value::Repeated { .. }) { self } else { other };
                repeated.len() == Some(items.len() as u128)
                    && items.iter().enumerate().all(|(i, v)| repeated.repeated_at(i as u128).is_some_and(|w| v.bit_identical(&w)))
            }
            (
                Value::FatRef { base: ba, len: la },
                Value::FatRef { base: bb, len: lb },
            ) => la == lb && ba.bit_identical(bb),
            (
                Value::DynRef { base: ba, vtable: va },
                Value::DynRef { base: bb, vtable: vb },
            ) => va == vb && ba.bit_identical(bb),
            (
                Value::ErasedBlock { bytes: ba, relocs: ra },
                Value::ErasedBlock { bytes: bb, relocs: rb },
            ) => {
                ba == bb
                    && ra.len() == rb.len()
                    && ra.iter().zip(rb.iter()).all(|((oa, va), (ob, vb))| {
                        oa == ob && va.bit_identical(vb)
                    })
            }
            (
                Value::FmtArg { target: ta, trait_: tra, ty: tya },
                Value::FmtArg { target: tb, trait_: trb, ty: tyb },
            ) => tra == trb && tya == tyb && ta.bit_identical(tb),
            (
                Value::FmtArguments(FmtArguments::Template {
                    template: ta,
                    args: aa,
                }),
                Value::FmtArguments(FmtArguments::Template {
                    template: tb,
                    args: ab,
                }),
            ) => ta == tb && elems_identical(aa, ab),
            (
                Value::Closure { def: da, env: ea },
                Value::Closure { def: db, env: eb },
            ) => da == db && elems_identical(ea, eb),
            (
                Value::Coroutine { variant: va, fields: fa, saved: sa },
                Value::Coroutine { variant: vb, fields: fb, saved: sb },
            ) => {
                va == vb
                    && elems_identical(fa, fb)
                    && sa.len() == sb.len()
                    && sa.iter()
                        .zip(sb.iter())
                        .all(|(xa, xb)| elems_identical(xa, xb))
            }
            (Value::PanicPayload(pa), Value::PanicPayload(pb)) => {
                pa.ty == pb.ty && pa.value.bit_identical(&pb.value)
            }
            _ => self == other,
        }
    }

    /// View as a boolean, if this value is one.
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// The bit pattern used by `SwitchInt`: booleans as 0/1, integers
    /// as their stored pattern. Anything else cannot be switched on.
    pub fn switch_bits(&self) -> Option<u128> {
        match self {
            Value::Bool(b) => Some(*b as u128),
            Value::Int(v) => Some(*v as u128),
            Value::Uint(v) => Some(*v),
            _ => None,
        }
    }

    /// The unsigned integer formed by the first `width` bytes
    /// of a byte-form scalar, little-endian: the scalar of
    /// that width the string denotes when the string continues
    /// past it (a snapshot of an allocation from the scalar
    /// on, whose remaining bytes are the scalar's siblings).
    /// `None` when the string is shorter than the width or
    /// the width is no scalar width (1..=16 bytes).
    pub fn bytes_prefix_as_uint(&self, width: usize) -> Option<u128> {
        let Value::Bytes(bytes) = self else {
            return None;
        };
        if width == 0 || width > 16 || bytes.len() < width {
            return None;
        }
        let mut buf = [0u8; 16];
        buf[..width].copy_from_slice(&bytes[..width]);
        Some(u128::from_le_bytes(buf))
    }

    /// The signed integer formed by the first `width` bytes
    /// of a byte-form scalar: the little-endian fold
    /// sign-extended from `width`, the width the value was
    /// stored at. `None` under the same condition as
    /// [`Value::bytes_prefix_as_uint`].
    pub fn bytes_prefix_as_int(&self, width: usize) -> Option<i128> {
        let bits = self.bytes_prefix_as_uint(width)?;
        let shift = (128 - 8 * width) as u32;
        Some(((bits << shift) as i128) >> shift)
    }

    /// The unsigned integer a byte-form scalar denotes: the
    /// little-endian fold of its bytes. Exact when the length
    /// is one of the model's integer widths (1..=16 bytes): a
    /// scalar read out of byte-form storage (a constant
    /// allocation's pointee, above all) carries exactly its
    /// own width's bytes, in the little-endian order every
    /// other byte reading in the model uses. Any other length
    /// is no scalar's representation and answers `None`.
    pub fn bytes_as_uint(&self) -> Option<u128> {
        let Value::Bytes(bytes) = self else {
            return None;
        };
        self.bytes_prefix_as_uint(bytes.len())
    }

    /// The signed integer a byte-form scalar denotes: the
    /// little-endian fold sign-extended from the byte string's
    /// own length, the width the value was stored at. `None`
    /// under the same condition as [`Value::bytes_as_uint`].
    pub fn bytes_as_int(&self) -> Option<i128> {
        let Value::Bytes(bytes) = self else {
            return None;
        };
        self.bytes_prefix_as_int(bytes.len())
    }

    /// Number of elements of an aggregate/byte/string value, for
    /// `Len` and index resolution. `Str` counts bytes, as MIR `Len`
    /// on a `str` place does.
    pub fn len(&self) -> Option<u128> {
        match self {
            Value::Tuple(items) => Some(items.len() as u128),
            Value::Bytes(b) => Some(b.len() as u128),
            Value::Str(s) => Some(s.len() as u128),
            Value::Enum { fields, .. } => Some(fields.len() as u128),
            Value::SparseVec { len, .. } => Some(*len),
            Value::ByteVec { len, .. } => Some(*len),
            Value::Repeated { len, .. } => Some(*len),
            Value::FatRef { len, .. } => Some(*len),
            _ => None,
        }
    }
}

impl fmt::Display for RefTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RefTarget::Place {
                frame,
                local,
                projection,
            } => {
                write!(f, "frame#{frame} local _{local}")?;
                for proj in projection {
                    match proj {
                        RefProj::Field(i) => write!(f, ".{i}")?,
                        RefProj::UnionField { idx, .. } => write!(f, ".{idx}")?,
                        RefProj::Index(i) => write!(f, "[{i}]")?,
                        RefProj::Downcast(v) => write!(f, " as variant {v}")?,
                        RefProj::Subslice { offset, len } => {
                            write!(f, "[{offset}..{}]", offset + len)?
                        }
                        RefProj::ByteOffset(d) => write!(f, " +byte {d}")?,
                        RefProj::VecLen => write!(f, ".len")?,
                        RefProj::View(ty) => write!(f, " as view {ty:?}")?,
                    }
                }
                Ok(())
            }
            RefTarget::Value(..) => write!(f, "constant aggregate"),
            RefTarget::Static { name, projection } => {
                write!(f, "static {name}")?;
                for proj in projection {
                    match proj {
                        RefProj::Field(i) => write!(f, ".{i}")?,
                        RefProj::UnionField { idx, .. } => write!(f, ".{idx}")?,
                        RefProj::Index(i) => write!(f, "[{i}]")?,
                        RefProj::Downcast(v) => write!(f, " as variant {v}")?,
                        RefProj::Subslice { offset, len } => {
                            write!(f, "[{offset}..{}]", offset + len)?
                        }
                        RefProj::ByteOffset(d) => write!(f, " +byte {d}")?,
                        RefProj::VecLen => write!(f, ".len")?,
                        RefProj::View(ty) => write!(f, " as view {ty:?}")?,
                    }
                }
                Ok(())
            }
            RefTarget::Alloc { id, projection } => {
                write!(f, "allocation #{id}")?;
                for proj in projection {
                    match proj {
                        RefProj::Field(i) => write!(f, ".{i}")?,
                        RefProj::UnionField { idx, .. } => write!(f, ".{idx}")?,
                        RefProj::Index(i) => write!(f, "[{i}]")?,
                        RefProj::Downcast(v) => write!(f, " as variant {v}")?,
                        RefProj::Subslice { offset, len } => {
                            write!(f, "[{offset}..{}]", offset + len)?
                        }
                        RefProj::ByteOffset(d) => write!(f, " +byte {d}")?,
                        RefProj::VecLen => write!(f, ".len")?,
                        RefProj::View(ty) => write!(f, " as view {ty:?}")?,
                    }
                }
                Ok(())
            }
            RefTarget::Null => write!(f, "null pointer"),
            RefTarget::Address(addr) => write!(f, "address pointer {addr:#x}"),
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Uninit => write!(f, "<uninit>"),
            Value::Unit => write!(f, "()"),
            Value::Bool(b) => write!(f, "{b}"),
            Value::Int(v) => write!(f, "{v}"),
            Value::Uint(v) => write!(f, "{v}"),
            Value::Float(v) => write!(f, "{v}"),
            Value::Float128(bits) => write!(f, "f128:{bits:#034x}"),
            Value::Tuple(items) => {
                write!(f, "(")?;
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{item}")?;
                }
                if items.len() == 1 {
                    write!(f, ",")?;
                }
                write!(f, ")")
            }
            Value::Str(s) => write!(f, "{s:?}"),
            Value::Bytes(b) => write!(f, "b\"{}\"", String::from_utf8_lossy(b)),
            Value::ErasedBlock { bytes, .. } => {
                write!(f, "<erased block ({} bytes)>", bytes.len())
            }
            Value::UnionBytes { bytes } => {
                write!(f, "<union bytes ({} bytes)>", bytes.len())
            }
            Value::Ref(target) => write!(f, "&({target})"),
            Value::FatRef { len, .. } => write!(f, "&[_; {len}]"),
            Value::DynRef { vtable, .. } => {
                write!(f, "&dyn <vtable at {vtable:#x}>")
            }
            Value::Enum { variant, fields } => {
                write!(f, "variant {variant} (")?;
                for (i, field) in fields.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{field}")?;
                }
                write!(f, ")")
            }
            Value::SparseVec { elems, len, cap } => {
                write!(f, "vec[{len} ({} stored, cap {cap})]", elems.len())
            }
            Value::ByteVec { bytes, len, cap } => {
                write!(f, "vec[{len} ({} bytes stored, cap {cap})]", bytes.len())
            }
            Value::Repeated { elem, len, overrides } => {
                write!(f, "[{elem}; {len} ({} overrides)]", overrides.len())
            }
            Value::FmtArg { ty, trait_, .. } => {
                write!(f, "<fmt {trait_:?} argument of {ty}>")
            }
            Value::FmtCount(n) => write!(f, "<fmt count {n}>"),
            Value::FmtArguments(_) => write!(f, "<fmt::Arguments>"),
            Value::Formatter(_) => write!(f, "<fmt::Formatter>"),
            Value::FmtBuilder(_) => write!(f, "<fmt builder>"),
            Value::VaList(_) => write!(f, "<va list>"),
            Value::FnPtr(addr) => write!(f, "<fn @{addr:#x}>"),
            Value::Closure { def, env } => {
                write!(f, "<closure {def} ({} captures)>", env.len())
            }
            Value::Coroutine { variant, fields, .. } => {
                write!(f, "<coroutine state {variant} ({} fields)>", fields.len())
            }
            Value::PanicPayload(payload) => {
                write!(f, "<panic payload of type {}>", payload.ty)
            }
        }
    }
}
