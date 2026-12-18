//! The byte codec (migration phase 1, issue #1162): the only
//! place that converts between guest-memory bytes and typed
//! [`Value`]s. `load(addr, ty)` decodes the value of type
//! `ty` from [`GuestMemory`]; `store(addr, ty, value)` is the
//! inverse walk. In this increment the codec is exercised by
//! its unit tests only; the execution path adopts it from
//! M1-2 on.
//!
//! Aggregates decode field by field through the program's
//! recorded layout tables ([`Program::adt_field_layouts`],
//! [`Program::adt_tag_layouts`], [`Program::adt_niches`],
//! [`Program::adt_layouts`]) — the same tables the legacy byte
//! view walks — and scalar leaves go through the codec's own
//! encode/decode pair, which mirrors the pure arms of
//! `flatten_scalar` / `construct_scalar` in `values.rs` (those
//! are `Interpreter` methods because they resolve pointers
//! through the interpreter's address model; a pointer leaf
//! here is simply the address word, which is the byte
//! model's semantics). Every load honours the allocation's
//! init map through [`GuestMemory`]'s read paths: decoding a
//! scalar from uninitialised bytes is the interpreter's
//! uninitialised-read error.
//!
//! Deliberate M1-1 limits, each an explicit error rather than
//! a fabricated value:
//!
//! - Tuples are laid out by the natural declaration-order
//!   walk (the codec's `tuple_layout` mirrors the arithmetic
//!   of `address.rs`'s): `Program` carries no recorded tuple
//!   layout table, so a tuple whose compiler layout reorders
//!   fields is not representable until a later increment
//!   carries the table into `Program`.
//! - A bare `str` / slice load needs a length the type does
//!   not carry; fat pointers load and store as their two
//!   words.
//! - `dyn` pointers, function items, closures and coroutines
//!   have no byte image yet: function-pointer and vtable
//!   identity side tables are M1-5.
//! - An ADT field whose recorded type is `None` (a generic
//!   parameter at its head) cannot be decoded.

use super::{
    adt_field_tys_of, bit_mask, f64_to_f16_bits, scalar_shape_of_ty, wrap_signed, wrap_unsigned,
    GuestMemory,
};
use crate::error::{InterpError, InterpResult};
use crate::ir::{Program, ScalarShape, Ty};
use crate::value::{RefTarget, Value};

/// The codec over one program's layout tables.

/// The smallest byte array the codec loads in the
/// compact `Value::Bytes` form (see the array load arm):
/// at a page of bytes the per-element form's host cost
/// stops being negligible.
pub(crate) const BYTES_LOAD_MIN: u64 = 4096;

pub(crate) struct Codec<'p> {
    program: &'p Program,
    /// Lenient loads (the frame store's mode): an
    /// uninitialised read at a scalar / pointer / tag leaf
    /// decodes as `Value::Uninit` instead of raising the
    /// uninitialised-read error, so one never-written field
    /// does not poison its aggregate — the per-field uninit
    /// semantics the legacy local store had.
    lenient: bool,
    /// Memoised `layout_key_sized` resolutions: the
    /// resolution is a pure function of the program's
    /// recorded layout tables, which do not change over
    /// a run, but an uncached resolution scans both
    /// tables' keys, and a load of one aggregate walks
    /// the scan once per ADT node it decodes -- a hot
    /// load path (a hash table's bucket array, say)
    /// otherwise re-scans the tables per element. The
    /// interpreter keeps its codecs for the whole run
    /// (see the `Interpreter` codec fields), so the memo
    /// survives across loads there; a codec built
    /// standalone starts empty and simply re-derives.
    layout_keys: std::cell::RefCell<
        sparagmos_mir::FastMap<(String, Option<u64>), Option<String>>,
    >,
}

impl<'p> Codec<'p> {
    pub(crate) fn new(program: &'p Program) -> Self {
        Codec {
            program,
            lenient: false,
            layout_keys: std::cell::RefCell::new(
                sparagmos_mir::FastMap::default(),
            ),
        }
    }

    /// A codec whose loads are lenient (see the `lenient`
    /// field): used for frame-local traffic.
    pub(crate) fn lenient(program: &'p Program) -> Self {
        Codec {
            program,
            lenient: true,
            layout_keys: std::cell::RefCell::new(
                sparagmos_mir::FastMap::default(),
            ),
        }
    }

    /// The lenient load's leaf rule: an uninitialised-read
    /// error becomes the uninitialised value.
    fn uninit_or(&self, err: InterpError) -> InterpResult<Value> {
        if self.lenient && matches!(err, InterpError::UninitializedRead { .. }) {
            Ok(Value::Uninit)
        } else {
            Err(err)
        }
    }

    // ------------------------------------------------ loads

    /// Decode the value of type `ty` from the bytes at
    /// `addr`.
    pub(crate) fn load(&self, mem: &GuestMemory, addr: u64, ty: &Ty) -> InterpResult<Value> {
        match ty {
            Ty::Unit => Ok(Value::Unit),
            Ty::Bool | Ty::Int(_) | Ty::Uint(_) | Ty::Float(_) => {
                let shape = scalar_shape_of_ty(ty).expect("a scalar type has a scalar shape");
                match self.read_scalar_bits(mem, addr, shape.bits()) {
                    Ok(bits) => self.decode_scalar(bits, &shape),
                    Err(e) => self.uninit_or(e),
                }
            }
            Ty::Tuple(ts) => {
                let (offsets, _) = self.tuple_layout(ts).ok_or_else(|| {
                    InterpError::type_mismatch(
                        "codec load",
                        "a tuple type with a computable layout",
                        format!("{ty:?}"),
                    )
                })?;
                let mut items = Vec::with_capacity(ts.len());
                for (t, &(off, size)) in ts.iter().zip(offsets.iter()) {
                    items.push(self.load_sized(mem, addr + off, t, Some(size))?);
                }
                Ok(Value::Tuple(items))
            }
            Ty::Array(elem, n) => {
                let stride = self.ty_size(elem).ok_or_else(|| {
                    InterpError::type_mismatch(
                        "codec load",
                        "an array element type with a known size",
                        format!("{elem:?}"),
                    )
                })?;
                // A large byte array loads as its bytes
                // (the `Value::Bytes` form the store arm
                // accepts): materialising one value per byte
                // would make every crossing of a large byte
                // array between the byte model and the value
                // model cost host memory proportional to its
                // length in values, not bytes. Small byte
                // arrays keep the element form: consumers
                // across the interpreter dispatch on it (the
                // string and slice machinery reads element
                // values), and their crossings are cheap at
                // that size. A span with uninitialised bytes
                // keeps the element-wise path below, whose
                // per-element reading reports them exactly.
                if matches!(**elem, Ty::Uint(crate::ir::UintTy::U8))
                    && stride == 1
                    && *n >= BYTES_LOAD_MIN
                {
                    let bytes = mem.read_bytes_maybe(addr, *n)?;
                    if bytes.iter().all(|b| b.is_some()) {
                        return Ok(Value::Bytes(
                            bytes
                                .into_iter()
                                .map(|b| b.expect("checked above"))
                                .collect(),
                        ));
                    }
                }
                // A scalar array loads from one byte image
                // (see the store arm). The per-byte image
                // keeps the lenient reading exact: an
                // element with any uninitialised byte reads
                // as the uninitialised value, as the
                // per-element scalar read's error does
                // under `uninit_or`.
                if let Some(shape) = scalar_shape_of_ty(elem) {
                    let width = u64::from(shape.bits() / 8);
                    if width > 0 && stride == width {
                        let bytes = mem.read_bytes_maybe(addr, n * stride)?;
                        let mut items = Vec::with_capacity(*n as usize);
                        for i in 0..*n {
                            let at = (i * stride) as usize;
                            let chunk = &bytes[at..at + stride as usize];
                            if chunk.iter().all(|b| b.is_some()) {
                                let mut buf = [0u8; 16];
                                for (j, b) in chunk.iter().enumerate() {
                                    buf[j] = b.expect("checked above");
                                }
                                items.push(self.decode_scalar(
                                    u128::from_le_bytes(buf),
                                    &shape,
                                )?);
                            } else if self.lenient {
                                items.push(Value::Uninit);
                            } else {
                                return Err(InterpError::UninitializedRead {
                                    func: "guest memory".to_string(),
                                    place: format!("{:#x}", addr + i * stride),
                                });
                            }
                        }
                        return Ok(Value::Tuple(items));
                    }
                }
                let mut items = Vec::with_capacity(*n as usize);
                for i in 0..*n {
                    items.push(self.load(mem, addr + i * stride, elem)?);
                }
                Ok(Value::Tuple(items))
            }
            Ty::Adt(name) => self.load_adt(mem, addr, name, None),
            Ty::Ref(pointee) => self.load_ref(mem, addr, pointee),
            Ty::FnPtr => match self.read_word(mem, addr) {
                Ok(w) => Ok(ptr_value(w)),
                Err(e) => self.uninit_or(e),
            },
            Ty::Str | Ty::Slice(_) => Err(InterpError::type_mismatch(
                "codec load",
                "a sized type (a bare str/slice load needs the length only a fat pointer carries)",
                format!("{ty:?}"),
            )),
            Ty::FnDef(name) => Err(InterpError::type_mismatch(
                "codec load",
                "a value stored in memory (function items are minted at formation sites; their code addresses are M1-5)",
                format!("fn item {name}"),
            )),
            Ty::Closure(name, _) | Ty::Coroutine(name) => Err(InterpError::type_mismatch(
                "codec load",
                "a value with a byte image (environment values are not codec values yet)",
                format!("{name}"),
            )),
            Ty::Dynamic(_) | Ty::Foreign(_) | Ty::Never => Err(InterpError::type_mismatch(
                "codec load",
                "a sized, sized-behind-a-pointer type",
                format!("{ty:?}"),
            )),
        }
    }

    fn load_ref(&self, mem: &GuestMemory, addr: u64, pointee: &Ty) -> InterpResult<Value> {
        match pointee {
            Ty::Slice(_) | Ty::Str => {
                let base = match self.read_word(mem, addr) {
                    Ok(w) => w,
                    Err(e) => return self.uninit_or(e),
                };
                let len = match self.read_word(mem, addr + 8) {
                    Ok(w) => w,
                    Err(e) => return self.uninit_or(e),
                };
                Ok(Value::FatRef {
                    base: Box::new(ptr_value(base)),
                    len: u128::from(len),
                })
            }
            Ty::Dynamic(_) => Err(InterpError::type_mismatch(
                "codec load",
                "a thin or slice fat pointer (a dyn pointer's vtable identity lives in the M1-5 side table)",
                "dyn pointer",
            )),
            _ => match self.read_word(mem, addr) {
                Ok(w) => Ok(ptr_value(w)),
                Err(e) => self.uninit_or(e),
            },
        }
    }

    /// A load of `ty` at a position whose layout size
    /// is known (an aggregate field row or a tuple
    /// field): the size selects among same-base-name
    /// ADT instances (see `layout_key_sized`).
    fn load_sized(
        &self,
        mem: &GuestMemory,
        addr: u64,
        ty: &Ty,
        size: Option<u64>,
    ) -> InterpResult<Value> {
        match ty {
            Ty::Adt(name) => self.load_adt(mem, addr, name, size),
            _ => self.load(mem, addr, ty),
        }
    }

    fn load_adt(
        &self,
        mem: &GuestMemory,
        addr: u64,
        name: &str,
        size: Option<u64>,
    ) -> InterpResult<Value> {
        if self.is_union(name) {
            return self.load_union(mem, addr, name);
        }
        let key = self.layout_key_sized(name, size).ok_or_else(|| {
            InterpError::type_mismatch(
                "codec load",
                "an ADT with a recorded layout",
                name.to_string(),
            )
        })?;
        let variant = if let Some(tag) = self.program.adt_tag_layouts.get(&key) {
            let raw = match self.read_uint(mem, addr + tag.offset, tag.size) {
                Ok(raw) => raw,
                Err(e) => return self.uninit_or(e),
            };
            // The recorded discriminants are the variants'
            // values as bit patterns of the discriminant
            // scalar, which for a signed tag (an `i8`
            // discriminant of -1, say) is the sign-extended
            // pattern; the stored bytes are its low `size`
            // bytes, so compare in the tag's own width.
            let mask = bit_mask((tag.size * 8) as u32);
            tag.discriminants
                .iter()
                .position(|&d| d & mask == raw)
                .ok_or_else(|| {
                    InterpError::type_mismatch(
                        "codec load",
                        "a stored tag naming a variant",
                        format!("tag value {raw} of {name}"),
                    )
                })? as u32
        } else if let Some(niche) = self.program.adt_niches.get(&key) {
            let raw = match self.read_uint(mem, addr + niche.niche_offset, u64::from(niche.tag_bits / 8)) {
                Ok(raw) => raw,
                Err(e) => return self.uninit_or(e),
            };
            let offset = raw.wrapping_sub(niche.niche_start) & bit_mask(niche.tag_bits);
            let span = u128::from(niche.niche_variants.1 - niche.niche_variants.0);
            if offset <= span {
                niche.niche_variants.0 + offset as u32
            } else {
                niche.untagged_variant
            }
        } else {
            0
        };
        self.load_fields(mem, addr, name, &key, variant)
    }

    fn load_fields(
        &self,
        mem: &GuestMemory,
        addr: u64,
        name: &str,
        key: &str,
        variant: u32,
    ) -> InterpResult<Value> {
        let rows = self
            .program
            .adt_field_layouts
            .get(key)
            .and_then(|v| v.get(variant as usize))
            .ok_or_else(|| {
                InterpError::type_mismatch(
                    "codec load",
                    "recorded field layouts for the variant",
                    format!("{name} variant {variant}"),
                )
            })?;
        let tys = adt_field_tys_of(self.program, name)
            .and_then(|v| v.get(variant as usize))
            .ok_or_else(|| {
                InterpError::type_mismatch(
                    "codec load",
                    "recorded field types for the variant",
                    format!("{name} variant {variant}"),
                )
            })?;
        let mut fields = Vec::with_capacity(rows.len());
        for (i, &(off, size)) in rows.iter().enumerate() {
            let Some(fty) = tys.get(i).and_then(|t| t.as_ref()) else {
                // A field whose type the conversion did not
                // record (a generic parameter): its layout
                // size is all the byte image there is. A
                // zero-sized field carries no bytes -- an
                // erased zero-sized marker (the allocator
                // parameter of the raw-vector types is the
                // standing example) -- and loads as the
                // empty aggregate, the form its values take
                // everywhere else in the model. A word-sized
                // field is a word: the parameter stood for
                // a pointer-shaped type (the pointee of
                // `NonNull<T>` is the standing example) and
                // loads as the pointer value of the word,
                // the inverse of the store side's word.
                if size == 0 {
                    // The erased field's own value in
                    // the model is the empty aggregate:
                    // a zero-sized parameter's value has
                    // no bytes, and the aggregate form is
                    // the one the builders produce for a
                    // zero-sized ADT. A `()` parameter's
                    // builders produce the unit value
                    // instead; the two spellings of the
                    // unique zero-sized value are the
                    // same value to the equality
                    // machinery (see `values_equal`).
                    fields.push(Value::Enum {
                        variant: 0,
                        fields: Vec::new(),
                    });
                    continue;
                }
                if size == 8 {
                    match self.read_word(mem, addr + off) {
                        Ok(w) => {
                            fields.push(ptr_value(w));
                            continue;
                        }
                        Err(e) => return self.uninit_or(e),
                    }
                }
                return Err(InterpError::type_mismatch(
                    "codec load",
                    "a recorded (non-generic) field type",
                    format!("{name} variant {variant} field {i}"),
                ));
            };
            fields.push(self.load_sized(mem, addr + off, fty, Some(size))?);
        }
        Ok(Value::Enum {
            variant,
            fields,
        })
    }

    fn load_union(&self, mem: &GuestMemory, addr: u64, name: &str) -> InterpResult<Value> {
        let key = self.layout_key(name).ok_or_else(|| {
            InterpError::type_mismatch(
                "codec load",
                "a union with a recorded layout",
                name.to_string(),
            )
        })?;
        let size = self.program.adt_layouts.get(&key).map(|&(s, _)| s).ok_or_else(|| {
            InterpError::type_mismatch("codec load", "a recorded union size", name.to_string())
        })?;
        let bytes = mem.read_bytes_maybe(addr, size)?;
        if self.lenient && bytes.iter().all(|b| b.is_none()) {
            return Ok(Value::Uninit);
        }
        Ok(Value::UnionBytes { bytes })
    }

    // ------------------------------------------------ stores

    /// Encode `value` as the bytes of type `ty` at `addr`,
    /// marking the written spans initialised.
    pub(crate) fn store(
        &self,
        mem: &mut GuestMemory,
        addr: u64,
        ty: &Ty,
        value: &Value,
    ) -> InterpResult<()> {
        // Storing the uninitialised marker returns the span
        // to the uninitialised state; nothing is written.
        if matches!(value, Value::Uninit) {
            if let Some(size) = self.ty_size(ty) {
                mem.mark_uninit(addr, size)?;
            }
            return Ok(());
        }
        match ty {
            Ty::Unit => Ok(()),
            Ty::Bool | Ty::Int(_) | Ty::Uint(_) | Ty::Float(_) => {
                let shape = scalar_shape_of_ty(ty).expect("a scalar type has a scalar shape");
                let bits = self.encode_scalar(value, &shape)?;
                self.write_scalar_bits(mem, addr, bits, shape.bits())
            }
            Ty::Tuple(ts) => {
                let Value::Tuple(items) = value else {
                    return Err(InterpError::type_mismatch(
                        "codec store",
                        "a tuple value",
                        value.kind_name(),
                    ));
                };
                if items.len() != ts.len() {
                    return Err(InterpError::type_mismatch(
                        "codec store",
                        format!("a tuple of {} fields", ts.len()),
                        format!("a tuple of {} fields", items.len()),
                    ));
                }
                let (offsets, _) = self.tuple_layout(ts).ok_or_else(|| {
                    InterpError::type_mismatch(
                        "codec store",
                        "a tuple type with a computable layout",
                        format!("{ty:?}"),
                    )
                })?;
                for ((t, item), &(off, size)) in ts.iter().zip(items.iter()).zip(offsets.iter()) {
                    self.store_sized(mem, addr + off, t, item, Some(size))?;
                }
                Ok(())
            }
            Ty::Array(elem, n) => {
                // A byte array's value is its bytes.
                if let (Ty::Uint(crate::ir::UintTy::U8), Value::Bytes(b)) = (&**elem, value) {
                    if b.len() as u64 != *n {
                        return Err(InterpError::type_mismatch(
                            "codec store",
                            format!("a byte array of {n} bytes"),
                            format!("{} bytes", b.len()),
                        ));
                    }
                    return mem.write_bytes(addr, b);
                }
                // A scalar array stores as one byte image:
                // encode every element first, then write
                // once. An uninitialised element keeps the
                // element-wise path below (its store marks
                // the element's span uninitialised rather
                // than writing bytes).
                if let (Some(shape), Value::Tuple(items)) =
                    (scalar_shape_of_ty(elem), value)
                {
                    let width = u64::from(shape.bits() / 8);
                    if items.len() as u64 == *n
                        && width > 0
                        && self.ty_size(elem) == Some(width)
                        && items
                            .iter()
                            .all(|it| !matches!(it, Value::Uninit))
                    {
                        let mut image = vec![0u8; (n * width) as usize];
                        for (i, item) in items.iter().enumerate() {
                            let bits = self.encode_scalar(item, &shape)?;
                            let at = i * width as usize;
                            image[at..at + width as usize].copy_from_slice(
                                &bits.to_le_bytes()[..width as usize],
                            );
                        }
                        return mem.write_bytes(addr, &image);
                    }
                }
                let Value::Tuple(items) = value else {
                    return Err(InterpError::type_mismatch(
                        "codec store",
                        "an array value (a tuple of elements)",
                        value.kind_name(),
                    ));
                };
                if items.len() as u64 != *n {
                    return Err(InterpError::type_mismatch(
                        "codec store",
                        format!("an array of {n} elements"),
                        format!("{} elements", items.len()),
                    ));
                };                let stride = self.ty_size(elem).ok_or_else(|| {
                    InterpError::type_mismatch(
                        "codec store",
                        "an array element type with a known size",
                        format!("{elem:?}"),
                    )
                })?;
                for (i, item) in items.iter().enumerate() {
                    self.store(mem, addr + i as u64 * stride, elem, item)?;
                }
                Ok(())
            }
            Ty::Adt(name) => self.store_adt(mem, addr, name, value, None),
            Ty::Ref(pointee) => self.store_ref(mem, addr, pointee, value),
            Ty::FnPtr => {
                let word = word_of(value)?;
                self.write_word(mem, addr, word)
            }
            Ty::Str => match value {
                Value::Str(s) => mem.write_bytes(addr, s.as_bytes()),
                Value::Bytes(b) => mem.write_bytes(addr, b),
                other => Err(InterpError::type_mismatch(
                    "codec store",
                    "string data",
                    other.kind_name(),
                )),
            },
            Ty::Slice(elem) => {
                let Value::Tuple(items) = value else {
                    return Err(InterpError::type_mismatch(
                        "codec store",
                        "a slice value (a tuple of elements)",
                        value.kind_name(),
                    ));
                };
                let stride = self.ty_size(elem).ok_or_else(|| {
                    InterpError::type_mismatch(
                        "codec store",
                        "a slice element type with a known size",
                        format!("{elem:?}"),
                    )
                })?;
                for (i, item) in items.iter().enumerate() {
                    self.store(mem, addr + i as u64 * stride, elem, item)?;
                }
                Ok(())
            }
            Ty::FnDef(name) => Err(InterpError::type_mismatch(
                "codec store",
                "a value stored in memory (function items are minted at formation sites; their code addresses are M1-5)",
                format!("fn item {name}"),
            )),
            Ty::Closure(name, _) | Ty::Coroutine(name) => Err(InterpError::type_mismatch(
                "codec store",
                "a value with a byte image (environment values are not codec values yet)",
                format!("{name}"),
            )),
            Ty::Dynamic(_) | Ty::Foreign(_) | Ty::Never => Err(InterpError::type_mismatch(
                "codec store",
                "a sized, sized-behind-a-pointer type",
                format!("{ty:?}"),
            )),
        }
    }

    /// Whether `store` of `value` at type `ty` would
    /// succeed — the frame store's gate (see `frame_mem`): a
    /// local whose (type, value) pair has no byte image is
    /// held in the handle table instead of being encoded.
    /// Mirrors `store` arm by arm; the scalar arm defers to
    /// `encode_scalar` itself so the two cannot drift.
    pub(crate) fn encodable(&self, ty: &Ty, value: &Value) -> bool {
        if matches!(value, Value::Uninit) {
            return true;
        }
        match ty {
            Ty::Unit => matches!(value, Value::Unit),
            Ty::Bool | Ty::Int(_) | Ty::Uint(_) | Ty::Float(_) => {
                let shape = scalar_shape_of_ty(ty).expect("a scalar type has a scalar shape");
                self.encode_scalar(value, &shape).is_ok()
            }
            Ty::Tuple(ts) => {
                let Value::Tuple(items) = value else {
                    return false;
                };
                let Some((offsets, _)) = self.tuple_layout(ts) else {
                    return false;
                };
                items.len() == ts.len()
                    && ts
                        .iter()
                        .zip(items.iter())
                        .zip(offsets.iter())
                        .all(|((t, item), &(_, size))| {
                            self.encodable_sized(t, item, Some(size))
                        })
            }
            Ty::Array(elem, n) => {
                if let (Ty::Uint(crate::ir::UintTy::U8), Value::Bytes(b)) = (&**elem, value) {
                    return b.len() as u64 == *n;
                }
                let Value::Tuple(items) = value else {
                    return false;
                };
                items.len() as u64 == *n
                    && self.ty_size(elem).is_some()
                    && items.iter().all(|item| self.encodable(elem, item))
            }
            Ty::Adt(name) => self.encodable_adt(name, value, None),
            Ty::Ref(pointee) => match &**pointee {
                Ty::Slice(_) | Ty::Str => match value {
                    Value::FatRef { base, len } => {
                        word_of(base).is_ok() && u64::try_from(*len).is_ok()
                    }
                    _ => false,
                },
                Ty::Dynamic(_) => false,
                _ => word_of(value).is_ok(),
            },
            Ty::FnPtr => word_of(value).is_ok(),
            Ty::Str => matches!(value, Value::Str(_) | Value::Bytes(_)),
            Ty::Slice(elem) => match value {
                Value::Tuple(items) => {
                    self.ty_size(elem).is_some()
                        && items.iter().all(|item| self.encodable(elem, item))
                }
                _ => false,
            },
            Ty::FnDef(_) | Ty::Closure(..) | Ty::Coroutine(_) | Ty::Dynamic(_)
            | Ty::Foreign(_) | Ty::Never => false,
        }
    }

    /// Encodability of `value` at type `ty` at a
    /// position whose layout size is known (see
    /// `load_sized`).
    fn encodable_sized(&self, ty: &Ty, value: &Value, size: Option<u64>) -> bool {
        match ty {
            Ty::Adt(name) => self.encodable_adt(name, value, size),
            _ => self.encodable(ty, value),
        }
    }

    fn encodable_adt(&self, name: &str, value: &Value, size: Option<u64>) -> bool {
        let Some(key) = self.layout_key_sized(name, size) else {
            return false;
        };
        if self.is_union(name) {
            return match value {
                Value::UnionBytes { .. } => true,
                Value::Enum { fields, .. } => {
                    // Mirrors `store_union`: the union's one
                    // field row, live fields at offset zero,
                    // uninitialised fields skipped.
                    let Some(tys) = adt_field_tys_of(self.program, name)
                        .and_then(|v| v.first())
                    else {
                        return false;
                    };
                    fields.iter().enumerate().all(|(i, f)| {
                        matches!(f, Value::Uninit)
                            || tys
                                .get(i)
                                .and_then(|t| t.as_ref())
                                .is_some_and(|t| self.encodable(t, f))
                    })
                }
                _ => false,
            };
        }
        let Value::Enum { variant, fields } = value else {
            return false;
        };
        let Some(rows) = self
            .program
            .adt_field_layouts
            .get(&key)
            .and_then(|v| v.get(*variant as usize))
        else {
            return false;
        };
        let Some(tys) = adt_field_tys_of(self.program, name)
            .and_then(|v| v.get(*variant as usize))
        else {
            return false;
        };
        let ok = fields.len() == rows.len()
            && fields.len() == tys.len()
            && fields
                .iter()
                .zip(tys.iter())
                .zip(rows.iter())
                .all(|((f, t), &(_, size))| match t {
                    Some(t) => self.encodable_sized(t, f, Some(size)),
                    // The erased zero-sized marker (see
                    // `load_adt`): encodable exactly in its
                    // marker forms.
                    None => {
                        // The unrecorded field (see
                        // `load_adt`): a zero-sized marker
                        // in its marker forms, or a
                        // word-sized field holding a value
                        // with a word image.
                        (size == 0
                            && match f {
                                Value::Unit | Value::Uninit => true,
                                Value::Enum { fields, .. } => {
                                    fields.is_empty()
                                }
                                _ => false,
                            })
                            || (size == 8 && word_of(f).is_ok())
                    }
                });
        ok
    }

    fn store_ref(
        &self,
        mem: &mut GuestMemory,
        addr: u64,
        pointee: &Ty,
        value: &Value,
    ) -> InterpResult<()> {
        match pointee {
            Ty::Slice(_) | Ty::Str => {
                let Value::FatRef { base, len } = value else {
                    return Err(InterpError::type_mismatch(
                        "codec store",
                        "a fat pointer value",
                        value.kind_name(),
                    ));
                };
                let word = word_of(base)?;
                let len = u64::try_from(*len).map_err(|_| {
                    InterpError::type_mismatch(
                        "codec store",
                        "a fat pointer length that fits in a word",
                        format!("{len}"),
                    )
                })?;
                self.write_word(mem, addr, word)?;
                self.write_word(mem, addr + 8, len)
            }
            Ty::Dynamic(_) => Err(InterpError::type_mismatch(
                "codec store",
                "a thin or slice fat pointer (a dyn pointer's vtable identity lives in the M1-5 side table)",
                value.kind_name(),
            )),
            _ => {
                let word = word_of(value)?;
                self.write_word(mem, addr, word)
            }
        }
    }

    /// A store of `value` at type `ty` at a position
    /// whose layout size is known (see `load_sized`).
    fn store_sized(
        &self,
        mem: &mut GuestMemory,
        addr: u64,
        ty: &Ty,
        value: &Value,
        size: Option<u64>,
    ) -> InterpResult<()> {
        match ty {
            Ty::Adt(name) => self.store_adt(mem, addr, name, value, size),
            _ => self.store(mem, addr, ty, value),
        }
    }

    fn store_adt(
        &self,
        mem: &mut GuestMemory,
        addr: u64,
        name: &str,
        value: &Value,
        size: Option<u64>,
    ) -> InterpResult<()> {
        if self.is_union(name) {
            return self.store_union(mem, addr, name, value);
        }
        let Value::Enum { variant, fields } = value else {
            return Err(InterpError::type_mismatch(
                "codec store",
                "an ADT aggregate value",
                value.kind_name(),
            ));
        };
        let key = self.layout_key_sized(name, size).ok_or_else(|| {
            InterpError::type_mismatch("codec store", "an ADT with a recorded layout", name.to_string())
        })?;
        let rows = self
            .program
            .adt_field_layouts
            .get(&key)
            .and_then(|v| v.get(*variant as usize))
            .ok_or_else(|| {
                InterpError::type_mismatch(
                    "codec store",
                    "recorded field layouts for the variant",
                    format!("{name} variant {variant}"),
                )
            })?;
        let tys = adt_field_tys_of(self.program, name)
            .and_then(|v| v.get(*variant as usize))
            .ok_or_else(|| {
                InterpError::type_mismatch(
                    "codec store",
                    "recorded field types for the variant",
                    format!("{name} variant {variant}"),
                )
            })?;
        if fields.len() != rows.len() {
            return Err(InterpError::type_mismatch(
                "codec store",
                format!("an aggregate of {} fields", rows.len()),
                format!("an aggregate of {} fields", fields.len()),
            ));
        }
        for (i, (field, &(off, size))) in fields.iter().zip(rows.iter()).enumerate() {
            let Some(fty) = tys.get(i).and_then(|t| t.as_ref()) else {
                // The load side's unrecorded field (see
                // `load_adt`): a zero-sized marker writes
                // nothing; a word-sized field writes the
                // value's word.
                if size == 0 {
                    continue;
                }
                if matches!(field, Value::Uninit) {
                    mem.mark_uninit(addr + off, size)?;
                    continue;
                }
                if size == 8 {
                    let word = word_of(field)?;
                    self.write_word(mem, addr + off, word)?;
                    continue;
                }
                return Err(InterpError::type_mismatch(
                    "codec store",
                    "a recorded (non-generic) field type",
                    format!("{name} variant {variant} field {i}"),
                ));
            };
            if matches!(field, Value::Uninit) {
                mem.mark_uninit(addr + off, size)?;
            } else {
                self.store_sized(mem, addr + off, fty, field, Some(size))?;
            }
        }
        // The discriminant: a direct tag is its own span; a
        // niche-encoded variant in the niche range writes the
        // niche scalar (the untagged variant's own field store
        // above already wrote it — the field sits at the niche
        // offset).
        if let Some(tag) = self.program.adt_tag_layouts.get(&key) {
            let discr = tag.discriminants.get(*variant as usize).ok_or_else(|| {
                InterpError::type_mismatch(
                    "codec store",
                    "a discriminant for the variant",
                    format!("{name} variant {variant}"),
                )
            })?;
            self.write_uint(mem, addr + tag.offset, *discr, tag.size)?;
        } else if let Some(niche) = self.program.adt_niches.get(&key) {
            // The untagged variant writes nothing here: its
            // tag is the niche field's own value, which the
            // field store above already wrote (its index
            // inside the niche range is a dead slot -- the
            // value `niche_start + untagged` is never a
            // stored tag).
            if *variant != niche.untagged_variant
                && *variant >= niche.niche_variants.0
                && *variant <= niche.niche_variants.1
            {
                let v = niche.niche_start + u128::from(*variant - niche.niche_variants.0);
                self.write_uint(mem, addr + niche.niche_offset, v, u64::from(niche.tag_bits / 8))?;
            }
        }
        Ok(())
    }

    fn store_union(
        &self,
        mem: &mut GuestMemory,
        addr: u64,
        name: &str,
        value: &Value,
    ) -> InterpResult<()> {
        match value {
            Value::UnionBytes { bytes } => mem.write_bytes_maybe(addr, bytes),
            Value::Enum { fields, .. } => {
                // A union value holds every field slot, the
                // live ones carrying values and the rest the
                // uninitialised marker; every field sits at
                // offset zero, so the live fields' stores are
                // the union's image. Trailing slots the value
                // does not carry count as uninitialised.
                let tys = adt_field_tys_of(self.program, name)
                    .and_then(|v| v.first())
                    .ok_or_else(|| {
                        InterpError::type_mismatch(
                            "codec store",
                            "recorded field types for the union",
                            name.to_string(),
                        )
                    })?;
                for (i, field) in fields.iter().enumerate() {
                    if matches!(field, Value::Uninit) {
                        continue;
                    }
                    let fty = tys.get(i).and_then(|t| t.as_ref()).ok_or_else(|| {
                        InterpError::type_mismatch(
                            "codec store",
                            "a recorded (non-generic) union field type",
                            format!("{name} field {i}"),
                        )
                    })?;
                    self.store(mem, addr, fty, field)?;
                }
                Ok(())
            }
            other => Err(InterpError::type_mismatch(
                "codec store",
                "a union value (aggregate or byte form)",
                other.kind_name(),
            )),
        }
    }

    // ------------------------------------------------ scalars

    /// Read `bits / 8` little-endian bytes at `addr` as a
    /// bit pattern.
    fn read_scalar_bits(&self, mem: &GuestMemory, addr: u64, bits: u32) -> InterpResult<u128> {
        self.read_uint(mem, addr, u64::from(bits / 8))
    }

    fn read_uint(&self, mem: &GuestMemory, addr: u64, size: u64) -> InterpResult<u128> {
        debug_assert!(size <= 16);
        let mut buf = [0u8; 16];
        mem.read_bytes(addr, &mut buf[..size as usize])?;
        Ok(u128::from_le_bytes(buf))
    }

    fn read_word(&self, mem: &GuestMemory, addr: u64) -> InterpResult<u64> {
        Ok(self.read_uint(mem, addr, 8)? as u64)
    }

    fn write_scalar_bits(
        &self,
        mem: &mut GuestMemory,
        addr: u64,
        bits: u128,
        width: u32,
    ) -> InterpResult<()> {
        self.write_uint(mem, addr, bits, u64::from(width / 8))
    }

    fn write_uint(
        &self,
        mem: &mut GuestMemory,
        addr: u64,
        value: u128,
        size: u64,
    ) -> InterpResult<()> {
        debug_assert!(size <= 16);
        let bytes = value.to_le_bytes();
        mem.write_bytes(addr, &bytes[..size as usize])
    }

    fn write_word(&self, mem: &mut GuestMemory, addr: u64, word: u64) -> InterpResult<()> {
        self.write_uint(mem, addr, u128::from(word), 8)
    }

    /// The bit pattern of `value` read through a scalar leaf
    /// shape: the pure arms of `flatten_scalar` (see the
    /// module doc), with a pointer leaf reading the address
    /// word.
    fn encode_scalar(&self, value: &Value, shape: &ScalarShape) -> InterpResult<u128> {
        match (shape, value) {
            (ScalarShape::Int { bits, .. }, Value::Int(i)) => Ok((*i as u128) & bit_mask(*bits)),
            (ScalarShape::Int { bits, .. }, Value::Uint(u)) => Ok(*u & bit_mask(*bits)),
            (ScalarShape::Float { bits }, Value::Float(f)) => Ok(match bits {
                16 => u128::from(f64_to_f16_bits(*f)),
                32 => u128::from(crate::f128::f64_to_f32_bits_exact(*f)),
                64 => u128::from(f.to_bits()),
                _ => {
                    return Err(InterpError::type_mismatch(
                        "codec store",
                        "an f128 value held as its bit pattern",
                        "an f64 value",
                    ))
                }
            }),
            (ScalarShape::Float { bits: 128 }, Value::Float128(b)) => Ok(*b),
            (ScalarShape::Bool, Value::Bool(b)) => Ok(u128::from(*b)),
            (ScalarShape::Char, Value::Uint(u)) => Ok(*u & bit_mask(32)),
            (ScalarShape::Ptr, value) => Ok(u128::from(word_of(value)?)),
            (ScalarShape::FnPtr, value) => Ok(u128::from(word_of(value)?)),
            _ => Err(InterpError::type_mismatch(
                "codec store",
                format!("a scalar value of shape {shape:?}"),
                value.kind_name(),
            )),
        }
    }

    /// The value a scalar leaf shape's bit pattern denotes:
    /// the pure arms of `construct_scalar` (see the module
    /// doc), with a pointer leaf constructing the address-only
    /// pointer (or the null pointer for the zero word).
    fn decode_scalar(&self, bits: u128, shape: &ScalarShape) -> InterpResult<Value> {
        match shape {
            ScalarShape::Int { bits: w, signed } => {
                if *signed {
                    Ok(Value::Int(wrap_signed(bits as i128, *w)))
                } else {
                    Ok(Value::Uint(wrap_unsigned(bits, *w)))
                }
            }
            ScalarShape::Float { bits: w } => match w {
                128 => Ok(Value::Float128(bits)),
                _ => Ok(Value::Float(match w {
                    16 => crate::mir_convert::f16_to_f64(bits as u16),
                    32 => crate::f128::f32_bits_to_f64_exact(bits as u32),
                    _ => f64::from_bits(bits as u64),
                })),
            },
            ScalarShape::Bool => Ok(Value::Bool(bits != 0)),
            ScalarShape::Char => match char::from_u32(bits as u32) {
                Some(c) => Ok(Value::Uint(u128::from(c as u32))),
                None => Err(InterpError::type_mismatch(
                    "codec load",
                    "a valid Unicode code point",
                    format!("bit pattern {bits:#x}"),
                )),
            },
            ScalarShape::Ptr | ScalarShape::FnPtr => Ok(ptr_value(bits as u64)),
            _ => Err(InterpError::type_mismatch(
                "codec load",
                "a scalar leaf shape",
                format!("{shape:?}"),
            )),
        }
    }

    // ------------------------------------------------ layout

    /// The recorded-layout key for an ADT name: the name
    /// itself when the tables hold it, else the unique
    /// instance key whose base name it is (the rule
    /// `adt_instance_key` applies). Memoised on the
    /// codec (see the `layout_keys` field): the scan
    /// below is a pure function of the program's tables.
    fn layout_key_sized(&self, name: &str, size: Option<u64>) -> Option<String> {
        let cache_key = (name.to_string(), size);
        if let Some(hit) = self.layout_keys.borrow().get(&cache_key) {
            return hit.clone();
        }
        let resolved = self.layout_key_sized_scan(name, size);
        self.layout_keys
            .borrow_mut()
            .insert(cache_key, resolved.clone());
        resolved
    }

    /// The `layout_key_sized` resolution itself: a scan
    /// of the layout and debug-shape tables' keys for
    /// the instances of the definition `name` denotes.
    fn layout_key_sized_scan(&self, name: &str, size: Option<u64>) -> Option<String> {
        let program = self.program;
        if program.adt_layouts.contains_key(name) || program.adt_debug_shapes.contains_key(name) {
            return Some(name.to_string());
        }
        let mut candidates: Vec<&String> = Vec::new();
        for key in program.adt_layouts.keys().chain(program.adt_debug_shapes.keys()) {
            let base = key.split('<').next().unwrap_or(key.as_str());
            if base == name && !candidates.contains(&key) {
                candidates.push(key);
            }
        }
        if let Some(size) = size {
            let sized: Vec<&String> = candidates
                .iter()
                .copied()
                .filter(|key| {
                    program
                        .adt_layouts
                        .get(*key)
                        .is_some_and(|&(s, _)| s == size)
                })
                .collect();
            if !sized.is_empty() {
                candidates = sized;
            }
        }
        match candidates.len() {
            0 => None,
            1 => Some(candidates[0].clone()),
            _ => {
                let first = candidates[0];
                let agree = |pick: &dyn Fn(&Program, &str) -> Option<String>| {
                    let want = pick(program, first);
                    candidates.iter().all(|key| pick(program, key) == want)
                };
                let layouts_agree = agree(&|p, k| {
                    p.adt_layouts.get(k).map(|&(s, a)| format!("{s}/{a}"))
                }) && agree(&|p, k| {
                    p.adt_field_layouts.get(k).map(|rows| format!("{rows:?}"))
                }) && agree(&|p, k| {
                    p.adt_tag_layouts.get(k).map(|t| format!("{t:?}"))
                }) && agree(&|p, k| {
                    p.adt_niches.get(k).map(|n| format!("{n:?}"))
                });
                if layouts_agree {
                    Some(first.clone())
                } else {
                    None
                }
            }
        }
    }

    fn layout_key(&self, name: &str) -> Option<String> {
        self.layout_key_sized(name, None)
    }

    /// The debug shape of an ADT definition (the lookup rule
    /// of `debug_shape_for_def`).
    fn debug_shape(&self, name: &str) -> Option<&sparagmos_mir::AdtDebugShape> {
        self.program.adt_debug_shapes.get(name).or_else(|| {
            self.program
                .adt_debug_shapes
                .iter()
                .find(|(key, _)| {
                    key.strip_prefix(name)
                        .is_some_and(|rest| rest.starts_with('<'))
                })
                .map(|(_, shape)| shape)
        })
    }

    fn is_union(&self, name: &str) -> bool {
        matches!(
            self.debug_shape(name),
            Some(shape) if shape.kind == sparagmos_mir::AdtShapeKind::Union
        )
    }

    /// The size of a type, from the recorded tables where the
    /// type is an ADT and computed structurally elsewhere.
    fn ty_size(&self, ty: &Ty) -> Option<u64> {
        Some(match ty {
            Ty::Unit => 0,
            Ty::Bool => 1,
            Ty::Int(t) => u64::from(t.bits() / 8),
            Ty::Uint(t) => u64::from(t.bits() / 8),
            Ty::Float(t) => u64::from(t.bits() / 8),
            Ty::Tuple(ts) => self.tuple_layout(ts)?.1,
            Ty::Array(elem, n) => n.checked_mul(self.ty_size(elem)?)?,
            Ty::Adt(name) => {
                let key = self.layout_key(name)?;
                self.program.adt_layouts.get(&key).map(|&(size, _)| size)?
            }
            Ty::Ref(pointee) => {
                if matches!(&**pointee, Ty::Slice(_) | Ty::Str | Ty::Dynamic(_)) {
                    16
                } else {
                    8
                }
            }
            Ty::FnPtr => 8,
            Ty::FnDef(_) => 0,
            _ => return None,
        })
    }

    /// The alignment of a type, computed like [`Self::ty_size`].
    fn ty_align(&self, ty: &Ty) -> Option<u64> {
        Some(match ty {
            Ty::Unit => 1,
            Ty::Bool => 1,
            Ty::Int(t) => u64::from(t.bits() / 8),
            Ty::Uint(t) => u64::from(t.bits() / 8),
            Ty::Float(t) => u64::from(t.bits() / 8),
            Ty::Tuple(ts) => ts
                .iter()
                .map(|t| self.ty_align(t))
                .collect::<Option<Vec<_>>>()?
                .into_iter()
                .max()
                .unwrap_or(1),
            Ty::Array(elem, _) => self.ty_align(elem)?,
            Ty::Adt(name) => {
                let key = self.layout_key(name)?;
                self.program.adt_layouts.get(&key).map(|&(_, align)| align)?
            }
            Ty::Ref(_) => 8,
            Ty::FnPtr => 8,
            Ty::FnDef(_) => 1,
            _ => return None,
        })
    }

    /// The size of a type, for the real FFI path's
    /// marshalling (phase 3, increment P3-4): the
    /// codec's own size table, the one its loads and
    /// stores price by.
    pub(crate) fn size_of(&self, ty: &Ty) -> Option<u64> {
        self.ty_size(ty)
    }

    /// The alignment of a type (see [`Self::size_of`]).
    pub(crate) fn align_of(&self, ty: &Ty) -> Option<u64> {
        self.ty_align(ty)
    }

    /// The fields of an aggregate type as `(offset,
    /// size, field type)` triples in offset order, for
    /// the real FFI path's libffi type construction
    /// (phase 3, increment P3-4): a tuple's recorded
    /// layout, an array's elements at their stride, a
    /// single-variant ADT's recorded field layouts and
    /// types. `None` for a non-aggregate, an enum or
    /// union (their tag and payload share storage in
    /// ways a field list does not express), or a field
    /// whose type the conversion did not record.
    pub(crate) fn aggregate_fields(
        &self,
        ty: &Ty,
    ) -> Option<Vec<(u64, u64, Ty)>> {
        match ty {
            Ty::Tuple(ts) => {
                let (offsets, _) = self.tuple_layout(ts)?;
                ts.iter()
                    .zip(offsets.iter())
                    .map(|(t, &(off, size))| Some((off, size, t.clone())))
                    .collect()
            }
            Ty::Array(elem, n) => {
                let size = self.ty_size(elem)?;
                (0..*n)
                    .map(|i| Some((i * size, size, (**elem).clone())))
                    .collect()
            }
            Ty::Adt(name) => {
                if self.is_union(name) {
                    return None;
                }
                let key = self.layout_key(name)?;
                let variants = adt_field_tys_of(self.program, name)?;
                if variants.len() != 1 {
                    return None;
                }
                let rows = self.program.adt_field_layouts.get(&key)?.first()?;
                let tys = variants.first()?;
                if rows.len() != tys.len() {
                    return None;
                }
                let mut fields: Vec<(u64, u64, Ty)> =
                    Vec::with_capacity(rows.len());
                for (i, &(off, size)) in rows.iter().enumerate() {
                    fields.push((off, size, tys.get(i)?.as_ref()?.clone()));
                }
                fields.sort_by_key(|&(off, _, _)| off);
                Some(fields)
            }
            _ => None,
        }
    }

    /// The layout of a tuple type: `(offset, size)` per
    /// field and the total size. The compiler's recorded
    /// layout comes first (see
    /// `ir::Program::tuple_layouts`): a tuple's storage
    /// order is the compiler's choice, and the recorded
    /// offsets are the ones the compiler's own layout
    /// queries - and every native reader of the bytes -
    /// use. A tuple type with no recorded layout keeps
    /// the declaration-order walk, computed with the
    /// arithmetic of `address.rs`'s `tuple_layout`
    /// (see the module doc for why the natural walk is
    /// what M1-1 has).
    fn tuple_layout(&self, ts: &[Ty]) -> Option<(Vec<(u64, u64)>, u64)> {
        if let Some((total, spans)) = self.program.tuple_layouts.get(ts) {
            return Some((spans.clone(), *total));
        }
        let mut offsets = Vec::with_capacity(ts.len());
        let mut cursor: u128 = 0;
        let mut max_align = 1u64;
        for t in ts {
            let size = self.ty_size(t)?;
            let align = self.ty_align(t)?;
            max_align = max_align.max(align);
            cursor = align_up_u128(cursor, align);
            offsets.push((u64::try_from(cursor).ok()?, size));
            cursor += u128::from(size);
        }
        let total = u64::try_from(align_up_u128(cursor, max_align)).ok()?;
        Some((offsets, total))
    }
}

fn align_up_u128(v: u128, align: u64) -> u128 {
    let a = u128::from(align);
    v.div_ceil(a) * a
}

/// The pointer value a stored word denotes: the null pointer
/// for the zero word, an address-only pointer otherwise.
fn ptr_value(word: u64) -> Value {
    if word == 0 {
        Value::Ref(RefTarget::Null)
    } else {
        Value::Ref(RefTarget::Address(word))
    }
}

/// The stored word a pointer value denotes; an error for a
/// pointer form that carries no address (those forms get
/// their addresses in M1-2).
fn word_of(value: &Value) -> InterpResult<u64> {
    match value {
        Value::Ref(RefTarget::Address(a)) => Ok(*a),
        Value::Ref(RefTarget::Null) => Ok(0),
        other => Err(InterpError::type_mismatch(
            "codec store",
            "an address-carrying pointer value",
            other.kind_name(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interp::GuestMemory;
    use crate::ir::{FloatTy, IntTy, UintTy};

    fn program() -> Program {
        let mut p = Program::default();
        // struct Padded { a: u8, b: i32, c: u8 } — size 12,
        // align 4, fields at 0 / 4 / 8.
        p.adt_layouts.insert("Padded".to_string(), (12, 4));
        p.adt_field_layouts.insert(
            "Padded".to_string(),
            vec![vec![(0, 1), (4, 4), (8, 1)]],
        );
        p.adt_field_tys.insert(
            "Padded".to_string(),
            vec![vec![
                Some(Ty::Uint(UintTy::U8)),
                Some(Ty::Int(IntTy::I32)),
                Some(Ty::Uint(UintTy::U8)),
            ]],
        );
        // enum Tagged { A(u32), B(u16) } — direct tag of one
        // byte at offset 4, discriminants 10 / 20, size 8.
        p.adt_layouts.insert("Tagged".to_string(), (8, 4));
        p.adt_field_layouts.insert(
            "Tagged".to_string(),
            vec![vec![(0, 4)], vec![(0, 2)]],
        );
        p.adt_tag_layouts.insert(
            "Tagged".to_string(),
            sparagmos_mir::EnumTag {
                offset: 4,
                size: 1,
                discriminants: vec![10, 20],
            },
        );
        p.adt_field_tys.insert(
            "Tagged".to_string(),
            vec![
                vec![Some(Ty::Uint(UintTy::U32))],
                vec![Some(Ty::Uint(UintTy::U16))],
            ],
        );
        // enum Niched { None, Some(u32) } — the niche is the
        // payload word itself: 0 encodes None.
        p.adt_layouts.insert("Niched".to_string(), (4, 4));
        p.adt_field_layouts
            .insert("Niched".to_string(), vec![vec![], vec![(0, 4)]]);
        p.adt_niches.insert(
            "Niched".to_string(),
            sparagmos_mir::EnumNiche {
                untagged_variant: 1,
                niche_variants: (0, 0),
                niche_start: 0,
                tag_field: 0,
                tag_bits: 32,
                niche_offset: 0,
            },
        );
        p.adt_field_tys.insert(
            "Niched".to_string(),
            vec![vec![], vec![Some(Ty::Uint(UintTy::U32))]],
        );
        // enum Signed { Neg, Zero, Pos } — a direct tag of
        // one byte at offset 0 whose discriminants are the
        // signed values -1 / 0 / 1, recorded as the
        // sign-extended bit patterns an `i8` discriminant
        // carries (the shape of `std::cmp::Ordering`).
        p.adt_layouts.insert("Signed".to_string(), (1, 1));
        p.adt_field_layouts.insert(
            "Signed".to_string(),
            vec![vec![], vec![], vec![]],
        );
        p.adt_tag_layouts.insert(
            "Signed".to_string(),
            sparagmos_mir::EnumTag {
                offset: 0,
                size: 1,
                discriminants: vec![u128::MAX, 0, 1],
            },
        );
        p.adt_field_tys.insert(
            "Signed".to_string(),
            vec![vec![], vec![], vec![]],
        );
        // union U { i: u32, f: f32 }
        p.adt_layouts.insert("U".to_string(), (4, 4));
        p.adt_debug_shapes.insert(
            "U".to_string(),
            sparagmos_mir::AdtDebugShape {
                kind: sparagmos_mir::AdtShapeKind::Union,
                variants: vec![sparagmos_mir::AdtDebugVariant {
                    name: "U".to_string(),
                    fields: vec![
                        sparagmos_mir::AdtDebugField {
                            name: None,
                            ty: "u32".to_string(),
                        },
                        sparagmos_mir::AdtDebugField {
                            name: None,
                            ty: "f32".to_string(),
                        },
                    ],
                }],
            },
        );
        p.adt_field_tys.insert(
            "U".to_string(),
            vec![vec![
                Some(Ty::Uint(UintTy::U32)),
                Some(Ty::Float(FloatTy::F32)),
            ]],
        );
        // struct Outer { inner: Padded, x: u16 } — size 16.
        p.adt_layouts.insert("Outer".to_string(), (16, 4));
        p.adt_field_layouts.insert(
            "Outer".to_string(),
            vec![vec![(0, 12), (12, 2)]],
        );
        p.adt_field_tys.insert(
            "Outer".to_string(),
            vec![vec![
                Some(Ty::Adt("Padded".to_string())),
                Some(Ty::Uint(UintTy::U16)),
            ]],
        );
        p
    }

    fn mem() -> GuestMemory {
        GuestMemory::with_sizes(1 << 20, 1 << 16, 1 << 16).unwrap()
    }

    #[test]
    fn scalar_round_trips_at_every_width() {
        let p = program();
        let codec = Codec::new(&p);
        let mut m = mem();
        let cases: Vec<(Ty, Value)> = vec![
            (Ty::Bool, Value::Bool(true)),
            (Ty::Int(IntTy::I8), Value::Int(-5)),
            (Ty::Int(IntTy::I16), Value::Int(-300)),
            (Ty::Int(IntTy::I32), Value::Int(70_000)),
            (Ty::Int(IntTy::I64), Value::Int(-(1i128 << 40))),
            (Ty::Int(IntTy::I128), Value::Int(i128::MIN + 3)),
            (Ty::Int(IntTy::Isize), Value::Int(-42)),
            (Ty::Uint(UintTy::U8), Value::Uint(200)),
            (Ty::Uint(UintTy::U16), Value::Uint(60_000)),
            (Ty::Uint(UintTy::U32), Value::Uint(4_000_000_000)),
            (Ty::Uint(UintTy::U64), Value::Uint(u128::from(u64::MAX - 1))),
            (Ty::Uint(UintTy::U128), Value::Uint((1u128 << 100) + 7)),
            (Ty::Uint(UintTy::Usize), Value::Uint(1 << 40)),
            (Ty::Float(FloatTy::F16), Value::Float(1.5)),
            (Ty::Float(FloatTy::F32), Value::Float(1.25)),
            (Ty::Float(FloatTy::F64), Value::Float(-0.5)),
            (
                Ty::Float(FloatTy::F128),
                Value::Float128(0x3fff_0000_0000_0000_0000_0000_0000_0000),
            ),
        ];
        for (ty, value) in &cases {
            let addr = m.alloc(16, 16).unwrap();
            codec.store(&mut m, addr, ty, value).unwrap();
            let back = codec.load(&m, addr, ty).unwrap();
            assert_eq!(&back, value, "round trip of {ty:?}");
            m.dealloc(addr, 16, 16);
        }
    }

    #[test]
    fn padded_adt_round_trip_and_padding_stays_uninit() {
        let p = program();
        let codec = Codec::new(&p);
        let mut m = mem();
        let addr = m.alloc(12, 4).unwrap();
        let ty = Ty::Adt("Padded".to_string());
        let value = Value::Enum {
            variant: 0,
            fields: vec![Value::Uint(0xAB), Value::Int(-7), Value::Uint(0xCD)],
        };
        codec.store(&mut m, addr, &ty, &value).unwrap();
        assert_eq!(codec.load(&m, addr, &ty).unwrap(), value);
        let bytes = m.read_bytes_maybe(addr, 12).unwrap();
        assert_eq!(bytes[0], Some(0xAB));
        // Padding between field 0 and field 1 was never
        // written.
        assert_eq!(bytes[1], None);
        assert_eq!(bytes[2], None);
        assert_eq!(bytes[3], None);
        assert_eq!(bytes[4], Some(0xF9)); // -7i32 little-endian
        assert_eq!(bytes[8], Some(0xCD));
    }

    #[test]
    fn byte_array_loads_as_bytes() {
        let p = program();
        let codec = Codec::new(&p);
        let mut m = mem();
        // A large byte array loads in the compact byte
        // form, not one value per byte.
        let n = BYTES_LOAD_MIN + 4;
        let addr = m.alloc(n, 1).unwrap();
        let ty = Ty::Array(Box::new(Ty::Uint(UintTy::U8)), n);
        let value = Value::Bytes((0..n).map(|i| (i % 251) as u8).collect());
        codec.store(&mut m, addr, &ty, &value).unwrap();
        assert_eq!(codec.load(&m, addr, &ty).unwrap(), value);
        // A tuple of byte values stores to the same image
        // and loads back as the byte form.
        let tuple = Value::Tuple(
            (0..n).map(|i| Value::Uint(u128::from((i % 251) as u8))).collect(),
        );
        codec.store(&mut m, addr, &ty, &tuple).unwrap();
        assert_eq!(codec.load(&m, addr, &ty).unwrap(), value);
        // A span with an uninitialised byte keeps the
        // element-wise load: under the lenient codec the
        // hole reads as `Uninit`, the written bytes as
        // their values.
        let addr2 = m.alloc(5, 1).unwrap();
        let ty5 = Ty::Array(Box::new(Ty::Uint(UintTy::U8)), 5);
        let partial = Value::Tuple(vec![
            Value::Uint(1),
            Value::Uninit,
            Value::Uint(3),
            Value::Uint(4),
            Value::Uint(5),
        ]);
        codec.store(&mut m, addr2, &ty5, &partial).unwrap();
        let lenient = Codec::lenient(&p);
        assert_eq!(lenient.load(&m, addr2, &ty5).unwrap(), partial);
        // A small byte array keeps the element form.
        let addr3 = m.alloc(5, 1).unwrap();
        let small = Value::Bytes(vec![9, 7, 5, 3, 1]);
        codec.store(&mut m, addr3, &ty5, &small).unwrap();
        assert_eq!(
            codec.load(&m, addr3, &ty5).unwrap(),
            Value::Tuple(vec![
                Value::Uint(9),
                Value::Uint(7),
                Value::Uint(5),
                Value::Uint(3),
                Value::Uint(1),
            ])
        );
    }

    #[test]
    fn tuple_uses_the_recorded_layout() {
        let mut p = program();
        // (i16, i32, i16) as the compiler lays it out: the
        // i32 first at 0, then the two i16s at 4 and 6;
        // total size 8. The declaration-order walk would
        // put the i32 at 4 and the total at 12.
        let elems = vec![
            Ty::Int(IntTy::I16),
            Ty::Int(IntTy::I32),
            Ty::Int(IntTy::I16),
        ];
        p.tuple_layouts
            .insert(elems.clone(), (8, vec![(4, 2), (0, 4), (6, 2)]));
        let codec = Codec::new(&p);
        let mut m = mem();
        let addr = m.alloc(8, 4).unwrap();
        let ty = Ty::Tuple(elems);
        let value = Value::Tuple(vec![
            Value::Int(40),
            Value::Int(41),
            Value::Int(42),
        ]);
        codec.store(&mut m, addr, &ty, &value).unwrap();
        // The i32's bytes sit at offset 0, the first i16's
        // at offset 4.
        let mut word = [0u8; 4];
        m.read_bytes(addr, &mut word).unwrap();
        assert_eq!(i32::from_le_bytes(word), 41);
        let mut half = [0u8; 2];
        m.read_bytes(addr + 4, &mut half).unwrap();
        assert_eq!(i16::from_le_bytes(half), 40);
        assert_eq!(codec.load(&m, addr, &ty).unwrap(), value);
    }

    #[test]
    fn direct_tag_enum_round_trip() {
        let p = program();
        let codec = Codec::new(&p);
        let mut m = mem();
        let addr = m.alloc(8, 4).unwrap();
        let ty = Ty::Adt("Tagged".to_string());
        let b = Value::Enum {
            variant: 1,
            fields: vec![Value::Uint(0xBEEF)],
        };
        codec.store(&mut m, addr, &ty, &b).unwrap();
        let mut tag = [0u8; 1];
        m.read_bytes(addr + 4, &mut tag).unwrap();
        assert_eq!(tag, [20]);
        assert_eq!(codec.load(&m, addr, &ty).unwrap(), b);
        let a = Value::Enum {
            variant: 0,
            fields: vec![Value::Uint(0xDEAD_BEEF)],
        };
        codec.store(&mut m, addr, &ty, &a).unwrap();
        m.read_bytes(addr + 4, &mut tag).unwrap();
        assert_eq!(tag, [10]);
        assert_eq!(codec.load(&m, addr, &ty).unwrap(), a);
    }

    #[test]
    fn niched_enum_round_trip() {
        let p = program();
        let codec = Codec::new(&p);
        let mut m = mem();
        let addr = m.alloc(4, 4).unwrap();
        let ty = Ty::Adt("Niched".to_string());
        let some = Value::Enum {
            variant: 1,
            fields: vec![Value::Uint(7)],
        };
        codec.store(&mut m, addr, &ty, &some).unwrap();
        assert_eq!(codec.load(&m, addr, &ty).unwrap(), some);
        let none = Value::Enum {
            variant: 0,
            fields: vec![],
        };
        codec.store(&mut m, addr, &ty, &none).unwrap();
        let mut word = [0u8; 4];
        m.read_bytes(addr, &mut word).unwrap();
        assert_eq!(word, [0, 0, 0, 0]);
        assert_eq!(codec.load(&m, addr, &ty).unwrap(), none);
    }

    #[test]
    fn union_cross_field_write_and_read() {
        let p = program();
        let codec = Codec::new(&p);
        let mut m = mem();
        let addr = m.alloc(4, 4).unwrap();
        let ty = Ty::Adt("U".to_string());
        // Write through the u32 field: 1.5f32's bit pattern.
        let value = Value::Enum {
            variant: 0,
            fields: vec![Value::Uint(0x3FC0_0000), Value::Uninit],
        };
        codec.store(&mut m, addr, &ty, &value).unwrap();
        // The union as bytes.
        assert_eq!(
            codec.load(&m, addr, &ty).unwrap(),
            Value::UnionBytes {
                bytes: vec![Some(0x00), Some(0x00), Some(0xC0), Some(0x3F)],
            }
        );
        // Read through the f32 field at the same address.
        assert_eq!(
            codec.load(&m, addr, &Ty::Float(FloatTy::F32)).unwrap(),
            Value::Float(1.5)
        );
        // And back the other way.
        codec
            .store(&mut m, addr, &Ty::Float(FloatTy::F32), &Value::Float(-2.5))
            .unwrap();
        assert_eq!(
            codec.load(&m, addr, &Ty::Uint(UintTy::U32)).unwrap(),
            Value::Uint(u128::from((-2.5f32).to_bits()))
        );
    }

    #[test]
    fn tuple_and_array_round_trips() {
        let p = program();
        let codec = Codec::new(&p);
        let mut m = mem();
        let addr = m.alloc(16, 8).unwrap();
        let tuple_ty = Ty::Tuple(vec![Ty::Uint(UintTy::U8), Ty::Uint(UintTy::U32)]);
        let tuple = Value::Tuple(vec![Value::Uint(9), Value::Uint(0xDEAD_BEEF)]);
        codec.store(&mut m, addr, &tuple_ty, &tuple).unwrap();
        assert_eq!(codec.load(&m, addr, &tuple_ty).unwrap(), tuple);
        // The u32 field sits at offset 4 in the natural
        // layout.
        let mut word = [0u8; 4];
        m.read_bytes(addr + 4, &mut word).unwrap();
        assert_eq!(u32::from_le_bytes(word), 0xDEAD_BEEF);

        let array_ty = Ty::Array(Box::new(Ty::Int(IntTy::I16)), 3);
        let array = Value::Tuple(vec![Value::Int(-1), Value::Int(2), Value::Int(-3)]);
        codec.store(&mut m, addr, &array_ty, &array).unwrap();
        assert_eq!(codec.load(&m, addr, &array_ty).unwrap(), array);
    }

    #[test]
    fn pointer_and_fat_pointer_round_trips() {
        let p = program();
        let codec = Codec::new(&p);
        let mut m = mem();
        let addr = m.alloc(16, 8).unwrap();
        let thin_ty = Ty::Ref(Box::new(Ty::Uint(UintTy::U8)));
        let thin = Value::Ref(RefTarget::Address(0x1234_5000));
        codec.store(&mut m, addr, &thin_ty, &thin).unwrap();
        assert_eq!(codec.load(&m, addr, &thin_ty).unwrap(), thin);
        let null = Value::Ref(RefTarget::Null);
        codec.store(&mut m, addr, &thin_ty, &null).unwrap();
        assert_eq!(codec.load(&m, addr, &thin_ty).unwrap(), null);

        let fat_ty = Ty::Ref(Box::new(Ty::Slice(Box::new(Ty::Uint(UintTy::U8)))));
        let fat = Value::FatRef {
            base: Box::new(Value::Ref(RefTarget::Address(0x9000))),
            len: 5,
        };
        codec.store(&mut m, addr, &fat_ty, &fat).unwrap();
        assert_eq!(codec.load(&m, addr, &fat_ty).unwrap(), fat);
    }

    #[test]
    fn nested_adt_round_trip() {
        let p = program();
        let codec = Codec::new(&p);
        let mut m = mem();
        let addr = m.alloc(16, 4).unwrap();
        let ty = Ty::Adt("Outer".to_string());
        let value = Value::Enum {
            variant: 0,
            fields: vec![
                Value::Enum {
                    variant: 0,
                    fields: vec![Value::Uint(1), Value::Int(-2), Value::Uint(3)],
                },
                Value::Uint(0xBEEF),
            ],
        };
        codec.store(&mut m, addr, &ty, &value).unwrap();
        assert_eq!(codec.load(&m, addr, &ty).unwrap(), value);
    }

    #[test]
    fn init_map_violations_are_errors() {
        let p = program();
        let codec = Codec::new(&p);
        let mut m = mem();
        let addr = m.alloc(8, 8).unwrap();
        // Nothing written: a load is the uninitialised-read
        // error.
        assert!(matches!(
            codec.load(&m, addr, &Ty::Uint(UintTy::U32)),
            Err(InterpError::UninitializedRead { .. })
        ));
        // A partially written span still violates.
        codec
            .store(&mut m, addr, &Ty::Uint(UintTy::U8), &Value::Uint(1))
            .unwrap();
        assert!(codec.load(&m, addr, &Ty::Uint(UintTy::U32)).is_err());
        // A zeroed allocation reads as zero.
        let zaddr = m.alloc_zeroed(8, 8).unwrap();
        assert_eq!(
            codec.load(&m, zaddr, &Ty::Uint(UintTy::U32)).unwrap(),
            Value::Uint(0)
        );
        // Storing the uninit marker restores the violation.
        codec
            .store(&mut m, zaddr, &Ty::Uint(UintTy::U32), &Value::Uint(9))
            .unwrap();
        codec
            .store(&mut m, zaddr, &Ty::Uint(UintTy::U32), &Value::Uninit)
            .unwrap();
        assert!(codec.load(&m, zaddr, &Ty::Uint(UintTy::U32)).is_err());
    }
    #[test]
    fn lenient_load_decodes_uninit_leaves_per_field() {
        let p = program();
        let strict = Codec::new(&p);
        let lenient = Codec::lenient(&p);
        let mut m = mem();
        // A tuple (u32, u16) with only its first element
        // stored: the strict load fails the whole value, the
        // lenient load decodes the unwritten element as
        // `Uninit` — the frame store's per-field semantics.
        let ty = Ty::Tuple(vec![Ty::Uint(UintTy::U32), Ty::Uint(UintTy::U16)]);
        let addr = m.alloc(8, 4).unwrap();
        strict
            .store(&mut m, addr, &Ty::Uint(UintTy::U32), &Value::Uint(7))
            .unwrap();
        assert!(strict.load(&m, addr, &ty).is_err());
        assert_eq!(
            lenient.load(&m, addr, &ty).unwrap(),
            Value::Tuple(vec![Value::Uint(7), Value::Uninit]),
        );
        // A wholly uninitialised span decodes as `Uninit` at
        // scalar and pointer types; a struct decodes per
        // field, each field `Uninit`.
        let addr = m.alloc(16, 8).unwrap();
        assert_eq!(
            lenient.load(&m, addr, &Ty::Uint(UintTy::U64)).unwrap(),
            Value::Uninit,
        );
        assert_eq!(
            lenient.load(&m, addr, &Ty::Adt("Padded".to_string())).unwrap(),
            Value::Enum {
                variant: 0,
                fields: vec![Value::Uninit, Value::Uninit, Value::Uninit],
            },
        );
        assert_eq!(
            lenient
                .load(&m, addr, &Ty::Ref(Box::new(Ty::Uint(UintTy::U8))))
                .unwrap(),
            Value::Uninit,
        );
        // An enum whose tag was never written decodes whole,
        // where the strict load errors on the tag read.
        let tagged = Ty::Adt("Tagged".to_string());
        assert!(strict.load(&m, addr, &tagged).is_err());
        assert_eq!(lenient.load(&m, addr, &tagged).unwrap(), Value::Uninit);
        // A union with no written byte decodes as `Uninit`
        // leniently, as the maybe-image strictly.
        let union_ty = Ty::Adt("U".to_string());
        assert!(matches!(
            strict.load(&m, addr, &union_ty).unwrap(),
            Value::UnionBytes { .. }
        ));
        assert_eq!(lenient.load(&m, addr, &union_ty).unwrap(), Value::Uninit);
        // A fat pointer with only its base word stored: the
        // strict load errors on the length word, the lenient
        // load decodes the pointer as `Uninit`.
        let fat = Ty::Ref(Box::new(Ty::Slice(Box::new(Ty::Uint(UintTy::U8)))));
        strict
            .store(
                &mut m,
                addr,
                &Ty::Ref(Box::new(Ty::Uint(UintTy::U8))),
                &Value::Ref(RefTarget::Address(0x4000)),
            )
            .unwrap();
        assert!(strict.load(&m, addr, &fat).is_err());
        assert_eq!(lenient.load(&m, addr, &fat).unwrap(), Value::Uninit);
    }

    #[test]
    #[test]
    fn signed_discriminant_tag_round_trips() {
        // A tag whose discriminants are signed (recorded as
        // sign-extended bit patterns) stores only the tag's
        // low bytes; the load must compare in the tag's own
        // width or the negative variants name no variant.
        let program = program();
        let codec = Codec::new(&program);
        let mut mem = mem();
        let ty = Ty::Adt("Signed".to_string());
        for variant in 0..3u32 {
            let value = Value::Enum {
                variant,
                fields: vec![],
            };
            let addr = mem.alloc(16, 16).unwrap();
            codec.store(&mut mem, addr, &ty, &value).unwrap();
            let back = codec.load(&mem, addr, &ty).unwrap();
            mem.dealloc(addr, 16, 16);
            assert_eq!(back, value, "variant {variant}");
        }
    }

    #[test]
    fn encodable_separates_plain_data_from_model_forms() {
        let p = program();
        let codec = Codec::new(&p);
        let padded = Ty::Adt("Padded".to_string());
        // Plain data encodes.
        assert!(codec.encodable(
            &padded,
            &Value::Enum {
                variant: 0,
                fields: vec![Value::Uint(1), Value::Int(-1), Value::Uint(2)],
            },
        ));
        assert!(codec.encodable(&Ty::Uint(UintTy::U64), &Value::Uint(3)));
        assert!(codec.encodable(
            &Ty::Ref(Box::new(Ty::Uint(UintTy::U8))),
            &Value::Ref(RefTarget::Address(0x1000)),
        ));
        assert!(codec.encodable(
            &Ty::FnPtr,
            &Value::Ref(RefTarget::Address(0x1000)),
        ));
        // The collection trap: an enum whose fields are an
        // element list, at an ADT whose declared rows are the
        // struct's fields — the counts or kinds disagree, so
        // the value is a model form, not the struct's image.
        assert!(!codec.encodable(
            &padded,
            &Value::Enum {
                variant: 0,
                fields: vec![Value::Uint(1), Value::Uint(2)],
            },
        ));
        assert!(!codec.encodable(
            &padded,
            &Value::Enum {
                variant: 0,
                fields: vec![
                    Value::Ref(RefTarget::Address(0x1000)),
                    Value::Uint(2),
                    Value::Uint(3),
                ],
            },
        ));
        // A pointer in target spelling has no word yet.
        assert!(!codec.encodable(
            &Ty::Ref(Box::new(Ty::Uint(UintTy::U8))),
            &Value::Ref(RefTarget::Static {
                name: "S".to_string(),
                projection: Vec::new(),
            }),
        ));
        // A function item's name is not its address (M1-5).
        assert!(!codec.encodable(&Ty::FnPtr, &Value::FnPtr(0x1000)));
        // Sparse and repeated forms, closures: no byte image.
        assert!(!codec.encodable(
            &Ty::Array(Box::new(Ty::Uint(UintTy::U8)), 4),
            &Value::SparseVec {
                elems: Vec::new(),
                len: 4,
                cap: 4,
            },
        ));
        assert!(!codec.encodable(
            &Ty::Array(Box::new(Ty::Uint(UintTy::U8)), 4),
            &Value::Repeated {
                elem: Box::new(Value::Uint(0)),
                len: 4,
                overrides: Vec::new(),
            },
        ));
        assert!(!codec.encodable(
            &Ty::Closure("c".to_string(), 0),
            &Value::Closure {
                def: "c".to_string(),
                env: Vec::new(),
            },
        ));
        // A bare string value at an ADT type is the String
        // model form, not the struct's image.
        assert!(!codec.encodable(&padded, &Value::Str("x".to_string())));
    }
}
