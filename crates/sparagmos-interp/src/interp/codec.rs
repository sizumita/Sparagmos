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
//! are `Interpreter` methods because they price pointers
//! through the legacy synthetic-address machinery; a pointer
//! leaf here is simply the address word, which is the byte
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
pub(crate) struct Codec<'p> {
    program: &'p Program,
}

impl<'p> Codec<'p> {
    pub(crate) fn new(program: &'p Program) -> Self {
        Codec { program }
    }

    // ------------------------------------------------ loads

    /// Decode the value of type `ty` from the bytes at
    /// `addr`.
    pub(crate) fn load(&self, mem: &GuestMemory, addr: u64, ty: &Ty) -> InterpResult<Value> {
        match ty {
            Ty::Unit => Ok(Value::Unit),
            Ty::Bool | Ty::Int(_) | Ty::Uint(_) | Ty::Float(_) => {
                let shape = scalar_shape_of_ty(ty).expect("a scalar type has a scalar shape");
                let bits = self.read_scalar_bits(mem, addr, shape.bits())?;
                self.decode_scalar(bits, &shape)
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
                for (t, &(off, _)) in ts.iter().zip(offsets.iter()) {
                    items.push(self.load(mem, addr + off, t)?);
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
                let mut items = Vec::with_capacity(*n as usize);
                for i in 0..*n {
                    items.push(self.load(mem, addr + i * stride, elem)?);
                }
                Ok(Value::Tuple(items))
            }
            Ty::Adt(name) => self.load_adt(mem, addr, name),
            Ty::Ref(pointee) => self.load_ref(mem, addr, pointee),
            Ty::FnPtr => Ok(ptr_value(self.read_word(mem, addr)?)),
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
                let base = self.read_word(mem, addr)?;
                let len = self.read_word(mem, addr + 8)?;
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
            _ => Ok(ptr_value(self.read_word(mem, addr)?)),
        }
    }

    fn load_adt(&self, mem: &GuestMemory, addr: u64, name: &str) -> InterpResult<Value> {
        if self.is_union(name) {
            return self.load_union(mem, addr, name);
        }
        let key = self.layout_key(name).ok_or_else(|| {
            InterpError::type_mismatch(
                "codec load",
                "an ADT with a recorded layout",
                name.to_string(),
            )
        })?;
        let variant = if let Some(tag) = self.program.adt_tag_layouts.get(&key) {
            let raw = self.read_uint(mem, addr + tag.offset, tag.size)?;
            tag.discriminants
                .iter()
                .position(|&d| d == raw)
                .ok_or_else(|| {
                    InterpError::type_mismatch(
                        "codec load",
                        "a stored tag naming a variant",
                        format!("tag value {raw} of {name}"),
                    )
                })? as u32
        } else if let Some(niche) = self.program.adt_niches.get(&key) {
            let raw = self.read_uint(mem, addr + niche.niche_offset, u64::from(niche.tag_bits / 8))?;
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
        for (i, &(off, _size)) in rows.iter().enumerate() {
            let fty = tys.get(i).and_then(|t| t.as_ref()).ok_or_else(|| {
                InterpError::type_mismatch(
                    "codec load",
                    "a recorded (non-generic) field type",
                    format!("{name} variant {variant} field {i}"),
                )
            })?;
            fields.push(self.load(mem, addr + off, fty)?);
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
                for ((t, item), &(off, _)) in ts.iter().zip(items.iter()).zip(offsets.iter()) {
                    self.store(mem, addr + off, t, item)?;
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
                }
                let stride = self.ty_size(elem).ok_or_else(|| {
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
            Ty::Adt(name) => self.store_adt(mem, addr, name, value),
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

    fn store_adt(
        &self,
        mem: &mut GuestMemory,
        addr: u64,
        name: &str,
        value: &Value,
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
        let key = self.layout_key(name).ok_or_else(|| {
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
            let fty = tys.get(i).and_then(|t| t.as_ref()).ok_or_else(|| {
                InterpError::type_mismatch(
                    "codec store",
                    "a recorded (non-generic) field type",
                    format!("{name} variant {variant} field {i}"),
                )
            })?;
            if matches!(field, Value::Uninit) {
                mem.mark_uninit(addr + off, size)?;
            } else {
                self.store(mem, addr + off, fty, field)?;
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
            if *variant >= niche.niche_variants.0 && *variant <= niche.niche_variants.1 {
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
    /// `adt_instance_key` applies, without its cache).
    fn layout_key(&self, name: &str) -> Option<String> {
        let program = self.program;
        if program.adt_layouts.contains_key(name) || program.adt_debug_shapes.contains_key(name) {
            return Some(name.to_string());
        }
        let mut found: Option<String> = None;
        let mut ambiguous = false;
        for key in program.adt_layouts.keys().chain(program.adt_debug_shapes.keys()) {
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
        } else {
            found
        }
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

    /// The natural layout of a tuple type: `(offset, size)`
    /// per field and the total size, computed with the
    /// arithmetic of `address.rs`'s `tuple_layout` (see the
    /// module doc for why the natural walk is what M1-1 has).
    fn tuple_layout(&self, ts: &[Ty]) -> Option<(Vec<(u64, u64)>, u64)> {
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
}
