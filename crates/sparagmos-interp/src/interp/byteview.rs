//! Byte-level views over scalar storage.

use super::*;
use crate::error::{InterpError, InterpResult};

use crate::value::{RefProj, RefTarget, Value};

/// Whether a target projection denotes the root position
/// itself: no step of it moves the position. A recorded
/// denomination (see [`RefProj::View`]) names the type of
/// the value at the position; it does not move it, so a
/// projection of denomination steps only is a root
/// projection for every consumer that asks where a target
/// points (the byte view's root judgements below).
fn projection_denotes_root(projection: &[RefProj]) -> bool {
    projection
        .iter()
        .all(|s| matches!(s, RefProj::View(_)))
}

thread_local! {
    /// Whether the byte store currently running may retain
    /// an enum value's uncovered bytes in its trailing byte
    /// image (see `enum_retained_image`). The target store
    /// entries arm it for the duration of one store (see
    /// `RetentionGuard`): a store into a guest storage
    /// position, denominated in the storage's own type, is
    /// one half of a byte-denominated exchange whose other
    /// half reads the bytes back through the same view, so
    /// the bytes must survive in the value while no
    /// variant's fields hold them. A composition over a
    /// value through a foreign view (a transmuted struct or
    /// union written field by field) does not arm it: there
    /// a byte no variant covers is padding by the view's
    /// own judgement, and retaining it would leave the
    /// composed value carrying an image its typed readers
    /// never wrote.
    static ENUM_RETENTION_ARMED: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Whether byte retention is armed for the store running
/// on this thread (see `ENUM_RETENTION_ARMED`).
fn enum_retention_armed() -> bool {
    ENUM_RETENTION_ARMED.with(|c| c.get())
}

/// Arm byte retention for the duration of one target
/// store (see `ENUM_RETENTION_ARMED`); the previous state
/// is restored on drop, so nested stores compose.
struct RetentionGuard(bool);

impl RetentionGuard {
    fn arm() -> Self {
        RetentionGuard(ENUM_RETENTION_ARMED.with(|c| c.replace(true)))
    }
}

impl Drop for RetentionGuard {
    fn drop(&mut self) {
        ENUM_RETENTION_ARMED.with(|c| c.set(self.0));
    }
}

impl<'a> Interpreter<'a> {
    // ----- byte view of a value's storage ----------------------
    //
    // A raw byte pointer displaced into the middle of a value's
    // storage (a `*const u8` cast of an array's address, advanced
    // past an element boundary; a byte pointer into a struct
    // field's interior) denotes a byte position in the storage
    // of the value the target place or static holds. The load /
    // store path resolves such a position through the value's
    // declared type and the layout tables the driver recorded:
    // the position is walked from the base of the value, scalar
    // by scalar, array element by array element, ADT field by
    // ADT field (through the per-variant field spans of
    // `Program::adt_field_layouts`), and the byte it lands in is
    // read or spliced there. The view judges a position only
    // when every step is determined by recorded layout: an
    // enum's tag position (through `Program::adt_tag_layouts`)
    // is the discriminant's own bytes, a position in the
    // padding between an ADT's fields reads as the model's
    // indeterminate value and refuses a write, one outside the
    // value's storage is an explicit error, and a position
    // whose layout is not recorded (a tuple's interior,
    // an ADT with no field-layout entry, an allocation's raw
    // bytes) is left to the existing paths unchanged. Composing
    // the position from the base — never decomposing it into an
    // element index plus a within-element offset at offset time —
    // is what keeps a read that crosses an element boundary
    // exact: the walk crosses into the next element because the
    // flat position does.

    /// The layout the byte view descends by (see
    /// [`Self::byte_layout_of_ty`] and [`Self::byte_layout_of_tag`]).
    /// A scalar's bytes are its own declared width's: an integer's
    /// low bytes, a float's bit pattern at its own width (an `f32`
    /// field's bytes are its `f32` bits, not the widened `f64`
    /// storage's), a `char`'s code point.
    fn byte_layout_of_ty(&self, ty: &Ty) -> Option<ByteLayout> {
        Some(match ty {
            Ty::Bool => ByteLayout::Scalar(ByteScalar::Bool),
            Ty::Int(t) => ByteLayout::Scalar(ByteScalar::Int(*t)),
            Ty::Uint(t) => ByteLayout::Scalar(ByteScalar::Uint(*t)),
            Ty::Float(t) => ByteLayout::Scalar(ByteScalar::Float(*t)),
            Ty::Array(elem, n) => {
                let elem_layout = self.byte_layout_of_ty(elem)?;
                // The element size prices through the full
                // walk: an element type may name an ADT by
                // its bare definition name (the IR types
                // erase generic arguments), whose size only
                // the instance-resolving walk prices (see
                // `ty_size_full`).
                let elem_size = usize::try_from(self.ty_size_full(elem)?).ok()?;
                ByteLayout::Seq(
                    Box::new(elem_layout),
                    elem_size,
                    usize::try_from(*n).ok()?,
                )
            }
            Ty::Tuple(ts) => {
                // A tuple's fields sit at the declaration-order
                // layout the value model stores them in (see
                // `Interpreter::tuple_layout`): the layout is
                // the fields' own layouts at those offsets, so
                // the byte view walks a tuple's storage field
                // by field, as it walks an ADT's through its
                // recorded rows.
                let (spans, total) = self.tuple_layout(ts)?;
                let mut fields = Vec::with_capacity(ts.len());
                for (field, &(off, size)) in ts.iter().zip(spans.iter()) {
                    let layout = self.byte_layout_of_ty(field)?;
                    fields.push((
                        usize::try_from(off).ok()?,
                        usize::try_from(size).ok()?,
                        layout,
                    ));
                }
                ByteLayout::Fields(fields, usize::try_from(total).ok()?)
            }
            Ty::Ref(pointee) => {
                // A pointer's storage is its address word,
                // priced through the address model (see
                // `pointer_scalar_bits`); a fat pointer's is
                // the address word and the metadata word in
                // sequence.
                let word = ByteLayout::Scalar(ByteScalar::Ptr);
                let fat = match &**pointee {
                    Ty::Slice(_) | Ty::Str => true,
                    Ty::Adt(name) => name.starts_with("dyn "),
                    _ => false,
                };
                if fat {
                    ByteLayout::Seq(Box::new(word), 8, 2)
                } else {
                    word
                }
            }
            Ty::Adt(name) => ByteLayout::Adt(
                // The IR's ADT types carry only the
                // definition's name, while the layout tables
                // are keyed by the rendered instance name:
                // denominate the layout by the instance the
                // name denotes in this program (see
                // `adt_instance_key`). An ambiguous or
                // unrecorded name keeps the bare name, and
                // every lookup below declines as before.
                self.adt_instance_key(name)
                    .unwrap_or_else(|| name.clone()),
            ),
            _ => return None,
        })
    }

    /// The byte layout of an ADT field, from its recorded
    /// tag. A field whose tag names a type with no recorded
    /// layout — a newtype wrapper the conversion never laid
    /// out as its own instance, such as the standard
    /// library's niche newtypes — falls back to the layout
    /// of the scalar leaf the stored value itself holds:
    /// the value model flattens such a wrapper to its leaf,
    /// and the field's recorded slot size fixes the leaf's
    /// width.
    fn field_byte_layout(
        &self,
        name: &str,
        variant: usize,
        field: usize,
        slot_size: usize,
        value: &Value,
    ) -> Option<ByteLayout> {
        let tag = self.adt_field_tag(name, variant, field)?;
        let resolved = self.byte_layout_of_tag(&tag);
        // A newtype over a scalar leaf — a single-field ADT
        // whose only field is a scalar of the slot's width —
        // is stored as the leaf itself in the value model
        // (the standard library's niche newtypes, flattened
        // by the builtins that construct them), so its byte
        // layout is the leaf's, whatever form the slot
        // currently holds.
        if let Some(ByteLayout::Adt(inner)) = &resolved {
            if let Some(rows) = self.program().adt_field_layouts.get(inner) {
                if rows.len() == 1 && rows[0].len() == 1 {
                    if let Some(inner_tag) = self.adt_field_tag(inner, 0, 0) {
                        if let Some(ByteLayout::Scalar(scalar)) =
                            self.byte_layout_of_tag(&inner_tag)
                        {
                            if scalar.width() == slot_size {
                                return Some(ByteLayout::Scalar(scalar));
                            }
                        }
                    }
                }
            }
        }
        if let Some(layout) = resolved {
            // A layout the value's own form cannot walk — an
            // ADT layout over a scalar leaf, the flattened
            // newtype case — is not the field's layout here.
            if !matches!(layout, ByteLayout::Adt(_))
                || !matches!(
                    value,
                    Value::Uint(_)
                        | Value::Int(_)
                        | Value::Float(_)
                        | Value::Float128(_)
                        | Value::Bool(_)
                )
            {
                return Some(layout);
            }
        }
        let scalar = match value {
            Value::Uint(_) => ByteScalar::Uint(match slot_size {
                1 => UintTy::U8,
                2 => UintTy::U16,
                4 => UintTy::U32,
                8 => UintTy::U64,
                16 => UintTy::U128,
                _ => return None,
            }),
            Value::Int(_) => ByteScalar::Int(match slot_size {
                1 => IntTy::I8,
                2 => IntTy::I16,
                4 => IntTy::I32,
                8 => IntTy::I64,
                16 => IntTy::I128,
                _ => return None,
            }),
            Value::Float(_) => ByteScalar::Float(match slot_size {
                2 => FloatTy::F16,
                4 => FloatTy::F32,
                8 => FloatTy::F64,
                _ => return None,
            }),
            Value::Float128(_) if slot_size == 16 => {
                ByteScalar::Float(FloatTy::F128)
            }
            Value::Bool(_) if slot_size == 1 => ByteScalar::Bool,
            _ => return None,
        };
        Some(ByteLayout::Scalar(scalar))
    }

    /// The byte layout of a field type named by its recorded
    /// debug-shape tag (see [`Self::byte_layout_of_ty`]): the
    /// scalar and array tags resolve structurally, an ADT tag
    /// resolves when the instance has a recorded field layout,
    /// and anything else (a tuple tag, a pointer tag, an unsized
    /// tag) has no byte layout here.
    fn byte_layout_of_tag(&self, tag: &str) -> Option<ByteLayout> {
        let tag = tag.trim();
        if let Some(cached) = self.byte_layout_cache.borrow().get(tag) {
            return cached.clone();
        }
        let resolved = self.byte_layout_of_tag_uncached(tag);
        self.byte_layout_cache
            .borrow_mut()
            .insert(tag.to_string(), resolved.clone());
        resolved
    }

    fn byte_layout_of_tag_uncached(&self, tag: &str) -> Option<ByteLayout> {
        let tag = tag.trim();
        let scalar = match tag {
            "bool" => Some(ByteScalar::Bool),
            "char" => Some(ByteScalar::Char),
            "i8" => Some(ByteScalar::Int(IntTy::I8)),
            "i16" => Some(ByteScalar::Int(IntTy::I16)),
            "i32" => Some(ByteScalar::Int(IntTy::I32)),
            "i64" => Some(ByteScalar::Int(IntTy::I64)),
            "i128" => Some(ByteScalar::Int(IntTy::I128)),
            "isize" => Some(ByteScalar::Int(IntTy::Isize)),
            "u8" => Some(ByteScalar::Uint(UintTy::U8)),
            "u16" => Some(ByteScalar::Uint(UintTy::U16)),
            "u32" => Some(ByteScalar::Uint(UintTy::U32)),
            "u64" => Some(ByteScalar::Uint(UintTy::U64)),
            "u128" => Some(ByteScalar::Uint(UintTy::U128)),
            "usize" => Some(ByteScalar::Uint(UintTy::Usize)),
            "f16" => Some(ByteScalar::Float(FloatTy::F16)),
            "f32" => Some(ByteScalar::Float(FloatTy::F32)),
            "f64" => Some(ByteScalar::Float(FloatTy::F64)),
            "f128" => Some(ByteScalar::Float(FloatTy::F128)),
            _ => None,
        };
        if let Some(scalar) = scalar {
            return Some(ByteLayout::Scalar(scalar));
        }
        if tag.starts_with('[') && tag.ends_with(']') {
            let inner = &tag[1..tag.len() - 1];
            let (elem_tag, count) = inner.rsplit_once(';')?;
            let elem_tag = elem_tag.trim();
            let count: usize = count.trim().parse().ok()?;
            let elem_layout = self.byte_layout_of_tag(elem_tag)?;
            let (elem_size, _) = self.layout_of(elem_tag)?;
            let elem_size = usize::try_from(elem_size).ok()?;
            if self.byte_layout_size(&elem_layout)? != elem_size {
                return None;
            }
            return Some(ByteLayout::Seq(Box::new(elem_layout), elem_size, count));
        }
        if self.program().adt_field_layouts.contains_key(tag) || self.adt_is_union(tag)
        {
            return Some(ByteLayout::Adt(tag.to_string()));
        }
        // A pointer tag: the pointer's storage is its
        // address word (see the `Ty::Ref` arm of
        // `byte_layout_of_ty`), a fat pointer's the
        // address and metadata words in sequence.
        if let Some(pointee) = pointer_tag_pointee(tag) {
            let word = ByteLayout::Scalar(ByteScalar::Ptr);
            if pointer_tag_fat(pointee) {
                return Some(ByteLayout::Seq(Box::new(word), 8, 2));
            }
            return Some(word);
        }
        None
    }

    /// The total storage size of a byte layout, when it is
    /// recorded (an ADT's size comes from its recorded layout).
    fn byte_layout_size(&self, layout: &ByteLayout) -> Option<usize> {
        match layout {
            ByteLayout::Scalar(scalar) => Some(scalar.width()),
            ByteLayout::Seq(_, elem_size, count) => elem_size.checked_mul(*count),
            ByteLayout::Fields(_, total) => Some(*total),
            ByteLayout::Adt(name) => self
                .program()
                .adt_layouts
                .get(name)
                .map(|&(size, _)| size as usize),
        }
    }

    /// Whether the ADT a type name denotes is a union.
    /// The kind is a property of the definition, shared by
    /// every instance, so the question goes through the
    /// definition-level shape channel (see
    /// `debug_shape_for_def`): a recorded instance entry
    /// answers for a bare definition name, and a rendered
    /// instance name answers for itself.
    /// The recorded layout of the ADT a name denotes, for
    /// the judgments that turn only on the layout's size and
    /// alignment: the name's own entry when one is recorded,
    /// else the entry every recorded instance of the
    /// definition agrees on. The IR's ADT types carry only
    /// the definition's name, and a bare name with several
    /// recorded instances resolves to no instance here (see
    /// `adt_instance_key`); but a size the instances agree on
    /// is the definition's size in this program whichever
    /// instance the access denotes, so a judgment that asks
    /// only for the size may use it. Instances that disagree
    /// keep the decline.
    pub(crate) fn adt_layout_for_def(&self, name: &str) -> Option<(u64, u64)> {
        let program = self.program();
        if let Some(layout) = program.adt_layouts.get(name) {
            return Some(*layout);
        }
        let mut found: Option<(u64, u64)> = None;
        for (key, layout) in &program.adt_layouts {
            if key.split('<').next() != Some(name) {
                continue;
            }
            match found {
                None => found = Some(*layout),
                Some(prev) if prev != *layout => return None,
                _ => {}
            }
        }
        found
    }

    pub(crate) fn adt_is_union(&self, name: &str) -> bool {
        matches!(
            self.debug_shape_for_def(name),
            Some(shape) if shape.kind == sparagmos_mir::AdtShapeKind::Union
        )
    }

    pub(crate) fn adt_is_struct(&self, name: &str) -> bool {
        matches!(
            self.debug_shape_for_def(name),
            Some(shape) if shape.kind == sparagmos_mir::AdtShapeKind::Struct
        )
    }

    /// The storage image of a union value: one entry per
    /// byte of the union's recorded size, `Some` where the
    /// byte is initialised. Every field of a union sits at
    /// offset zero, so the image is the widest live field's
    /// own image over uninitialised storage elsewhere —
    /// the value model's invariant is that one union
    /// value's fields are readings of the same bytes, so
    /// the widest field's image covers the other fields'
    /// spans. A value already in byte form carries its
    /// image directly. A live field whose bytes the view
    /// cannot judge declines the composition (`None`);
    /// zero-sized fields hold no bytes and are skipped.
    fn union_storage_image(
        &self,
        value: &Value,
        name: &str,
    ) -> Option<Vec<Option<u8>>> {
        let size = self.adt_layout_for_def(name)?.0 as usize;
        match value {
            Value::UnionBytes { bytes } => {
                let mut image = bytes.clone();
                image.truncate(size);
                image.resize(size, None);
                Some(image)
            }
            Value::Uninit => Some(vec![None; size]),
            Value::Enum { fields, .. } => {
                // A union of one field whose tag carries no
                // layout (the generic wrappers, whose field
                // tag is a skeleton) is spanned by that field
                // whole, so a scalar field's own storage
                // bytes are the union's image. A float field
                // is not composed this way: its model form
                // is the widened f64, not the field's
                // declared width.
                if fields.len() == 1 {
                    if let Value::Int(_)
                    | Value::Uint(_)
                    | Value::Bool(_)
                    | Value::Float128(_) = &fields[0]
                    {
                        let tag_priced = self
                            .adt_field_tag(name, 0, 0)
                            .and_then(|tag| self.layout_of(&tag))
                            .is_some_and(|(field_size, _)| field_size > 0);
                        if !tag_priced {
                            return Some(
                                (0..size)
                                    .map(|pos| {
                                        scalar_storage_byte(&fields[0], pos)
                                    })
                                    .collect(),
                            );
                        }
                    }
                }
                let mut widest: Option<Vec<Option<u8>>> = None;
                for (f, field) in fields.iter().enumerate() {
                    if *field == Value::Uninit {
                        continue;
                    }
                    let tag = self.adt_field_tag(name, 0, f)?;
                    let (field_size, _) = self.layout_of(&tag)?;
                    let field_size = field_size as usize;
                    if field_size == 0 {
                        continue;
                    }
                    if widest
                        .as_ref()
                        .is_some_and(|image| image.len() >= field_size)
                    {
                        continue;
                    }
                    let layout = self.byte_layout_of_tag(&tag)?;
                    let mut image = vec![None; field_size];
                    for pos in 0..field_size {
                        match self.storage_byte(field, &layout, pos) {
                            Some(Ok(StorageByte::Byte(byte))) => {
                                image[pos] = Some(byte);
                            }
                            Some(Ok(StorageByte::Padding))
                            | Some(Err(ByteVerdict::Uninit)) => {}
                            _ => return None,
                        }
                    }
                    widest = Some(image);
                }
                let mut image = vec![None; size];
                if let Some(field_image) = widest {
                    let n = field_image.len().min(size);
                    image[..n].copy_from_slice(&field_image[..n]);
                }
                Some(image)
            }
            _ => None,
        }
    }

    /// The recorded type tag of field `field` of variant
    /// `variant` of the ADT instance `name`, from its debug
    /// shape; `None` when no shape is recorded.
    pub(crate) fn adt_field_tag(&self, name: &str, variant: usize, field: usize) -> Option<String> {
        if let Some(tag) = self
            .program()
            .adt_debug_shapes
            .get(name)
            .and_then(|shape| shape.variants.get(variant))
            .and_then(|v| v.fields.get(field))
            .map(|f| f.ty.clone())
        {
            return Some(tag);
        }
        // A bare definition name with no shape of its own:
        // the tag every recorded instance of the definition
        // agrees on for this field answers for it, as for
        // the definition-level shape judgments (see
        // `debug_shape_for_def`). A field whose tag differs
        // across instances -- a generic payload field above
        // all -- keeps the decline, as does a field some
        // instance's shape does not record.
        let mut found: Option<String> = None;
        for (key, shape) in &self.program().adt_debug_shapes {
            if key.split('<').next() != Some(name) {
                continue;
            }
            let Some(tag) = shape
                .variants
                .get(variant)
                .and_then(|v| v.fields.get(field))
                .map(|f| f.ty.clone())
            else {
                return None;
            };
            match &found {
                None => found = Some(tag),
                Some(prev) if *prev != tag => return None,
                _ => {}
            }
        }
        found
    }

    /// The declared type of field `i` of variant `variant` of
    /// the ADT instance `key` (the walk's own name for it is
    /// `name`), for the type walk in
    /// [`Self::projection_storage_offset`]: the field's
    /// recorded tag when it names another laid-out ADT
    /// instance, else the conversion-recorded field type --
    /// the answer that keeps the walk going across a field
    /// whose type is not itself an ADT (an array field's
    /// element steps price from it, where the tag recovery
    /// alone ended the walk and left a displaced store into
    /// the array unjudged).
    fn walk_field_ty(
        &self,
        key: &str,
        name: &str,
        variant: usize,
        i: usize,
    ) -> Option<Ty> {
        let primary = self
            .adt_field_tag(key, variant, i)
            .and_then(|tag| self.ty_of_field_tag(&tag))
            .or_else(|| {
                adt_field_ty_in(self.program(), &Ty::Adt(key.to_string()), variant, i)
            })
            .or_else(|| {
                adt_field_ty_in(self.program(), &Ty::Adt(name.to_string()), variant, i)
            });
        // A union's stored value holds one field, and the
        // recorded shape may list a zero-sized field first
        // (a union's `uninit: ()` field precedes the payload
        // in `MaybeUninit`'s shape): a unit recovery for a
        // union field whose walk continues into the payload
        // is the payload field's type, found by its size --
        // the union's own.
        if matches!(primary, Some(Ty::Unit) | None) && self.adt_is_union(key) {
            let union_size = self.program().adt_layouts.get(key).map(|&(size, _)| size)?;
            for g in 0..8 {
                let Some(tag) = self.adt_field_tag(key, variant, g) else {
                    continue;
                };
                match self.layout_of(&tag) {
                    Some((size, _)) if size == u128::from(union_size) && size > 0 => {
                        if let Some(ty) = self.ty_of_field_tag(&tag) {
                            return Some(ty);
                        }
                    }
                    _ => continue,
                }
            }
        }
        primary
    }

    /// The `Ty` a field's recorded tag names, for the type
    /// walk: an ADT instance tag (whether or not the
    /// instance has recorded field layouts -- a union
    /// instance, the `MaybeUninit` a displaced pointer's
    /// prefix crosses, carries none, and the tag recovery
    /// that required layouts ended the walk there), or a
    /// scalar / array tag in the form the walk prices (an
    /// array field's element steps, above all).
    fn ty_of_field_tag(&self, tag: &str) -> Option<Ty> {
        let tag = tag.trim();
        if self.program().adt_debug_shapes.contains_key(tag)
            || self.program().adt_layouts.contains_key(tag)
        {
            return Some(Ty::Adt(tag.to_string()));
        }
        ty_of_simple_tag(tag)
    }

    /// Walk a structural projection prefix over the declared
    /// type `base_ty`, returning the byte offset of the position
    /// it denotes within the base value's storage and the
    /// declared type at that position, when every step's storage
    /// offset is determined by the type and the recorded layout
    /// tables. A field step into an ADT prices through the
    /// instance's recorded field layout; the field's own type is
    /// recovered only when its recorded tag names another
    /// laid-out ADT instance (the descent from the base needs no
    /// more: it re-walks the flat position through the field
    /// tags itself). A tuple field step is not priced: a tuple's
    /// field offsets are the compiler's choice and are not
    /// recorded. The third result is the storage size of the
    /// position the last step names, priced from the same
    /// layout rows (a field's recorded size, an array element's
    /// size, a subslice's span): it survives the steps the type
    /// walk cannot follow — a field whose tag names no laid-out
    /// instance, as a union field's does, ends the walk's type
    /// but not its size. A downcast keeps the size of the
    /// position it selects a variant of; a view step resets it,
    /// the view's own type being the evidence there.
    pub(crate) fn projection_storage_offset(
        &self,
        base_ty: &Ty,
        prefix: &[RefProj],
    ) -> Option<(usize, Option<Ty>, Option<usize>)> {
        let mut ty: Option<Ty> = Some(base_ty.clone());
        let mut off: usize = 0;
        let mut size: Option<usize> = None;
        let mut variant: usize = 0;
        for step in prefix {
            match step {
                RefProj::Field(i) => match &ty {
                    Some(Ty::Adt(name)) => {
                        // The field rows and field tags are
                        // recorded under the rendered instance
                        // name; the walk's type names the
                        // definition alone (see
                        // `adt_instance_key`).
                        let key = self
                            .adt_instance_key(name)
                            .unwrap_or_else(|| name.clone());
                        // A union's fields all sit at offset
                        // zero, and unions carry no recorded
                        // field-layout rows: the step prices
                        // at the base's own position, and the
                        // walk continues at the field's type
                        // (the `MaybeUninit` a displaced
                        // pointer's prefix crosses on its way
                        // to the array it holds).
                        if !self.program().adt_field_layouts.contains_key(&key)
                            && self.adt_is_union(&key)
                        {
                            ty = self.walk_field_ty(&key, name, variant, *i);
                            size = ty
                                .as_ref()
                                .and_then(|t| self.ty_size(t))
                                .and_then(|sz| usize::try_from(sz).ok());
                            variant = 0;
                            continue;
                        }
                        let rows = self.program().adt_field_layouts.get(&key)?;
                        let row = rows.get(variant)?;
                        let &(field_off, field_size) = row.get(*i)?;
                        off = off.checked_add(usize::try_from(field_off).ok()?)?;
                        size = Some(usize::try_from(field_size).ok()?);
                        ty = self.walk_field_ty(&key, name, variant, *i);
                        variant = 0;
                    }
                    _ => return None,
                },
                RefProj::Index(k) => {
                    // A one-field wrapper between the walk and
                    // the array it holds (the `ManuallyDrop`
                    // a `MaybeUninit` field's payload wears,
                    // flattened in the value model so the
                    // projection indexes the array directly):
                    // descend into the wrapper's field first,
                    // at its recorded offset.
                    if let Some(Ty::Adt(name)) = &ty {
                        let key = self
                            .adt_instance_key(name)
                            .unwrap_or_else(|| name.clone());
                        if let Some(inner) =
                            self.walk_field_ty(&key, name, variant, 0)
                        {
                            if matches!(inner, Ty::Array(..)) {
                                if let Some(&(field_off, _)) = self
                                    .program()
                                    .adt_field_layouts
                                    .get(&key)
                                    .and_then(|rows| rows.get(variant))
                                    .and_then(|row| row.get(0))
                                {
                                    off = off.checked_add(
                                        usize::try_from(field_off).ok()?,
                                    )?;
                                }
                                ty = Some(inner);
                                variant = 0;
                            }
                        }
                    }
                    match &ty {
                        Some(Ty::Array(elem, _)) => {
                            // The element size prices through
                            // the full walk, as in
                            // `byte_layout_of_ty`: the element
                            // type may be a bare ADT name.
                            let elem_size =
                                usize::try_from(self.ty_size_full(elem)?).ok()?;
                            off = off.checked_add(k.checked_mul(elem_size)?)?;
                            size = Some(elem_size);
                            ty = Some((**elem).clone());
                        }
                        _ => return None,
                    }
                }
                RefProj::UnionField { idx, table } => match &ty {
                    // A union field step does not move the
                    // position (every field sits at offset
                    // zero); the walk continues at the field's
                    // declared type, from the union's recorded
                    // shape where it names one.
                    Some(Ty::Adt(name)) => {
                        let cur = Ty::Adt(name.clone());
                        ty = self
                            .program()
                            .union_tables
                            .get(*table)
                            .and_then(|shapes| shapes.get(*idx))
                            .and_then(|o| o.as_ref())
                            .and_then(scalar_shape_to_ty)
                            .or_else(|| {
                                adt_field_ty_in(self.program(), &cur, 0, *idx)
                            });
                        variant = 0;
                    }
                    _ => return None,
                },
                RefProj::Downcast(v) => match &ty {
                    Some(Ty::Adt(_)) | None => {
                        variant = *v as usize;
                    }
                    _ => return None,
                },
                RefProj::View(view) => {
                    // The recorded denomination (see
                    // `RefProj::View`): the steps after it
                    // price through the view's type.
                    ty = Some(view.clone());
                    size = None;
                    variant = 0;
                }
                RefProj::Subslice { offset, len } => match &ty {
                    Some(Ty::Array(elem, _)) => {
                        // Element size through the full walk,
                        // as in the Index arm above.
                        let elem_size = usize::try_from(self.ty_size_full(elem)?).ok()?;
                        off = off.checked_add(offset.checked_mul(elem_size)?)?;
                        size = Some(usize::try_from(*len).ok()?.checked_mul(elem_size)?);
                        ty = Some(Ty::Array(elem.clone(), u64::try_from(*len).ok()?));
                    }
                    _ => return None,
                },
                _ => return None,
            }
        }
        Some((off, ty, size))
    }

    /// The flat byte position a byte-displaced projection
    /// denotes within the storage of a value of type `base_ty`,
    /// plus `extra` further bytes (a sequence access's byte
    /// index, or a wider access's byte offset within the
    /// position). `None` when the projection is not a displaced
    /// position this view judges: no displacement step, a step
    /// other than the caller's own after the displacement, a
    /// union field step anywhere, or a prefix step whose
    /// storage offset the type does not determine. `Err`
    /// carries the position when it is negative — a judged
    /// position before the value's storage.
    fn byte_view_position(
        &self,
        base_ty: &Ty,
        projection: &[RefProj],
        extra: i128,
    ) -> Option<Result<usize, i128>> {
        if projection
            .iter()
            .any(|s| matches!(s, RefProj::UnionField { .. }))
        {
            return None;
        }
        // A displaced position spelled as a leading element
        // step followed only by view steps: the pointer
        // arithmetic that formed the target denominated its
        // displacement in the root's recorded element size
        // (a `Vec` local's buffer element size above all),
        // where the same arithmetic over a root with no such
        // record spells a byte displacement. The trailing
        // views denominate the position's own type (a byte
        // chunk of the root's flat storage), not an element
        // of the root's sequence, so the step counts elements
        // of the root's element size across the root's flat
        // storage -- the denomination the address walk gives
        // the same spelling (see `target_address`'s place
        // arm, which prices it off the place's slot once the
        // buffer reading declines).
        if !projection
            .iter()
            .any(|s| matches!(s, RefProj::ByteOffset(_)))
        {
            if let Some((RefProj::Index(k), rest)) =
                projection.split_first()
            {
                if !rest.is_empty()
                    && rest
                        .iter()
                        .all(|s| matches!(s, RefProj::View(_)))
                {
                    // Only the header denomination fires
                    // here: a `Vec`-shaped root, whose
                    // element tag the conversion recorded.
                    // An array-shaped root's index step
                    // denominates the array's own elements,
                    // which the ordinary paths price (a
                    // bulk access over an element block
                    // spells its positions in the sequence's
                    // elements, not in a header's record).
                    let elem_size = match base_ty {
                        Ty::Adt(name) => {
                            let elem_tag = vec_elem_tag(name)?;
                            let elem =
                                crate::builtins::ty_from_tag(&elem_tag)?;
                            self.ty_size_full(&elem)?
                        }
                        _ => return None,
                    };
                    let disp = i128::try_from(*k)
                        .ok()?
                        .checked_mul(i128::from(elem_size))?;
                    let flat = disp.checked_add(extra)?;
                    if flat < 0 {
                        return Some(Err(flat));
                    }
                    return Some(Ok(usize::try_from(flat).ok()?));
                }
            }
            return None;
        }
        let at = projection
            .iter()
            .position(|s| matches!(s, RefProj::ByteOffset(_)))?;
        let RefProj::ByteOffset(disp) = projection[at] else {
            unreachable!()
        };
        // Steps after the displacement other than views
        // would move within the displaced storage, which
        // this flat position does not denominate; a view
        // step only denominates the position's type (the
        // chunk a bulk access reads there), so a tail of
        // views keeps the position.
        if !projection[at + 1..]
            .iter()
            .all(|s| matches!(s, RefProj::View(_)))
        {
            return None;
        }
        let (off, ..) = self.projection_storage_offset(base_ty, &projection[..at])?;
        let flat = (off as i128).checked_add(disp)?.checked_add(extra)?;
        if flat < 0 {
            return Some(Err(flat));
        }
        Some(Ok(usize::try_from(flat).ok()?))
    }

    /// The bits of a pointer value under the address-word
    /// scalar layout (see the pointer arms of
    /// [`Self::byte_layout_of_ty`] and
    /// [`Self::byte_layout_of_tag`]): a pointer's storage
    /// bytes are its address's, priced through the address
    /// model exactly as a pointer flattening prices them
    /// (see `flatten_scalar`'s pointer arm, which likewise
    /// prices with no frames at hand). Only the address-word
    /// kind prices a pointer value; a pointer under any
    /// other scalar kind, and any non-pointer value, declines.
    fn pointer_scalar_bits(&self, value: &Value, kind: ByteScalar) -> Option<u128> {
        if kind != ByteScalar::Ptr {
            return None;
        }
        // A pointer rooted at a place is not priced either:
        // its address is a frame slot's, and whether the
        // value the pointer denotes has a byte image at that
        // address depends on frame state (the slot promotion
        // the framed address walk performs when the address
        // escapes) that this frameless view cannot perform
        // or verify. A composition built on such a price
        // replaces a working place reference with an address
        // whose storage may hold no image of the value, and
        // the reads that follow it silently read the wrong
        // storage. The structural paths keep the value.
        if pointer_root_is_place(value) {
            return None;
        }
        // A pointer into the middle of its root's storage
        // is not priced either: the frameless walk prices
        // the projection off the root's recorded shape
        // alone, and where that shape's denomination of
        // the steps differs from the framed walk's (a node
        // handle's interior pointer into a node's key
        // storage is the measured case) the composed bytes
        // carry a word that names a neighbouring field,
        // and a structural read that follows the
        // composition walks to the wrong storage. A
        // pointer at its root's base -- the header fields
        // the swap bodies exchange -- carries no
        // projection to misprice.
        if pointer_projection_nonempty(value) {
            return None;
        }
        match value {
            Value::Ref(_) | Value::FatRef { .. } | Value::DynRef { .. } => {
                let addr = self.pointer_address(&[], value, None)?;
                // A price the address model reached only by
                // interning the pointer value itself (a target
                // the structural walk cannot denominate -- a
                // place in a frame this view cannot see) is an
                // identity for address-observing machinery:
                // it resolves back to the pointer value, never
                // to the pointee, so a byte composition built
                // on it would replace a working reference with
                // a pointer to itself. The byte view declines
                // those bytes and the structural paths keep
                // the value. An interned *data* value (the
                // pointee's own bytes pooled as a constant)
                // never equals the pointer value, so real
                // carve prices through the const region pass.
                let identity = {
                    let ranges = self.const_ranges.borrow();
                    match ranges.range(..=addr).next_back() {
                        Some((base, (key, size)))
                            if addr < base + size =>
                        {
                            self.const_values
                                .borrow()
                                .get(key)
                                .is_some_and(|stored| stored == value)
                        }
                        _ => false,
                    }
                };
                if identity {
                    return None;
                }
                Some(u128::from(addr))
            }
            _ => None,
        }
    }

    /// The payload of a transparent one-field wrapper
    /// value under the scalar leaf `kind` (see
    /// `storage_byte`'s scalar arm): `value` is a
    /// single-variant ADT value (variant 0) whose one
    /// field is itself a scalar leaf -- a niche
    /// newtype's stored form, whose storage is the
    /// leaf's storage byte for byte. The measured
    /// shapes are the `Cap` word of a `RawVec` header
    /// (a `Uint` leaf) and the `NonNull` word of a
    /// `Vec` / `String` header (a pointer leaf, peeled
    /// only under the `Ptr` kind, whose layout
    /// denominates that word).
    ///
    /// Anything else declines. A variant above 0 or a
    /// field count other than one is a discriminated or
    /// composite value, whose storage the scalar layout
    /// does not denominate: pricing its field as the
    /// whole storage reads a discriminant or a header
    /// word as the leaf (a sorted `Vec`'s stored
    /// elements and a derived equality over an
    /// `Option` both met that mispricing when the peel
    /// fired on any one-field `Enum`). A pointer
    /// payload under a non-pointer kind declines for
    /// the same reason: the kind does not denominate
    /// the word it wraps.
    fn scalar_wrapper_payload<'v>(
        value: &'v Value,
        kind: ByteScalar,
    ) -> Option<&'v Value> {
        let Value::Enum { variant, fields } = value else {
            return None;
        };
        if *variant != 0 || fields.len() != 1 {
            return None;
        }
        let field = &fields[0];
        match field {
            Value::Uninit
            | Value::Bool(_)
            | Value::Int(_)
            | Value::Uint(_)
            | Value::Float(_)
            | Value::Float128(_) => Some(field),
            Value::Ref(_)
            | Value::FatRef { .. }
            | Value::DynRef { .. }
                if kind == ByteScalar::Ptr =>
            {
                Some(field)
            }
            _ => None,
        }
    }

    /// The mutable payload of a transparent one-field
    /// wrapper slot (see [`Self::scalar_wrapper_payload`]).
    fn scalar_wrapper_payload_mut<'v>(
        slot: &'v mut Value,
        kind: ByteScalar,
    ) -> Option<&'v mut Value> {
        if Self::scalar_wrapper_payload(slot, kind).is_none() {
            return None;
        }
        let Value::Enum { fields, .. } = slot else {
            unreachable!()
        };
        Some(&mut fields[0])
    }

    /// Read the byte at flat position `pos` of `value`'s
    /// storage under `layout` (see the byte view above).
    /// `None` when the position's layout is not fully recorded
    /// (the caller then keeps the existing path); a judged
    /// position answers the byte it holds — a definite byte of
    /// the storage, or the indeterminate byte of a padding
    /// position — or the verdict it meets.
    fn storage_byte(
        &self,
        value: &Value,
        layout: &ByteLayout,
        pos: usize,
    ) -> Option<Result<StorageByte, ByteVerdict>> {
        if *value == Value::Uninit {
            return Some(Err(ByteVerdict::Uninit));
        }
        match layout {
            ByteLayout::Scalar(kind) => {
                if pos >= kind.width() {
                    return Some(Err(ByteVerdict::Outside(pos)));
                }
                // A transparent one-field wrapper value
                // under a scalar layout (a niche newtype
                // the field-layout resolution reduced to
                // its leaf -- see `field_byte_layout`):
                // the wrapper's storage is its one field's,
                // whichever of the two forms the slot
                // holds. Only the wrapper spelling peels
                // (see `scalar_wrapper_payload`).
                if let Some(field) =
                    Self::scalar_wrapper_payload(value, *kind)
                {
                    return self.storage_byte(field, layout, pos);
                }
                let bits = scalar_bits_of_kind(value, *kind)
                    .or_else(|| self.pointer_scalar_bits(value, *kind))?;
                Some(Ok(StorageByte::Byte((bits >> (8 * pos)) as u8)))
            }
            ByteLayout::Seq(elem, elem_size, count) => {
                if *elem_size == 0 {
                    return None;
                }
                let i = pos / elem_size;
                if i >= *count {
                    return Some(Err(ByteVerdict::Outside(pos)));
                }
                match value {
                    Value::Tuple(items) => {
                        let item = items.get(i)?;
                        self.storage_byte(item, elem, pos % elem_size)
                    }
                    // An element list in its sparse or
                    // aggregate form (a Vec place's storage,
                    // priced as an array by `byte_view_base`):
                    // its items are the sequence's elements
                    // exactly as a tuple's are.
                    Value::SparseVec { elems, .. } => {
                        let item = elems.get(i)?;
                        self.storage_byte(item, elem, pos % elem_size)
                    }
                    Value::Enum { fields, .. } => {
                        let item = fields.get(i)?;
                        self.storage_byte(item, elem, pos % elem_size)
                    }
                    Value::Bytes(bytes)
                        if *elem_size == 1
                            && matches!(
                                **elem,
                                ByteLayout::Scalar(ByteScalar::Uint(UintTy::U8))
                            ) =>
                    {
                        match bytes.get(pos) {
                            Some(b) => Some(Ok(StorageByte::Byte(*b))),
                            None => Some(Err(ByteVerdict::Outside(pos))),
                        }
                    }
                    // A dense byte vector's stored bytes are
                    // its sequence's elements exactly as a byte
                    // string's are.
                    Value::ByteVec { bytes, .. }
                        if *elem_size == 1
                            && matches!(
                                **elem,
                                ByteLayout::Scalar(ByteScalar::Uint(UintTy::U8))
                            ) =>
                    {
                        match bytes.get(pos) {
                            Some(b) => Some(Ok(StorageByte::Byte(*b))),
                            None => Some(Err(ByteVerdict::Outside(pos))),
                        }
                    }
                    Value::Str(text)
                        if *elem_size == 1
                            && matches!(
                                **elem,
                                ByteLayout::Scalar(ByteScalar::Uint(UintTy::U8))
                            ) =>
                    {
                        match text.as_bytes().get(pos) {
                            Some(b) => Some(Ok(StorageByte::Byte(*b))),
                            None => Some(Err(ByteVerdict::Outside(pos))),
                        }
                    }
                    _ => None,
                }
            }
            ByteLayout::Fields(fields, total) => {
                if pos >= *total {
                    return Some(Err(ByteVerdict::Outside(pos)));
                }
                let Value::Tuple(items) = value else {
                    return None;
                };
                for (idx, &(off, size, ref field_layout)) in
                    fields.iter().enumerate()
                {
                    if size > 0 && pos >= off && pos < off + size {
                        let item = items.get(idx)?;
                        return self.storage_byte(item, field_layout, pos - off);
                    }
                }
                // No field covers the position: it is the
                // padding between the tuple's fields, whose
                // byte has no definite value, as on the ADT
                // path below.
                Some(Ok(StorageByte::Padding))
            }
            ByteLayout::Adt(name) => {
                // A union's fields all share offset zero, so
                // no single field's slot holds the storage a
                // byte access denotes: the byte view over a
                // union answers from the value's composed
                // storage image (see `union_storage_image`).
                // Unions carry no recorded field-layout rows,
                // so without this the field walk below
                // declines every byte access to a union place.
                if self.adt_is_union(name) {
                    let image = self.union_storage_image(value, name)?;
                    return match image.get(pos) {
                        Some(Some(byte)) => Some(Ok(StorageByte::Byte(*byte))),
                        // A position the image leaves unwritten
                        // is indeterminate storage, not an
                        // uninitialised field: a union's bytes
                        // are only ever determined where a write
                        // determined them (the judgement the
                        // foreign read keeps for a byte-form
                        // root), and a use of the indeterminate
                        // byte is judged where it is consumed --
                        // a scalar construction declines it, an
                        // aggregate construction carries it as
                        // the value's own uninitialised span.
                        Some(None) => Some(Ok(StorageByte::Padding)),
                        None => Some(Err(ByteVerdict::Outside(pos))),
                    };
                }
                let Value::Enum { variant, fields } = value else {
                    return None;
                };
                let rows = self.program().adt_field_layouts.get(name)?;
                let row = rows.get(*variant as usize)?;
                let mut hit = None;
                for (f, &(field_off, field_size)) in row.iter().enumerate() {
                    let (field_off, field_size) =
                        (field_off as usize, field_size as usize);
                    if field_size > 0 && pos >= field_off && pos < field_off + field_size
                    {
                        hit = Some((f, field_off));
                        break;
                    }
                }
                let Some((f, field_off)) = hit else {
                    // No field covers the position: an enum's
                    // tag span holds the discriminant's own
                    // bytes, a position past the value's storage
                    // is outside it, and anything else inside
                    // the storage is padding, whose byte has
                    // no definite value.
                    if let Some(tag) = self.program().adt_tag_layouts.get(name) {
                        let (tag_off, tag_size) =
                            (tag.offset as usize, tag.size as usize);
                        if tag_size > 0
                            && pos >= tag_off
                            && pos < tag_off + tag_size
                        {
                            let discr =
                                *tag.discriminants.get(*variant as usize)?;
                            let byte = (discr >> (8 * (pos - tag_off))) as u8;
                            return Some(Ok(StorageByte::Byte(byte)));
                        }
                    }
                    // A definite byte the value retains at
                    // this position was written there by a
                    // byte-denominated store; it is the
                    // storage's actual content and answers
                    // ahead of the niche encoding derived
                    // below, which otherwise re-spells the
                    // variant's encoding over bytes a store
                    // already replaced (and, through the
                    // splice side's image seeding, erases
                    // them from the retained image itself).
                    // An indeterminate retained entry does
                    // not shadow the encoding.
                    if let Some(image) =
                        Self::enum_retained_image(fields, row.len())
                    {
                        if let Some(Some(b)) = image.get(pos) {
                            return Some(Ok(StorageByte::Byte(*b)));
                        }
                    }
                    // A niche-encoded enum's discriminant
                    // window: a variant the niche encodes has
                    // no field covering the window, but its
                    // bytes are the variant's own encoding,
                    // as a tag span's are above.
                    if let Some(niche) = self.program().adt_niches.get(name) {
                        let width = (niche.tag_bits / 8) as usize;
                        let off = niche.niche_offset as usize;
                        if width > 0
                            && pos >= off
                            && pos < off + width
                            && *variant >= niche.niche_variants.0
                            && *variant <= niche.niche_variants.1
                        {
                            let bits = niche.niche_start
                                + u128::from(
                                    *variant - niche.niche_variants.0,
                                );
                            let byte = (bits >> (8 * (pos - off))) as u8;
                            return Some(Ok(StorageByte::Byte(byte)));
                        }
                    }
                    // Bytes the value retains past its
                    // variant's fields (see
                    // `enum_retained_image`): a retained
                    // definite byte answers; an indeterminate
                    // one is padding, as an uncovered byte
                    // without an image is below.
                    if let Some(image) =
                        Self::enum_retained_image(fields, row.len())
                    {
                        if let Some(entry) = image.get(pos) {
                            return Some(match entry {
                                Some(b) => Ok(StorageByte::Byte(*b)),
                                None => Ok(StorageByte::Padding),
                            });
                        }
                    }
                    if let Some(total) = self.byte_layout_size(layout) {
                        if pos >= total {
                            return Some(Err(ByteVerdict::Outside(pos)));
                        }
                    }
                    return Some(Ok(StorageByte::Padding));
                };
                let field = fields.get(f)?;
                let field_layout = self.field_byte_layout(
                    name,
                    *variant as usize,
                    f,
                    row[f].1 as usize,
                    field,
                )?;
                // The recorded slot can exceed the field
                // type's own size (its tail padding, rounded
                // to the containing type's alignment); only a
                // slot smaller than the type is inconsistent.
                if self.byte_layout_size(&field_layout)? > row[f].1 as usize {
                    return None;
                }
                self.storage_byte(field, &field_layout, pos - field_off)
            }
        }
    }

    /// Replace the storage leaf at flat position `pos`
    /// of `slot`'s storage under `layout` whose span is
    /// exactly `bytes`' length with the value those bytes
    /// denominate (the whole-leaf companion of
    /// [`Self::splice_storage_byte`]): the descent follows
    /// the same field and element hits as the splice, and
    /// at the leaf the new value is constructed from the
    /// bytes alone, so a leaf whose current value the
    /// byte view cannot price byte by byte (an interior
    /// pointer's address word, whose current bits the
    /// frameless pricing declines) is still replaced
    /// whole -- a whole-leaf overwrite needs no byte of
    /// the old value. `None` when the span is not exactly
    /// one leaf's span under the layout, leaving the
    /// per-byte splice to judge the write.
    /// Give an unwritten slot under a sequence or field
    /// layout the layout's element form, every element
    /// unwritten, so a byte write proceeds into it. The
    /// scalar case already treats an unwritten slot as zero
    /// storage for the byte being written (see
    /// `splice_storage_byte`); an aggregate being filled
    /// span by span -- a byte construction filling a whole
    /// aggregate field, a vector type's array field inside
    /// its skeleton -- is the same shape one level up, and
    /// the elements the fill has not reached stay unwritten
    /// rather than becoming observed zeros. An ADT layout
    /// keeps the unwritten decline: its skeleton's variant
    /// is the construction's own choice (see
    /// `construct_from_bytes`), not the layout's.
    fn materialize_unwritten_aggregate(
        &self,
        slot: &mut Value,
        layout: &ByteLayout,
    ) {
        if !matches!(slot, Value::Uninit) {
            return;
        }
        match layout {
            ByteLayout::Seq(_, _, count) => {
                *slot = Value::Tuple(vec![Value::Uninit; *count]);
            }
            ByteLayout::Fields(fields, _) => {
                *slot = Value::Tuple(vec![Value::Uninit; fields.len()]);
            }
            _ => {}
        }
    }

    fn replace_storage_span(
        &self,
        slot: &mut Value,
        layout: &ByteLayout,
        pos: usize,
        bytes: &[u8],
    ) -> Option<Result<(), ByteVerdict>> {
        self.materialize_unwritten_aggregate(slot, layout);
        match layout {
            ByteLayout::Scalar(kind) => {
                if pos != 0 || bytes.len() != kind.width() {
                    return None;
                }
                if let Some(field) =
                    Self::scalar_wrapper_payload_mut(slot, *kind)
                {
                    return self.replace_storage_span(
                        field, layout, 0, bytes,
                    );
                }
                let form_ok = matches!(slot, Value::Uninit)
                    || (*kind == ByteScalar::Ptr
                        && matches!(slot, Value::Ref(_) | Value::Uint(_)))
                    || matches!(
                        (kind, &*slot),
                        (ByteScalar::Int(_), Value::Int(_))
                            | (ByteScalar::Uint(_), Value::Uint(_))
                            | (ByteScalar::Char, Value::Uint(_))
                            | (ByteScalar::Bool, Value::Bool(_))
                            | (
                                ByteScalar::Float(FloatTy::F16),
                                Value::Float(_)
                            )
                            | (
                                ByteScalar::Float(FloatTy::F32),
                                Value::Float(_)
                            )
                            | (
                                ByteScalar::Float(FloatTy::F64),
                                Value::Float(_)
                            )
                            | (
                                ByteScalar::Float(FloatTy::F128),
                                Value::Float128(_)
                            )
                    );
                if !form_ok {
                    return None;
                }
                let mut bits: u128 = 0;
                for (i, b) in bytes.iter().enumerate() {
                    bits |= u128::from(*b) << (8 * i);
                }
                match kind {
                    ByteScalar::Ptr => {
                        *slot = Value::Ref(RefTarget::Address(
                            bits as u64,
                        ));
                    }
                    ByteScalar::Int(t) => {
                        let width = t.bits();
                        let mask: u128 = if width >= 128 {
                            u128::MAX
                        } else {
                            (1u128 << width) - 1
                        };
                        let mut next = bits & mask;
                        if width < 128
                            && (next >> (width - 1)) & 1 == 1
                        {
                            next |= !mask;
                        }
                        *slot = Value::Int(next as i128);
                    }
                    ByteScalar::Uint(t) => {
                        *slot = Value::Uint(bits & t.max());
                    }
                    ByteScalar::Char => {
                        let v = bits as u32;
                        if char::from_u32(v).is_none() {
                            return Some(Err(
                                ByteVerdict::InvalidChar(v),
                            ));
                        }
                        *slot = Value::Uint(u128::from(v));
                    }
                    ByteScalar::Bool => {
                        *slot = Value::Bool(bits != 0);
                    }
                    ByteScalar::Float(FloatTy::F16) => {
                        *slot = Value::Float(
                            crate::f128::f16_bits_to_f64(bits as u16),
                        );
                    }
                    ByteScalar::Float(FloatTy::F32) => {
                        *slot = Value::Float(
                            crate::f128::f32_bits_to_f64_exact(
                                bits as u32,
                            ),
                        );
                    }
                    ByteScalar::Float(FloatTy::F64) => {
                        *slot =
                            Value::Float(f64::from_bits(bits as u64));
                    }
                    ByteScalar::Float(FloatTy::F128) => {
                        *slot = Value::Float128(bits);
                    }
                }
                Some(Ok(()))
            }
            ByteLayout::Seq(elem, elem_size, count) => {
                if *elem_size == 0 {
                    return None;
                }
                let i = pos / elem_size;
                if i >= *count {
                    return Some(Err(ByteVerdict::Outside(pos)));
                }
                let sub = pos % elem_size;
                if sub + bytes.len() > *elem_size {
                    return None;
                }
                match slot {
                    Value::Tuple(items) => {
                        let item = items.get_mut(i)?;
                        self.replace_storage_span(item, elem, sub, bytes)
                    }
                    Value::SparseVec { elems, .. } => {
                        let item = elems.get_mut(i)?;
                        self.replace_storage_span(item, elem, sub, bytes)
                    }
                    // A dense byte vector under a one-byte
                    // element layout: the span is the single
                    // byte it names, written in place.
                    Value::ByteVec {
                        bytes: stored, ..
                    } if *elem_size == 1
                        && matches!(
                            **elem,
                            ByteLayout::Scalar(ByteScalar::Uint(
                                UintTy::U8
                            ))
                        ) =>
                    {
                        if bytes.len() != 1 {
                            return None;
                        }
                        match stored.get_mut(i) {
                            Some(b) => {
                                *b = bytes[0];
                                Some(Ok(()))
                            }
                            None => Some(Err(ByteVerdict::Outside(pos))),
                        }
                    }
                    Value::Enum { fields, .. } => {
                        let item = fields.get_mut(i)?;
                        self.replace_storage_span(item, elem, sub, bytes)
                    }
                    _ => None,
                }
            }
            ByteLayout::Fields(fields, _) => {
                let Value::Tuple(items) = slot else {
                    return None;
                };
                for (idx, &(off, size, ref field_layout)) in
                    fields.iter().enumerate()
                {
                    if size > 0
                        && pos >= off
                        && pos + bytes.len() <= off + size
                    {
                        let item = items.get_mut(idx)?;
                        return self.replace_storage_span(
                            item,
                            field_layout,
                            pos - off,
                            bytes,
                        );
                    }
                }
                None
            }
            ByteLayout::Adt(name) => {
                if self.adt_is_union(name) {
                    return None;
                }
                if matches!(slot, Value::Uninit) {
                    return None;
                }
                if matches!(
                    slot,
                    Value::Tuple(_) | Value::Bytes(_) | Value::Str(_)
                ) {
                    let rows =
                        self.program().adt_field_layouts.get(name)?;
                    let row = rows.first()?;
                    if row.len() != 1 {
                        return None;
                    }
                    let (field_off, field_size) =
                        (row[0].0 as usize, row[0].1 as usize);
                    if pos < field_off
                        || pos + bytes.len() > field_off + field_size
                    {
                        return None;
                    }
                    let layout = self.field_byte_layout(
                        name, 0, 0, field_size, slot,
                    )?;
                    if self.byte_layout_size(&layout)? > field_size {
                        return None;
                    }
                    return self.replace_storage_span(
                        slot,
                        &layout,
                        pos - field_off,
                        bytes,
                    );
                }
                let (variant, row) = {
                    let Value::Enum { variant, .. } = &*slot else {
                        return None;
                    };
                    let rows =
                        self.program().adt_field_layouts.get(name)?;
                    let row =
                        rows.get(*variant as usize)?.clone();
                    (*variant, row)
                };
                for (f, &(field_off, field_size)) in
                    row.iter().enumerate()
                {
                    let (field_off, field_size) =
                        (field_off as usize, field_size as usize);
                    if field_size == 0
                        || pos < field_off
                        || pos + bytes.len() > field_off + field_size
                    {
                        continue;
                    }
                    let field_layout = {
                        let Value::Enum { fields, .. } = &*slot
                        else {
                            return None;
                        };
                        let field = fields.get(f)?;
                        self.field_byte_layout(
                            name,
                            variant as usize,
                            f,
                            field_size,
                            field,
                        )?
                    };
                    if self.byte_layout_size(&field_layout)?
                        < pos - field_off + bytes.len()
                    {
                        return None;
                    }
                    let Value::Enum { fields, .. } = slot else {
                        return None;
                    };
                    let field = fields.get_mut(f)?;
                    return self.replace_storage_span(
                        field,
                        &field_layout,
                        pos - field_off,
                        bytes,
                    );
                }
                None
            }
        }
    }

    /// Splice `byte` into the byte at flat position `pos` of
    /// `slot`'s storage under `layout`, in place (the write
    /// side of the byte view; see [`Self::storage_byte`] for the
    /// `None` contract). A scalar slot that was never written is
    /// zero storage for this purpose — the convention
    /// `splice_scalar_storage_byte` already keeps: a buffer
    /// being filled byte by byte is written whole before it is
    /// read, so the bytes the fill has not reached are never
    /// observed. An unwritten aggregate under a sequence
    /// or field layout takes the layout's element form
    /// first (see `materialize_unwritten_aggregate`).
    fn splice_storage_byte(
        &self,
        slot: &mut Value,
        layout: &ByteLayout,
        pos: usize,
        byte: u8,
    ) -> Option<Result<(), ByteVerdict>> {
        self.materialize_unwritten_aggregate(slot, layout);
        match layout {
            ByteLayout::Scalar(kind) => {
                if pos >= kind.width() {
                    return Some(Err(ByteVerdict::Outside(pos)));
                }
                let shift = 8 * pos;
                let splice = |bits: u128| -> u128 {
                    (bits & !(0xffu128 << shift)) | (u128::from(byte) << shift)
                };
                // A transparent one-field wrapper slot
                // under a scalar layout (see
                // `storage_byte`): the splice lands in
                // the wrapped field. Only the wrapper
                // spelling peels (see
                // `scalar_wrapper_payload`).
                if let Some(field) =
                    Self::scalar_wrapper_payload_mut(slot, *kind)
                {
                    return self.splice_storage_byte(
                        field, layout, pos, byte,
                    );
                }
                // A pointer slot under the pointer layout
                // (see `pointer_scalar_bits`): the byte
                // splices into the address word, and the
                // slot takes the raw-address form of the
                // spliced word -- the form an
                // integer-to-pointer cast produces, which
                // the address model resolves back to the
                // storage the word names. A slot holding
                // the address as a bare word (the form a
                // byte construction leaves) splices the
                // same way; a fat pointer's slot declines,
                // as its metadata word is not this layout's
                // to rewrite.
                if *kind == ByteScalar::Ptr {
                    let bits = match &*slot {
                        Value::Ref(_) => {
                            self.pointer_scalar_bits(slot, *kind)?
                        }
                        Value::Uint(u) => *u,
                        Value::Uninit => 0,
                        _ => return None,
                    };
                    let next = splice(bits);
                    *slot = Value::Ref(RefTarget::Address(next as u64));
                    return Some(Ok(()));
                }
                match (kind, &*slot) {
                    (ByteScalar::Int(t), Value::Int(i)) => {
                        let bits = t.bits();
                        let mask: u128 = if bits >= 128 {
                            u128::MAX
                        } else {
                            (1u128 << bits) - 1
                        };
                        let mut next = splice((*i as u128) & mask);
                        if bits < 128 && (next >> (bits - 1)) & 1 == 1 {
                            next |= !mask;
                        }
                        *slot = Value::Int(next as i128);
                    }
                    (ByteScalar::Int(t), Value::Uninit) => {
                        let bits = t.bits();
                        let mask: u128 = if bits >= 128 {
                            u128::MAX
                        } else {
                            (1u128 << bits) - 1
                        };
                        let mut next = splice(0);
                        if bits < 128 && (next >> (bits - 1)) & 1 == 1 {
                            next |= !mask;
                        }
                        *slot = Value::Int(next as i128);
                    }
                    (ByteScalar::Uint(t), Value::Uint(u)) => {
                        *slot = Value::Uint(splice(*u) & t.max());
                    }
                    (ByteScalar::Uint(t), Value::Uninit) => {
                        *slot = Value::Uint(splice(0) & t.max());
                    }
                    (ByteScalar::Char, Value::Uint(u)) => {
                        let v = splice(*u) as u32;
                        if char::from_u32(v).is_none() {
                            return Some(Err(ByteVerdict::InvalidChar(v)));
                        }
                        *slot = Value::Uint(u128::from(v));
                    }
                    (ByteScalar::Char, Value::Uninit) => {
                        let v = splice(0) as u32;
                        if char::from_u32(v).is_none() {
                            return Some(Err(ByteVerdict::InvalidChar(v)));
                        }
                        *slot = Value::Uint(u128::from(v));
                    }
                    (ByteScalar::Bool, Value::Bool(_))
                    | (ByteScalar::Bool, Value::Uninit) => {
                        *slot = Value::Bool(byte != 0);
                    }
                    (ByteScalar::Float(FloatTy::F16), Value::Float(f)) => {
                        let bits = splice(u128::from(crate::f128::f64_to_f16_bits(*f)));
                        *slot = Value::Float(crate::f128::f16_bits_to_f64(bits as u16));
                    }
                    (ByteScalar::Float(FloatTy::F16), Value::Uninit) => {
                        let bits = splice(0);
                        *slot = Value::Float(crate::f128::f16_bits_to_f64(bits as u16));
                    }
                    (ByteScalar::Float(FloatTy::F32), Value::Float(f)) => {
                        let bits = splice(u128::from(crate::f128::f64_to_f32_bits_exact(*f)));
                        *slot = Value::Float(crate::f128::f32_bits_to_f64_exact(bits as u32));
                    }
                    (ByteScalar::Float(FloatTy::F32), Value::Uninit) => {
                        *slot = Value::Float(crate::f128::f32_bits_to_f64_exact(splice(0) as u32));
                    }
                    (ByteScalar::Float(FloatTy::F64), Value::Float(f)) => {
                        let bits = splice(u128::from(f.to_bits()));
                        *slot = Value::Float(f64::from_bits(bits as u64));
                    }
                    (ByteScalar::Float(FloatTy::F64), Value::Uninit) => {
                        *slot = Value::Float(f64::from_bits(splice(0) as u64));
                    }
                    (ByteScalar::Float(FloatTy::F128), Value::Float128(bits)) => {
                        *slot = Value::Float128(splice(*bits));
                    }
                    (ByteScalar::Float(FloatTy::F128), Value::Uninit) => {
                        *slot = Value::Float128(splice(0));
                    }
                    _ => return None,
                }
                Some(Ok(()))
            }
            ByteLayout::Seq(elem, elem_size, count) => {
                if *elem_size == 0 {
                    return None;
                }
                let i = pos / elem_size;
                if i >= *count {
                    return Some(Err(ByteVerdict::Outside(pos)));
                }
                match slot {
                    Value::Tuple(items) => {
                        let item = items.get_mut(i)?;
                        self.splice_storage_byte(item, elem, pos % elem_size, byte)
                    }
                    // The write side of the element-list forms
                    // `storage_byte` reads (see there): the
                    // splice lands in the element the position
                    // names, and the list keeps its own form.
                    Value::SparseVec { elems, .. } => {
                        let item = elems.get_mut(i)?;
                        self.splice_storage_byte(item, elem, pos % elem_size, byte)
                    }
                    Value::Enum { fields, .. } => {
                        let item = fields.get_mut(i)?;
                        self.splice_storage_byte(item, elem, pos % elem_size, byte)
                    }
                    Value::Bytes(bytes)
                        if *elem_size == 1
                            && matches!(
                                **elem,
                                ByteLayout::Scalar(ByteScalar::Uint(UintTy::U8))
                            ) =>
                    {
                        match bytes.get_mut(pos) {
                            Some(b) => {
                                *b = byte;
                                Some(Ok(()))
                            }
                            None => Some(Err(ByteVerdict::Outside(pos))),
                        }
                    }
                    Value::ByteVec { bytes, .. }
                        if *elem_size == 1
                            && matches!(
                                **elem,
                                ByteLayout::Scalar(ByteScalar::Uint(UintTy::U8))
                            ) =>
                    {
                        match bytes.get_mut(pos) {
                            Some(b) => {
                                *b = byte;
                                Some(Ok(()))
                            }
                            None => Some(Err(ByteVerdict::Outside(pos))),
                        }
                    }
                    _ => None,
                }
            }
            ByteLayout::Fields(fields, total) => {
                if pos >= *total {
                    return Some(Err(ByteVerdict::Outside(pos)));
                }
                let Value::Tuple(items) = slot else {
                    return None;
                };
                for (idx, &(off, size, ref field_layout)) in
                    fields.iter().enumerate()
                {
                    if size > 0 && pos >= off && pos < off + size {
                        let item = items.get_mut(idx)?;
                        return self.splice_storage_byte(
                            item,
                            field_layout,
                            pos - off,
                            byte,
                        );
                    }
                }
                // A write position in the padding between the
                // tuple's fields has no storage to splice
                // into, as on the ADT path below.
                Some(Err(ByteVerdict::Padding(pos)))
            }
            ByteLayout::Adt(name) => {
                // The write side of the union byte view (see
                // `storage_byte`): the byte lands in the
                // composed storage image and the slot takes
                // the byte form — the one value form that
                // holds a union's bytes without naming a
                // field. Later field reads decode from it
                // through the union projection machinery, and
                // later byte accesses read the image back.
                if self.adt_is_union(name) {
                    // A union holding one live field whose own
                    // layout judges the byte: the splice lands
                    // in that field's value, keeping the
                    // aggregate form the structural projections
                    // read (the `MaybeUninit` a displaced store
                    // crosses holds its payload this way, and a
                    // field projection over the byte form has
                    // no field to read). The byte form below is
                    // for the writes no held field's layout
                    // judges -- a cross-field write, or a union
                    // value holding no field.
                    let held = match &*slot {
                        Value::Enum { fields, .. } => {
                            let live: Vec<usize> = fields
                                .iter()
                                .enumerate()
                                .filter(|(_, f)| **f != Value::Uninit)
                                .map(|(i, _)| i)
                                .collect();
                            match live[..] {
                                [f] => Some((f, fields[f].clone())),
                                _ => None,
                            }
                        }
                        _ => None,
                    };
                    if let Some((f, field)) = held {
                        // The held field's tag: the recorded
                        // shape may list a zero-sized sibling
                        // first (a union's `uninit: ()` field
                        // precedes the payload in
                        // `MaybeUninit`'s shape, while the
                        // stored value holds the payload
                        // alone), so a zero-sized tag at the
                        // held index gives way to the field
                        // whose size is the union's own.
                        let tag = self
                            .adt_field_tag(name, 0, f)
                            .and_then(|tag| match self.layout_of(&tag) {
                                Some((size, _)) if size > 0 => Some(tag),
                                _ => None,
                            })
                            .or_else(|| {
                                let union_size = self
                                    .adt_layout_for_def(name)
                                    .map(|(size, _)| size)?;
                                (0..8).find_map(|g| {
                                    let tag = self.adt_field_tag(name, 0, g)?;
                                    match self.layout_of(&tag) {
                                        Some((size, _))
                                            if size == u128::from(union_size) && size > 0 =>
                                        {
                                            Some(tag)
                                        }
                                        _ => None,
                                    }
                                })
                            });
                        let layout = tag
                            .and_then(|tag| {
                                self.byte_layout_of_tag(&tag).or_else(|| {
                                    let (field_size, _) =
                                        self.layout_of(&tag)?;
                                    self.field_byte_layout(
                                        name,
                                        0,
                                        f,
                                        usize::try_from(field_size).ok()?,
                                        &field,
                                    )
                                })
                            })
                            // The tag lookup is keyed by the
                            // instance's recorded name, which a
                            // layout name under another root
                            // spelling of the same definition
                            // misses: the type walk's recovery
                            // names the field's type, and its
                            // layout is the field's.
                            .or_else(|| {
                                let ty = self.walk_field_ty(name, name, 0, f)?;
                                self.byte_layout_of_ty(&ty)
                            });
                        if let Some(layout) = layout {
                            let mut field = field;
                            if let Some(r) =
                                self.splice_storage_byte(&mut field, &layout, pos, byte)
                            {
                                match r {
                                    Ok(()) => {
                                        if let Value::Enum { fields, .. } = slot {
                                            fields[f] = field;
                                        }
                                        return Some(Ok(()));
                                    }
                                    // A byte outside the held
                                    // field's own span is not
                                    // judged by the field's
                                    // layout: a union's fields
                                    // share one storage, so the
                                    // byte is a cross-field
                                    // write, which the byte form
                                    // below prices against the
                                    // union's whole storage.
                                    Err(ByteVerdict::Outside(_)) => {}
                                    Err(v) => return Some(Err(v)),
                                }
                            }
                        }
                    }
                    // The layout chain above declines a held
                    // field whose tag carries no layout of its
                    // own (a generic wrapper's skeleton tag, a
                    // `MaybeUninit<T>` field): a byte inside
                    // that field's span still splices into the
                    // field's own storage, keeping the aggregate
                    // form. The span is priced by the field's
                    // declared tag where the tag carries a
                    // layout; a union of one field is spanned by
                    // that field whole (a field's size is a
                    // multiple of its alignment, so the union's
                    // size is the field's size).
                    if let Value::Enum { fields, .. } = slot {
                        let single_field = fields.len() == 1;
                        let mut live = fields
                            .iter_mut()
                            .enumerate()
                            .filter(|(_, field)| **field != Value::Uninit);
                        if let Some((f, field)) = live.next() {
                            if live.next().is_none() {
                                let field_size = self
                                    .adt_field_tag(name, 0, f)
                                    .and_then(|tag| self.layout_of(&tag))
                                    .map(|(size, _)| size)
                                    .filter(|size| *size > 0)
                                    .or_else(|| {
                                        if single_field {
                                            self.adt_layout_for_def(name)
                                                .map(|(size, _)| size as u128)
                                        } else {
                                            None
                                        }
                                    });
                                if let Some(field_size) = field_size {
                                    if (pos as u128) < field_size {
                                        if let Some(tag) =
                                            self.adt_field_tag(name, 0, f)
                                        {
                                            if let Some(layout) =
                                                self.byte_layout_of_tag(&tag)
                                            {
                                                if let Some(result) = self
                                                    .splice_storage_byte(
                                                        field, &layout, pos, byte,
                                                    )
                                                {
                                                    return Some(result);
                                                }
                                            }
                                        }
                                        // A scalar held field
                                        // whose tag carries no
                                        // layout (the generic
                                        // skeleton above) splices
                                        // through the evidence-free
                                        // scalar splice: the byte
                                        // is inside the field's
                                        // span, which is the
                                        // scalar's own width.
                                        if splice_scalar_storage_byte_as(
                                            field, None, pos, byte,
                                        ) {
                                            return Some(Ok(()));
                                        }
                                    }
                                }
                            }
                        }
                    }
                    let mut image = self.union_storage_image(slot, name)?;
                    if pos >= image.len() {
                        return Some(Err(ByteVerdict::Outside(pos)));
                    }
                    image[pos] = Some(byte);
                    *slot = Value::UnionBytes { bytes: image };
                    return Some(Ok(()));
                }
                // Uninitialised storage under an ADT layout
                // starts as the first variant's skeleton: the
                // tag bytes spliced into it re-form the value
                // at the variant they name (carrying the other
                // spliced bytes across), and field bytes land
                // in the skeleton's fields — the same formation
                // a byte write into a fresh `MaybeUninit` slot
                // performs.
                if matches!(slot, Value::Uninit) {
                    let rows = self.program().adt_field_layouts.get(name)?;
                    let first = rows.first()?;
                    *slot = Value::Enum {
                        variant: 0,
                        fields: vec![Value::Uninit; first.len()],
                    };
                }
                // A one-field wrapper the value model stores
                // flattened (the slot holds the field's own
                // aggregate value, not an `Enum` -- a
                // `ManuallyDrop` payload held directly in its
                // `MaybeUninit` slot): the byte lands in the
                // field's storage at its recorded offset,
                // priced by the field's layout.
                if matches!(slot, Value::Tuple(_) | Value::Bytes(_) | Value::Str(_)) {
                    let rows = self.program().adt_field_layouts.get(name)?;
                    let row = rows.first()?;
                    if row.len() != 1 {
                        return None;
                    }
                    let (field_off, field_size) =
                        (row[0].0 as usize, row[0].1 as usize);
                    if pos < field_off || pos >= field_off + field_size {
                        return Some(Err(ByteVerdict::Outside(pos)));
                    }
                    let layout =
                        self.field_byte_layout(name, 0, 0, field_size, slot)?;
                    if self.byte_layout_size(&layout)? > field_size {
                        return None;
                    }
                    return self.splice_storage_byte(
                        slot,
                        &layout,
                        pos - field_off,
                        byte,
                    );
                }
                let (variant, row) = {
                    let Value::Enum { variant, .. } = &*slot else {
                        return None;
                    };
                    let rows = self.program().adt_field_layouts.get(name)?;
                    let row = rows.get(*variant as usize)?.clone();
                    (*variant, row)
                };
                let mut hit = None;
                for (f, &(field_off, field_size)) in row.iter().enumerate() {
                    let (field_off, field_size) =
                        (field_off as usize, field_size as usize);
                    if field_size > 0 && pos >= field_off && pos < field_off + field_size
                    {
                        hit = Some((f, field_off));
                        break;
                    }
                }
                let Some((f, field_off)) = hit else {
                    // No field covers the position: an enum's
                    // tag span is the discriminant's own
                    // storage, spliced as such; anything else
                    // is padding, which has no storage to
                    // splice into.
                    if let Some(tag) =
                        self.program().adt_tag_layouts.get(name).cloned()
                    {
                        let (tag_off, tag_size) =
                            (tag.offset as usize, tag.size as usize);
                        if tag_size > 0
                            && pos >= tag_off
                            && pos < tag_off + tag_size
                        {
                            return self.splice_tag_byte(
                                slot, name, &tag, pos, byte,
                            );
                        }
                    }
                    // The byte is neither a field byte nor
                    // a tag byte: it falls outside the
                    // current variant's fields. The byte
                    // view retains it in the value's trailing
                    // byte image (see `enum_retained_image`)
                    // instead of dropping it: a
                    // byte-denominated exchange writes a
                    // payload before the discriminant that
                    // makes it the current variant's own has
                    // landed, and reads a payload back after
                    // the discriminant has moved on, so the
                    // bytes must survive in the value while
                    // no variant's fields hold them.
                    let total = self.byte_layout_size(layout)?;
                    if pos >= total {
                        return Some(Err(ByteVerdict::Outside(pos)));
                    }
                    if !enum_retention_armed() {
                        return Some(Err(ByteVerdict::Padding(pos)));
                    }
                    let vref: &Value = &*slot;
                    let mut image: Vec<Option<u8>> = (0..total)
                        .map(|p| match self.storage_byte(vref, layout, p) {
                            Some(Ok(StorageByte::Byte(b))) => Some(b),
                            _ => None,
                        })
                        .collect();
                    image[pos] = Some(byte);
                    Self::enum_attach_retained_image(
                        slot,
                        row.len(),
                        image,
                    );
                    return Some(Ok(()));
                };
                let field_layout = {
                    let Value::Enum { fields, .. } = &*slot else {
                        return None;
                    };
                    let field = fields.get(f)?;
                    self.field_byte_layout(
                        name,
                        variant as usize,
                        f,
                        row[f].1 as usize,
                        field,
                    )?
                };
                // As on the read side: a recorded slot larger
                // than the field type is its tail padding,
                // not an inconsistency.
                if self.byte_layout_size(&field_layout)? > row[f].1 as usize {
                    return None;
                }
                let Value::Enum { fields, .. } = slot else {
                    return None;
                };
                let field = fields.get_mut(f)?;
                self.splice_storage_byte(field, &field_layout, pos - field_off, byte)
            }
        }
    }

    /// The retained byte image an enum value carries past
    /// its current variant's fields: when `fields` holds one
    /// entry more than the variant's layout row and that
    /// entry is a `UnionBytes`, it is the storage image of
    /// definite bytes no field of the current variant covers
    /// (see `splice_storage_byte`'s ADT arm). Byte accesses
    /// consult it where the variant's own form has no byte;
    /// typed accesses, which read only the variant's own
    /// fields, never see it.
    fn enum_retained_image<'v>(
        fields: &'v [Value],
        row_len: usize,
    ) -> Option<&'v [Option<u8>]> {
        if fields.len() != row_len + 1 {
            return None;
        }
        match fields.get(row_len) {
            Some(Value::UnionBytes { bytes }) => Some(bytes),
            _ => None,
        }
    }

    /// Attach `image` as `value`'s retained byte image (see
    /// [`Self::enum_retained_image`]), replacing any image
    /// already carried.
    fn enum_attach_retained_image(
        value: &mut Value,
        row_len: usize,
        image: Vec<Option<u8>>,
    ) {
        let Value::Enum { fields, .. } = value else {
            return;
        };
        let retained = Value::UnionBytes { bytes: image };
        if fields.len() == row_len + 1 {
            fields[row_len] = retained;
        } else if fields.len() == row_len {
            fields.push(retained);
        }
    }

    /// The niche tag field's scalar in a value's own form:
    /// descend from the value through the recorded field
    /// rows to the scalar leaf the niche window covers,
    /// following each field's recorded type tag to the next
    /// level's rows. `None` when any level's form does not
    /// denominate the window structurally -- an abstract
    /// payload (a bare string, a byte string, a sparse
    /// vector) holds no tag field as a scalar leaf, and a
    /// pointer leaf whose address the frameless pricing
    /// declines is likewise unjudged -- leaving the value's
    /// variant as it stands.
    fn niche_tag_form_bits(
        &self,
        value: &Value,
        name: &str,
        niche: &sparagmos_mir::EnumNiche,
    ) -> Option<u128> {
        let mut cur = value;
        let mut cur_name = name.to_string();
        let mut offset = niche.niche_offset as usize;
        loop {
            match cur {
                Value::Enum { variant, fields } => {
                    let rows =
                        self.program().adt_field_layouts.get(&cur_name)?;
                    let row = rows.get(*variant as usize)?;
                    let (f, field_off) = row
                        .iter()
                        .enumerate()
                        .find_map(|(f, &(o, s))| {
                            let (o, s) = (o as usize, s as usize);
                            (s > 0 && offset >= o && offset < o + s)
                                .then_some((f, o))
                        })?;
                    let tag = self.adt_field_tag(
                        &cur_name,
                        *variant as usize,
                        f,
                    )?;
                    cur = fields.get(f)?;
                    offset -= field_off;
                    cur_name = tag.trim().to_string();
                }
                Value::Uint(u) => {
                    return (offset == 0).then_some(*u);
                }
                Value::Int(i) => {
                    return (offset == 0).then_some(*i as u128);
                }
                Value::Bool(b) => {
                    return (offset == 0).then_some(u128::from(*b));
                }
                Value::Ref(_) => {
                    if offset != 0 {
                        return None;
                    }
                    return self.pointer_scalar_bits(cur, ByteScalar::Ptr);
                }
                _ => return None,
            }
        }
    }

    /// Re-judge an enum value's variant from its byte image
    /// after a byte-denominated write: the write may have
    /// landed on the discriminant's own span (a tag word, or
    /// a niche window inside a payload field) with no typed
    /// write naming the new variant, leaving the value's
    /// variant stale beside its storage. When the image's
    /// discriminant names another variant, the value is
    /// rebuilt from the image and the definite bytes the new
    /// variant's fields do not cover are retained (see
    /// [`Self::enum_retained_image`]). Any step that cannot
    /// be judged leaves the value as composed.
    fn reform_enum_discriminant(&self, value: &mut Value, ty: &Ty) {
        let Ty::Adt(name) = ty else { return };
        let Value::Enum { variant, fields } = &*value else {
            return;
        };
        let current = *variant;
        let Some(rows) = self.program().adt_field_layouts.get(name) else {
            return;
        };
        let Some(row) = rows.get(current as usize) else {
            return;
        };
        let row_len = row.len();
        let row: Vec<(u64, u64)> = row.to_vec();
        let layout = ByteLayout::Adt(name.clone());
        let Some(total) = self.byte_layout_size(&layout) else {
            return;
        };
        if total == 0 {
            return;
        }
        // The effective image: at a position the current
        // variant's fields and tag do not cover, the retained
        // image is the truth (a byte write there landed in
        // the image, not the form); everywhere else the form
        // answers for itself.
        let retained =
            Self::enum_retained_image(fields, row_len).map(|img| img.to_vec());
        let tag_span = self
            .program()
            .adt_tag_layouts
            .get(name)
            .map(|t| (t.offset as usize, t.size as usize));
        let covered = |p: usize| {
            row.iter().any(|&(o, s)| {
                s > 0 && p >= o as usize && p < o as usize + s as usize
            }) || matches!(tag_span, Some((o, s)) if p >= o && p < o + s)
        };
        let mut image: Vec<Option<u8>> = Vec::with_capacity(total);
        for p in 0..total {
            if !covered(p) {
                if let Some(img) = &retained {
                    image.push(img.get(p).copied().flatten());
                    continue;
                }
            }
            match self.storage_byte(value, &layout, p) {
                Some(Ok(StorageByte::Byte(b))) => image.push(Some(b)),
                Some(Ok(StorageByte::Padding)) => image.push(None),
                Some(Err(ByteVerdict::Uninit)) => image.push(None),
                _ => return,
            }
        }
        // The variant the image's discriminant names. A
        // tagged enum's tag span is unambiguous. A niche
        // enum's window is NOT judged from the record here:
        // the byte image of a live payload can itself
        // satisfy the niche encoding (a handle-held
        // string's capacity word in the byte view holds
        // the niche value), so the record cannot arbitrate
        // between the variants for values this model
        // produced. The one sound niche judgement is
        // structural: a value sitting at a niche-encoded
        // variant holds no payload storage, so definite
        // bytes retained outside the discriminant window
        // are bytes only the untagged variant's storage
        // can hold, and the value is re-formed as that
        // variant.
        let target = if let Some(tag) = self.program().adt_tag_layouts.get(name)
        {
            let (off, size) = (tag.offset as usize, tag.size as usize);
            let mut bits: u128 = 0;
            for i in 0..size {
                match image.get(off + i).copied().flatten() {
                    Some(b) => bits |= u128::from(b) << (8 * i),
                    None => return,
                }
            }
            match tag.discriminants.iter().position(|d| *d == bits) {
                Some(v) => v as u32,
                None => return,
            }
        } else if let Some(niche) = self.program().adt_niches.get(name) {
            if current == niche.untagged_variant {
                // The untagged-to-niche direction, judged
                // on the value's own form rather than its
                // image: the tag field's scalar in form.
                // A niche-carrying field's type excludes
                // the niche encodings from its valid
                // values by definition (that exclusion is
                // what makes the field a niche), so a
                // typed construction can never leave the
                // encoding in the field -- the form holds
                // it only when a byte-denominated write
                // put it there, which is exactly the
                // event this re-formation exists to
                // judge. (The image cannot arbitrate
                // this direction: the byte view's
                // synthesis of an abstract payload can
                // spell the encoding at the window with
                // no write having landed, as the R1 note
                // below records. The form has no such
                // synthesis: an abstract payload's form
                // does not denominate the tag field
                // structurally, and the judgement
                // declines it.)
                let Some(bits) =
                    self.niche_tag_form_bits(value, name, niche)
                else {
                    return;
                };
                let span = u128::from(
                    niche.niche_variants.1 - niche.niche_variants.0,
                );
                if bits < niche.niche_start
                    || bits - niche.niche_start > span
                {
                    return;
                }
                niche.niche_variants.0
                    + (bits - niche.niche_start) as u32
            } else if current < niche.niche_variants.0
                || current > niche.niche_variants.1
            {
                return;
            } else {
            let width = (niche.tag_bits / 8) as usize;
            let off = niche.niche_offset as usize;
            let Some(img) = &retained else { return };
            // A window that itself holds the niche
            // encoding is decisive the other way: the
            // storage encodes the niche variant, and
            // definite bytes outside the window are that
            // variant's dead storage -- above all the
            // payload a byte exchange just overwrote
            // with the encoding, retained across the
            // re-formation that judged it. Judging the
            // outside bytes as the untagged variant's
            // own would undo that re-formation on the
            // next write to the same root. The window is
            // read through the byte view itself, not
            // from the retained image alone: after a
            // re-formation into the niche variant the
            // window's bytes are answered by the niche
            // derivation and are never retained, so a
            // retained-only window would read
            // indeterminate exactly where the encoding
            // is in force.
            let mut window_bits: u128 = 0;
            let mut window_definite = true;
            for i in 0..width {
                match self.storage_byte(value, &layout, off + i) {
                    Some(Ok(StorageByte::Byte(b))) => {
                        window_bits |= u128::from(b) << (8 * i);
                    }
                    _ => {
                        window_definite = false;
                        break;
                    }
                }
            }
            if window_definite {
                let span = u128::from(
                    niche.niche_variants.1 - niche.niche_variants.0,
                );
                if window_bits >= niche.niche_start
                    && window_bits - niche.niche_start <= span
                {
                    return;
                }
            }
            let outside = (0..total).any(|p| {
                !(p >= off && p < off + width)
                    && img.get(p).copied().flatten().is_some()
            });
            if !outside {
                return;
            }
            niche.untagged_variant
            }
        } else {
            return;
        };
        if target == current {
            return;
        }
        // Rebuild the value from the image. A tagged
        // target goes through the byte construction (its
        // tag judgement is the record's own). A niche
        // target is built as the untagged variant's
        // skeleton with the image spliced in, because the
        // byte construction would judge the window by the
        // record and hand back the niche variant again.
        let niche_target = self.program().adt_tag_layouts.get(name).is_none()
            && self.program().adt_niches.contains_key(name);
        let mut reformed = None;
        // An untagged target over a fully definite image:
        // the byte construction materialises the payload
        // completely (pointer leaves, lengths, capacities),
        // where the skeleton splice below can leave fields
        // the image denominates only in layout order
        // unmaterialised. The construction judges the
        // variant from the image's window, which is safe
        // here: a fully definite window spelling the niche
        // encoding never reaches this rebuild (the R1
        // guard above keeps the niche variant), and a
        // window spelling anything else constructs the
        // untagged variant, agreeing with the target. A
        // construction that declines, or that answers a
        // different variant, falls back to the skeleton.
        if niche_target
            && self.program().adt_niches.get(name).is_some_and(|n| {
                target == n.untagged_variant
            })
            && image.iter().all(|b| b.is_some())
        {
            if let Some(built) =
                self.construct_from_bytes(&Ty::Adt(name.clone()), &image)
            {
                if matches!(&built, Value::Enum { variant, .. } if *variant == target)
                {
                    reformed = Some(built);
                }
            }
        }
        if niche_target && reformed.is_none() {
            if let Some(new_row) = rows.get(target as usize) {
                let mut skeleton = Value::Enum {
                    variant: target,
                    fields: vec![Value::Uninit; new_row.len()],
                };
                let mut ok = true;
                for (pos, b) in image.iter().enumerate() {
                    let Some(b) = b else { continue };
                    match self.splice_storage_byte(
                        &mut skeleton,
                        &layout,
                        pos,
                        *b,
                    ) {
                        Some(Ok(())) | Some(Err(ByteVerdict::Padding(_))) => {}
                        _ => {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok {
                    reformed = Some(skeleton);
                }
            }
        } else {
            reformed =
                self.construct_from_bytes(&Ty::Adt(name.clone()), &image);
        }
        let Some(mut reformed) = reformed else {
            return;
        };
        // Retain the definite bytes the rebuilt form does
        // not answer for (its own construction may already
        // carry a retained image; it is replaced by the one
        // computed here).
        let Some(new_row) = rows.get(target as usize) else {
            return;
        };
        let new_row_len = new_row.len();
        if let Value::Enum { fields, .. } = &mut reformed {
            if fields.len() == new_row_len + 1 {
                fields.pop();
            }
        }
        let mut kept: Vec<Option<u8>> = vec![None; total];
        let mut any = false;
        for p in 0..total {
            if image[p].is_some()
                && !matches!(
                    self.storage_byte(&reformed, &layout, p),
                    Some(Ok(StorageByte::Byte(_)))
                )
            {
                kept[p] = image[p];
                any = true;
            }
        }
        // A niche variant's storage outside the window is
        // dead, but it is still storage: a byte exchange
        // that re-forms the value mid-exchange (a swap
        // whose first chunk flips the discriminant) reads
        // the remaining chunks from that storage, and real
        // memory keeps them. The retained image therefore
        // carries the dead bytes for a niche target too.
        // The flip-back this could feed -- the R1 judgement
        // reading definite outside bytes as the untagged
        // variant's own -- is guarded where it is judged:
        // a retained window that itself spells the niche
        // encoding is decisive for the niche variant (see
        // the R1 window guard above).
        if any {
            Self::enum_attach_retained_image(&mut reformed, new_row_len, kept);
        }
        *value = reformed;
    }

    /// Splice `byte` into the stored discriminant tag of
    /// the enum value in `slot` (the write side of the tag
    /// span; see [`Self::storage_byte`] for the read side).
    /// The tag's bytes are the discriminant value's own, so
    /// the splice recomputes the value the tag names. A
    /// result naming the current variant changes nothing
    /// else — the value model stores no separate tag. A
    /// result naming another variant re-forms the value as
    /// that variant over the same storage: the new variant's
    /// fields start uninitialised and every definite byte of
    /// the old storage outside the tag is spliced into them,
    /// so a field the two variants share storage with keeps
    /// its bytes and a field over old padding or unwritten
    /// storage stays uninitialised. A result naming no
    /// variant, or a re-formation whose bytes the view
    /// cannot all judge, declines (`None`): the model cannot
    /// hold an enum value for a discriminant no variant has.
    fn splice_tag_byte(
        &self,
        slot: &mut Value,
        name: &str,
        tag: &sparagmos_mir::EnumTag,
        pos: usize,
        byte: u8,
    ) -> Option<Result<(), ByteVerdict>> {
        let Value::Enum { variant, .. } = &*slot else {
            return None;
        };
        let cur = *variant as usize;
        let size = tag.size as usize;
        let off = tag.offset as usize;
        let mask: u128 = if size >= 16 {
            u128::MAX
        } else {
            (1u128 << (8 * size)) - 1
        };
        let cur_bits = tag.discriminants.get(cur)? & mask;
        let shift = 8 * (pos - off);
        let new_bits =
            (cur_bits & !(0xffu128 << shift)) | (u128::from(byte) << shift);
        let target = tag
            .discriminants
            .iter()
            .position(|d| d & mask == new_bits)?;
        if target == cur {
            return Some(Ok(()));
        }
        let layout = ByteLayout::Adt(name.to_string());
        let total = self.byte_layout_size(&layout)?;
        let old = slot.clone();
        let rows = self.program().adt_field_layouts.get(name)?;
        let new_row = rows.get(target)?;
        let mut reformed = Value::Enum {
            variant: target as u32,
            fields: vec![Value::Uninit; new_row.len()],
        };
        for p in 0..total {
            if p >= off && p < off + size {
                // The tag itself: correct by construction.
                continue;
            }
            let b = match self.storage_byte(&old, &layout, p)? {
                Ok(StorageByte::Byte(b)) => b,
                Ok(StorageByte::Padding) => continue,
                Err(ByteVerdict::Uninit) => continue,
                Err(_) => return None,
            };
            match self.splice_storage_byte(&mut reformed, &layout, p, b)? {
                Ok(()) => {}
                Err(ByteVerdict::Padding(_)) => {}
                Err(_) => return None,
            }
        }
        *slot = reformed;
        Some(Ok(()))
    }

    /// Whether the storage a byte-view target roots at is a
    /// union's: a union's byte view is its bounded storage
    /// image (a byte write composes that image, and a position
    /// outside it has no image to compose into), so a position
    /// past a union's end keeps the Outside verdict instead of
    /// denoting the frame's stack past the local the way a
    /// plain local's past-end position does (see
    /// `record_past_end_byte`).
    fn base_is_union(&self, base_ty: &Ty) -> bool {
        let Ty::Adt(name) = base_ty else {
            return false;
        };
        let key = self.adt_instance_key(name).unwrap_or_else(|| name.clone());
        self.adt_is_union(&key)
    }

    /// Record a byte a raw pointer wrote at `pos`, past the
    /// end of the storage of the local a place target roots
    /// at, in the frame's stack bytes at that address (see
    /// [`Self::past_end_addr`]): the write denotes the
    /// frame's stack past the local, not the local's own
    /// value, so it neither replaces nor errors against the
    /// local. `None` when the target is not a frame place,
    /// when the storage it roots at is a union's (see
    /// `base_is_union`), or when the address is outside the
    /// guest stack region.
    fn record_past_end_byte(
        &self,
        frames: &mut Vec<Frame>,
        target: &Resolved,
        base_ty: &Ty,
        pos: usize,
        byte: u8,
    ) -> Option<()> {
        if self.base_is_union(base_ty) {
            return None;
        }
        let Resolved::Place {
            frame_pos, local, ..
        } = target
        else {
            return None;
        };
        let frame = frames.get(*frame_pos)?;
        let addr = self.past_end_addr(frame, *local, pos)?;
        self.memory.borrow_mut().write_bytes(addr, &[byte]).ok()?;
        Some(())
    }

    /// The past-end byte at `pos` of the local a place target
    /// roots at (see [`Self::record_past_end_byte`]): the
    /// outer `None` is a target that is not a frame place, or
    /// a root storage that is a union's (see
    /// `base_is_union`); inside, the byte at that stack
    /// address, or `None` for a position no write reached
    /// (the stack byte there is indeterminate).
    fn past_end_byte(
        &self,
        frames: &[Frame],
        target: &Resolved,
        base_ty: &Ty,
        pos: usize,
    ) -> Option<Option<u8>> {
        if self.base_is_union(base_ty) {
            return None;
        }
        let Resolved::Place {
            frame_pos, local, ..
        } = target
        else {
            return None;
        };
        let frame = frames.get(*frame_pos)?;
        let addr = self.past_end_addr(frame, *local, pos)?;
        let byte = self
            .memory
            .borrow()
            .read_bytes_maybe(addr, 1)
            .ok()
            .and_then(|bytes| bytes.into_iter().next())
            .flatten();
        Some(byte)
    }


    /// The error a judged byte-view verdict reports.
    fn byte_view_error(
        &self,
        verdict: ByteVerdict,
        func: &str,
        place: &str,
        read: bool,
    ) -> InterpError {
        let verb = if read { "read" } else { "write" };
        match verdict {
            ByteVerdict::Uninit => {
                InterpError::UninitializedRead {
                    func: func.to_string(),
                    place: place.to_string(),
                }
            }
            ByteVerdict::Outside(pos) => InterpError::UnsupportedProjection {
                kind: format!(
                    "{verb} through a byte pointer at position {pos}, \
                     outside the value's storage"
                ),
            },
            ByteVerdict::Padding(pos) => InterpError::UnsupportedProjection {
                kind: format!(
                    "{verb} through a byte pointer at position {pos}, \
                     which falls in the padding of the value's layout"
                ),
            },
            ByteVerdict::InvalidChar(v) => InterpError::UnsupportedProjection {
                kind: format!("byte write assembles the invalid char value {v:#x}"),
            },
        }
    }

    /// The scalar element type a list of stored elements
    /// corroborates at byte width `width`: every written
    /// element must be a scalar that fits the width, and all
    /// of them must agree on one form; an unwritten element
    /// is the zero storage the splice convention assumes and
    /// corroborates nothing. `None` when no written element
    /// remains or the elements do not agree.
    fn scalar_elem_ty(items: &[Value], width: u64) -> Option<Ty> {
        let mut elem_ty: Option<Ty> = None;
        for item in items {
            let form = match item {
                Value::Uninit => continue,
                Value::Uint(u) => {
                    if width < 16 && *u > (1u128 << (8 * width)) - 1 {
                        return None;
                    }
                    Ty::Uint(match width {
                        1 => UintTy::U8,
                        2 => UintTy::U16,
                        4 => UintTy::U32,
                        8 => UintTy::U64,
                        _ => UintTy::U128,
                    })
                }
                Value::Int(i) => {
                    if width < 16 {
                        let bound = 1i128 << (8 * width - 1);
                        if *i < -bound || *i >= bound {
                            return None;
                        }
                    }
                    Ty::Int(match width {
                        1 => IntTy::I8,
                        2 => IntTy::I16,
                        4 => IntTy::I32,
                        8 => IntTy::I64,
                        _ => IntTy::I128,
                    })
                }
                Value::Float(f) => match width {
                    4 => {
                        if !f.is_nan() && (*f as f32) as f64 != *f {
                            return None;
                        }
                        Ty::Float(FloatTy::F32)
                    }
                    8 => Ty::Float(FloatTy::F64),
                    _ => return None,
                },
                Value::Float128(_) => {
                    if width != 16 {
                        return None;
                    }
                    Ty::Float(FloatTy::F128)
                }
                Value::Bool(_) => {
                    if width != 1 {
                        return None;
                    }
                    Ty::Bool
                }
                _ => return None,
            };
            match &elem_ty {
                None => elem_ty = Some(form),
                Some(prev) if *prev == form => {}
                Some(_) => return None,
            }
        }
        elem_ty
    }

    /// The array type that denominates a Vec place's flat
    /// storage for the byte view (see the `Place` arm of
    /// [`Self::byte_view_base`]): the value model holds a
    /// vector as its element list -- a sparse element list,
    /// or the aggregate whose fields are the elements of a
    /// `Vec`-typed local -- so the place's flat storage is
    /// that list's span, priced as an array when the records
    /// that denominate it agree: the element size conversion
    /// recorded for the local (see
    /// `ir::Body::local_elem_sizes`) and the stored elements'
    /// own scalar form at that width (see
    /// [`Self::scalar_elem_ty`]). A list they do not price
    /// (no recorded width, a width outside the scalar
    /// widths, an element that is not a scalar of the
    /// width's form, an empty list) leaves the place to its
    /// declared type.
    fn vec_place_array_ty(
        &self,
        local_elem_size: Option<u64>,
        base: &Value,
        declared_ty: &Ty,
    ) -> Option<Ty> {
        // A dense byte vector's elements are bytes by
        // construction: a one-byte recorded width prices the
        // place as the byte array of its declared length.
        if let Value::ByteVec { len, .. } = base {
            if local_elem_size != Some(1) {
                return None;
            }
            return Some(Ty::Array(
                Box::new(Ty::Uint(UintTy::U8)),
                u64::try_from(*len).ok()?,
            ));
        }
        let items: &[Value] = match base {
            Value::SparseVec { elems, .. } => elems,
            Value::Enum { fields, .. } if is_vec_adt_ty(declared_ty) => fields,
            _ => return None,
        };
        if items.is_empty() {
            return None;
        }
        let width = local_elem_size?;
        if !matches!(width, 1 | 2 | 4 | 8 | 16) {
            return None;
        }
        let elem_ty = Self::scalar_elem_ty(items, width)?;
        Some(Ty::Array(Box::new(elem_ty), items.len() as u64))
    }

    /// The array type that denominates a raw element block's
    /// flat storage for the byte view (see the `Alloc` arm of
    /// [`Self::byte_view_base`]): the block's elements are the
    /// stored tuple's items, and their width is priced only
    /// when the records that denominate it agree -- the width
    /// undisplaced shaped and element-typed accesses recorded
    /// for the block (see `record_elem_block_width`), the
    /// width the allocation's creation layout size divides
    /// into over the stored element count, and the element
    /// width the block's recorded type names (see the width
    /// derivation below for why the two size records
    /// denominate differently). Any record alone prices the
    /// block when the others are absent; records present and
    /// disagreeing, a width outside the scalar widths, a
    /// span the stated whole-block size does not cover, or a
    /// stored element that does not fit the width (or is not
    /// a scalar of one consistent form) leaves the block
    /// unpriced, and its accesses keep the element paths. An
    /// unwritten slot among the elements is the zero storage
    /// the splice convention already assumes.
    fn elem_block_byte_view_ty(&self, id: u64, base: &Value) -> Option<Ty> {
        let Value::Tuple(items) = base else {
            return None;
        };
        if items.is_empty() {
            return None;
        }
        let count = items.len() as u64;
        // The width witnesses are records of two different
        // kinds, and they denominate differently. A creation
        // layout (the allocator's own record, or a box's
        // pointee layout) spans the whole block, so the width
        // it corroborates is its size over the stored element
        // count. The recorded type is an element record: an
        // array/slice record names its element, and any other
        // record is itself the element type a typed sequence
        // access recorded (the reading `elem_block_elem_size`
        // gives it), so the width it corroborates is the
        // element's own size. Reading the type's size as the
        // block's span divides one element's size by the
        // count -- a block of four `i32` elements recorded
        // only by their element type priced as four bytes in
        // all, and a byte position inside the later elements
        // judged outside the storage.
        let creation = self.alloc_creation_layout(id);
        let layout_width = creation.and_then(|(size, _)| {
            if size == 0 || size % count != 0 {
                None
            } else {
                Some(size / count)
            }
        });
        let recorded_ty = self.alloc_ty(id);
        let ty_width = match &recorded_ty {
            Some(Ty::Array(elem, _) | Ty::Slice(elem)) => {
                self.ty_size_full(elem)
            }
            Some(t) => self.ty_size_full(t),
            None => None,
        };
        // The recorded width is the weakest witness: it is
        // the unit of whatever access denominated the block
        // first, and a byte-level algorithm over a typed
        // block records units that are not the block's
        // element width (a byte exchange's byte strides and
        // chunk strides over a word buffer), so a width that
        // disagrees with the block's own evidence does not
        // veto it. The block's own evidence outranks the
        // accesses': the recorded type first, then the
        // creation layout, and the recorded width only when
        // neither speaks (a byte block no typed access ever
        // denominated, whose byte accesses are its only
        // record). One disagreement still vetoes: a
        // creation layout spans the whole allocation,
        // which may hold more than the stored elements
        // (a box's header word before its data), so its
        // per-element quotient can denominate a
        // non-element region as an element; when no
        // recorded type speaks and the accesses' own
        // recorded width disagrees with that quotient,
        // the block stays unpriced and its accesses
        // keep the element paths.
        let recorded_width = self.elem_block_width(id);
        if ty_width.is_none() {
            if let (Some(from_layout), Some(recorded)) =
                (layout_width, recorded_width)
            {
                if from_layout != recorded {
                    return None;
                }
            }
        }
        let width = ty_width.or(layout_width).or(recorded_width)?;
        if !matches!(width, 1 | 2 | 4 | 8 | 16) {
            return None;
        }
        // The span the priced elements cover must fit the
        // whole-block span a record states: the creation
        // layout's size, or a recorded array type's size.
        let span = creation.map(|(size, _)| size).or_else(|| {
            match &recorded_ty {
                Some(Ty::Array(..)) => recorded_ty
                    .as_ref()
                    .and_then(|t| self.ty_size_full(t)),
                _ => None,
            }
        });
        if let Some(size) = span {
            if width * count > size {
                return None;
            }
        }
        let elem_ty = Self::scalar_elem_ty(items, width)?;
        Some(Ty::Array(Box::new(elem_ty), count))
    }

    /// The base value, declared base type, and error context
    /// of a place/static/allocation target, for the byte view
    /// (see [`Self::byte_view_read`]). `None` for targets the
    /// view does not judge (a constant aggregate, or a raw
    /// element block at an undisplaced position) and for a
    /// base whose declared type is
    /// not recorded: a place's is in its home body's table, a
    /// static's in the program's, and an allocation's in the
    /// record its creation point left in the allocation
    /// table -- the same three sources the `MaybeUninit`
    /// entry gate consults.
    pub(crate) fn byte_view_base(
        &self,
        frames: &[Frame],
        target: &Resolved,
    ) -> Option<(Vec<RefProj>, Value, Ty, String, String)> {
        self.with_byte_view_base(
            frames,
            target,
            |projection, base, base_ty, func, place_desc| {
                Some((
                    projection.clone(),
                    base.clone(),
                    base_ty.clone(),
                    func.to_string(),
                    place_desc.to_string(),
                ))
            },
        )
    }

    /// The byte-view base type of a place whose declared
    /// type is a bare ADT name the program-wide instance
    /// resolution cannot decide: the definition has several
    /// recorded instances in the program, so the name alone
    /// names no layout and every byte walk over the place
    /// declines. (A `ManuallyDrop<[u16; 3]>` local beside a
    /// `ManuallyDrop<u16>` elsewhere in the program: the
    /// shaped load through the element pointer `Drain::new`
    /// casts out of the wrapper then reads the wrapper whole,
    /// and the element place's assignment rejects the
    /// aggregate.) Two witnesses decide the instance the
    /// local denotes, in order: the owning body's own
    /// instance table, which records the one instantiation
    /// the body's declarations mention (see
    /// `Body::adt_instance_names`); and the local's recorded
    /// size, the same evidence an allocation's recorded root
    /// offers (see `adt_instance_for_size`) -- the one
    /// recorded instance spanning exactly the local's size.
    /// A name the program-wide resolution already decides, a
    /// name the field-layout table keys as it stands, and a
    /// pair of witnesses that decide nothing all keep the
    /// declared type, as do `Vec` locals: their positions
    /// are denominated in the buffer and identity domains,
    /// not in the value's own layout (see
    /// `compute_slot_layout`).
    pub(crate) fn byte_view_place_base_ty(&self, body: &Body, local: usize, ty: Ty) -> Ty {
        let Ty::Adt(name) = &ty else {
            return ty;
        };
        if name.as_str() == "std::vec::Vec" || name.as_str() == "alloc::vec::Vec" {
            return ty;
        }
        if self.adt_instance_key(name).is_some()
            || self.program().adt_field_layouts.contains_key(name)
        {
            return ty;
        }
        if let Some(instance) = body.adt_instance_names.get(name) {
            return Ty::Adt(instance.clone());
        }
        let size = body.local_sizes.get(local).copied().flatten().or_else(|| {
            body.local_field_layouts
                .get(local)
                .and_then(|m| m.get(&Vec::new()))
                .map(|&(size, _)| size)
        });
        match size.and_then(|size| self.adt_instance_for_size(name, size)) {
            Some(key) => Ty::Adt(key),
            None => ty,
        }
    }

    /// [`Self::byte_view_base`] with the base value borrowed
    /// from its store for the duration of the walk `f`
    /// performs, instead of cloned out of it. (The projection
    /// the walk sees may be a respelling of the target's own:
    /// see the element-spelled displacement in the `Place`
    /// arm.) The byte view's
    /// read walks run on every byte-priced access, and an
    /// owned base clones the whole aggregate or allocation
    /// each time -- a shaped load over a large allocation (a
    /// hash table's bucket array) then pays the table's whole
    /// size per byte it composes, which is the superlinear
    /// per-step cost the long-running hash-table programs met
    /// (issue #399). The borrowed walk sees exactly the value
    /// the owned read produced: the stores are only ever read
    /// while the borrow is held (the walks are pure
    /// inspections of the base value and the program's layout
    /// tables), exactly as the borrowed root walk of
    /// `pointer_crossed_target` relies on.
    /// The place arm of [`Self::with_byte_view_base`] over
    /// a base value the caller supplies, borrowed from the
    /// handle table when the root is held there (see the
    /// arm): the declared-type pricing of the place, run
    /// over the base in place.
    fn byte_view_base_of_place<R>(
        &self,
        frame: &Frame,
        body: &Body,
        local: usize,
        projection: &Vec<RefProj>,
        base: &Value,
        f: impl FnOnce(&Vec<RefProj>, &Value, &Ty, &str, &str) -> Option<R>,
    ) -> Option<R> {
        let declared_ty = body.local_tys.get(local)?.clone();
        // A byte-displaced access over a Vec place
        // (Issue #501): the local's stored value is
        // the vector's element list, a storage its
        // declared ADT type does not denominate in
        // bytes, so the view prices the place as the
        // array of its stored elements (see
        // `vec_place_array_ty`); a place they do not
        // price keeps the declared type.
        let base_ty = if projection
            .iter()
            .any(|s| matches!(s, RefProj::ByteOffset(_)))
        {
            self.vec_place_array_ty(
                body.local_elem_sizes.get(local).copied().flatten(),
                base,
                &declared_ty,
            )
            .unwrap_or(declared_ty)
        } else {
            declared_ty
        };
        let base_ty = self.byte_view_place_base_ty(body, local, base_ty);
        // A displaced position over this place spelled
        // as a leading element step followed only by
        // view steps: the pointer arithmetic that
        // formed the target denominated its
        // displacement in the local's recorded element
        // size (a `Vec` local's buffer element size
        // above all), where the same arithmetic over a
        // local with no such record spells a byte
        // displacement. The trailing views denominate
        // the position's own type (a byte chunk of the
        // place's flat storage), so the step denotes
        // the flat displacement it counts to, and the
        // walk below prices the byte spelling -- the
        // same denomination the address walk gives
        // this spelling once its buffer reading
        // declines (see `byte_view_position`).
        let elem_spelled = displaced_index_projection(
            projection,
            body.local_elem_sizes
                .get(local)
                .copied()
                .flatten(),
        );
        let projection = match &elem_spelled {
            Some(spelled) => spelled,
            None => projection,
        };
        f(
            projection,
            base,
            &base_ty,
            &frame.func,
            &describe_resolved(local, projection),
        )
    }

    pub(crate) fn with_byte_view_base<R>(
        &self,
        frames: &[Frame],
        target: &Resolved,
        f: impl FnOnce(&Vec<RefProj>, &Value, &Ty, &str, &str) -> Option<R>,
    ) -> Option<R> {
        match target {
            Resolved::Place {
                frame_pos,
                local,
                projection,
            } => {
                let frame = frames.get(*frame_pos)?;
                let body = self.program().functions.get(&frame.func)?;
                // The base only prices the view's steps, so
                // a handle-held root is borrowed for the
                // tail instead of cloned through
                // `local_value_opt`: a byte view over a
                // large dense buffer otherwise copies the
                // whole buffer per access. Every closure
                // passed to `with_byte_view_base` only reads
                // through the base, so the borrow is never
                // invalidated from inside the tail.
                let held = self
                    .local_handles
                    .borrow()
                    .contains_key(&(frame.id, *local));
                if held {
                    let handles = self.local_handles.borrow();
                    let base = handles.get(&(frame.id, *local))?;
                    return self.byte_view_base_of_place(
                        frame, body, *local, projection, base, f,
                    );
                }
                let base = self.local_value_opt(frame, *local)?;
                return self.byte_view_base_of_place(
                    frame, body, *local, projection, &base, f,
                );
            }
            Resolved::Static { name, projection } => {
                let base_owned = self.static_value(name).ok()?;
                let base = &base_owned;
                let base_ty = self.program().static_tys.get(name)?.clone();
                let func = frames
                    .last()
                    .map(|f| f.func.clone())
                    .unwrap_or_else(|| "<static>".to_string());
                f(
                    projection,
                    base,
                    &base_ty,
                    &func,
                    &format!("static {name}"),
                )
            }
            Resolved::Alloc { id, projection } => {
                // A raw element block's record, when one
                // exists, is its element type, which does not
                // denominate the block's whole storage; the
                // block's positions keep the element paths.
                // A byte-displaced position is the exception
                // (Issue #501): the displacement denominates
                // in bytes over the block's flat storage, a
                // position no element path names, so the view
                // prices the block as the array its allocation
                // layout and stored elements corroborate (see
                // `foreign_elem_block_birth`); a block they do
                // not price keeps the element paths.
                let base_owned = self.alloc_value(*id)?;
                let base = &base_owned;
                let func = frames
                    .last()
                    .map(|f| f.func.clone())
                    .unwrap_or_else(|| "<allocation>".to_string());
                let place_desc = format!("allocation #{id}");
                if self.is_elem_block(*id) {
                    if !projection
                        .iter()
                        .any(|s| matches!(s, RefProj::ByteOffset(_)))
                    {
                        return None;
                    }
                    let base_ty = self.elem_block_byte_view_ty(*id, base)?;
                    return f(projection, base, &base_ty, &func, &place_desc);
                }
                let base_ty = self.alloc_ty(*id)?;
                f(projection, base, &base_ty, &func, &place_desc)
            }
            _ => None,
        }
    }

    /// A shaped whole-pointee load through a byte-displaced
    /// target (see [`Self::shaped_load`]): the load's bytes are
    /// composed one by one through the byte view, little-endian,
    /// and the composed pattern is constructed through the
    /// shape — the same composition `read_punned_int` performs
    /// for a type-punned pointer. `None` when the byte view
    /// does not judge the target or any of the load's bytes.
    /// A load whose bytes are all indeterminate (padding)
    /// answers the indeterminate value itself; a load only
    /// partly over indeterminate bytes has no honest scalar
    /// to construct and is not judged.
    /// The target a shaped load is judged against, when
    /// the load's target is a raw element block priced as
    /// bytes (see `foreign_elem_block_birth`) and its steps
    /// are pure index steps: the steps denominate in the
    /// load shape's own width -- the pointer cast that
    /// widened the pointee re-denominated its target in
    /// the wider pointee's units -- so they are rewritten
    /// as the byte displacements they denote, the form
    /// the load's byte-denominated judgements price. Any
    /// other target keeps its form (`None`).
    pub(crate) fn byte_denominated_shaped_target(
        &self,
        target: &Resolved,
        shape: &ScalarShape,
        ty: Option<&Ty>,
    ) -> Option<Resolved> {
        let Resolved::Alloc { id, projection } = target else {
            return None;
        };
        if !self.is_elem_block(*id)
            || projection.is_empty()
            || !projection
                .iter()
                .all(|s| matches!(s, RefProj::Index(_)))
        {
            return None;
        }
        let width = i128::from(shape.bits() / 8);
        if width <= 1 {
            return None;
        }
        let base = self.alloc_value(*id)?;
        // A block a denomination record prices as a byte
        // array IS byte storage: a load over it denominates
        // in bytes whatever its own type says, and the
        // rewrite fires. A block only the stored values
        // price as bytes (see `foreign_elem_block_birth`)
        // may be wider elements stored with small values:
        // there the rewrite is only for loads that
        // reinterpret the storage (a wrapper ADT, or a
        // scalar wider than the place's own type) — a load
        // whose own place type is the scalar the shape
        // denotes is an element load, whose index steps
        // denominate in that element, and the target keeps
        // its form.
        let recorded = self.elem_block_byte_view_ty(*id, &base);
        let recorded_byte = matches!(
            &recorded,
            Some(Ty::Array(elem, _))
                if matches!(&**elem, Ty::Uint(UintTy::U8) | Ty::Int(IntTy::I8))
        );
        let birth = match recorded {
            Some(ty) => ty,
            None => self.foreign_elem_block_birth(*id, &base)?,
        };
        let Ty::Array(elem, count) = &birth else {
            return None;
        };
        if !matches!(&**elem, Ty::Uint(UintTy::U8) | Ty::Int(IntTy::I8)) {
            return None;
        }
        if !recorded_byte {
            if let Some(ty) = ty {
                let scalar = matches!(
                    ty,
                    Ty::Uint(_) | Ty::Int(_) | Ty::Float(_) | Ty::Bool
                );
                if scalar
                    && self.ty_size_full(ty) == Some(u64::from(shape.bits() / 8))
                {
                    return None;
                }
            }
        }
        // The rewrite asserts the block's storage is the
        // byte array of `count` bytes, so it may only fire
        // when the load's whole span fits that storage: a
        // load that reaches past it is an element load over
        // wider storage the byte reading misjudges (an
        // element read at index k of a block of fewer, wider
        // elements stored with small values), and keeps the
        // target's own denomination.
        let extent = i128::from(*count);
        let fits = projection.iter().all(|step| match step {
            RefProj::Index(k) => (*k as i128) * width + width <= extent,
            _ => false,
        });
        if !fits {
            return None;
        }
        let projection = projection
            .iter()
            .map(|step| match step {
                RefProj::Index(k) => RefProj::ByteOffset((*k as i128) * width),
                other => other.clone(),
            })
            .collect();
        Some(Resolved::Alloc {
            id: *id,
            projection,
        })
    }

    pub(crate) fn byte_view_shaped_load(
        &self,
        frames: &[Frame],
        target: &Resolved,
        shape: &ScalarShape,
    ) -> Option<InterpResult<Value>> {
        // A load over a union's storage reinterprets the
        // union's byte span (see `union_shaped_load`): the
        // per-byte composition below cannot judge a partly
        // determined span, whose unwritten bytes arrive as
        // uninitialised verdicts.
        if let Some(view) = self.union_shaped_load(frames, target, shape) {
            return Some(view);
        }
        // A shaped load over a sequence header's place spelled
        // as a leading element step followed only by views
        // (the pointer-arithmetic form over a `Vec` local):
        // the step denominates in the buffer the header heads,
        // whose elements the typed paths own (the vec-storage
        // span judgements), while this view's flat price walks
        // the header value's own storage under the header's
        // layout -- a composition of the header's bytes, not
        // the buffer's. Decline to the typed paths, the same
        // priority the address walk gives this spelling (see
        // `byte_view_position`'s header denomination, which
        // stands for the accesses the buffer reading does not
        // judge).
        if let Resolved::Place { projection, .. }
        | Resolved::Value(_, projection) = target
        {
            if projection.len() > 1
                && matches!(projection.first(), Some(RefProj::Index(_)))
                && projection[1..]
                    .iter()
                    .all(|s| matches!(s, RefProj::View(_)))
            {
                if let Some(base_ty) = self.with_byte_view_base(
                    frames,
                    target,
                    |_, _, base_ty, _, _| Some(base_ty.clone()),
                ) {
                    if is_vec_adt_ty(&base_ty) {
                        return None;
                    }
                }
            }
        }
        let width = (shape.bits() / 8) as usize;
        if width == 0 || width > 16 {
            return None;
        }
        // A shaped load over an element block no record
        // denominates, priced as a byte stream (see
        // `byte_rule_base`): compose its bytes directly
        // when the byte view's own base does not price the
        // target. The composition is bounded by the priced
        // storage: a byte it cannot judge declines the
        // whole load to the other paths.
        if self
            .with_byte_view_base(frames, target, |_, _, _, _, _| Some(()))
            .is_none()
        {
            if let Some((projection, base, base_ty, _, _)) =
                self.byte_rule_base(frames, target)
            {
                if projection
                    .iter()
                    .all(|s| matches!(s, RefProj::ByteOffset(_)))
                {
                    let layout = self.byte_layout_of_ty(&base_ty)?;
                    let pos = match self
                        .byte_view_position(&base_ty, &projection, 0)?
                    {
                        Ok(p) => p,
                        Err(_) => return None,
                    };
                    let mut bits: u128 = 0;
                    let mut indet = 0usize;
                    for k in 0..width {
                        match self.storage_byte(&base, &layout, pos + k)? {
                            Ok(StorageByte::Byte(b)) => {
                                bits |= u128::from(b) << (8 * (k as u32));
                            }
                            Ok(StorageByte::Padding) => indet += 1,
                            Err(_) => return None,
                        }
                    }
                    if indet > 0 {
                        if indet == width {
                            return Some(Ok(Value::Uninit));
                        }
                        return None;
                    }
                    return Some(self.construct_scalar(bits, shape));
                }
            }
        }
        let mut bits: u128 = 0;
        let mut indet = 0usize;
        for k in 0..width {
            match self.byte_view_read(frames, target, k as i128, false)? {
                Ok(Value::Uint(b)) => bits |= (b & 0xff) << (8 * k),
                Ok(Value::Uninit) => indet += 1,
                Ok(_) => return None,
                // A byte the storage never determined -- the
                // bytes of a field the base value's current
                // form does not occupy (an enum variant's dead
                // payload, above all) -- is indeterminate to
                // a reinterpretation load exactly as a padding
                // byte is: the plain byte read keeps its
                // uninitialised verdict, and the composition
                // below judges the load's indeterminacy as a
                // whole (wholly indeterminate is the
                // uninitialised value; partly indeterminate
                // declines to the other paths).
                Err(InterpError::UninitializedRead { .. }) => indet += 1,
                Err(e) => return Some(Err(e)),
            }
        }
        if indet > 0 {
            if indet == width {
                return Some(Ok(Value::Uninit));
            }
            return None;
        }
        Some(self.construct_scalar(bits, shape))
    }

    /// A shaped load whose position is a union's storage
    /// (consulted by `byte_view_shaped_load`): the load reinterprets
    /// the union's byte span through the shape, the reading a
    /// union field read performs (see `union_field_read`) --
    /// bytes no write determined contribute zero, and a span
    /// no byte of which is determined is an uninitialised
    /// read. The byte view's own composition cannot judge the
    /// partly determined span: its unwritten union bytes
    /// arrive as uninitialised verdicts, indistinguishable
    /// from a genuinely uninitialised span. `None` when the
    /// position is not a union's storage this view prices
    /// (a step it cannot walk, or a displacement into the
    /// union rather than a position at its base), leaving
    /// the load to the other paths.
    pub(crate) fn union_shaped_load(
        &self,
        frames: &[Frame],
        target: &Resolved,
        shape: &ScalarShape,
    ) -> Option<InterpResult<Value>> {
        self.with_byte_view_base(
            frames,
            target,
            |projection, base, base_ty, func, place_desc| {
        // The walk prices field steps only: any other step
        // puts the load inside the union's span rather than
        // at its base, a position the field reading does
        // not name.
        if projection
            .iter()
            .any(|s| !matches!(s, RefProj::Field(_) | RefProj::Downcast(_)))
        {
            return None;
        }
        let value = project_value_ref(base, projection, func, place_desc).ok()?;
        // A union already in its byte form carries its span
        // directly; no type walk is needed to name it.
        if let Value::UnionBytes { bytes } = &*value {
            return Some(self.union_bytes_decode(bytes, shape, func, place_desc));
        }
        let (_, pos_ty, _) = self.projection_storage_offset(base_ty, projection)?;
        let Ty::Adt(name) = pos_ty? else {
            return None;
        };
        let key = self
            .adt_instance_key(&name)
            .unwrap_or_else(|| name.clone());
        if !self.adt_is_union(&key) {
            return None;
        }
        let image = self.union_storage_image(&value, &key)?;
        Some(self.union_bytes_decode(&image, shape, func, place_desc))
            },
        )
    }

    /// Compose a shaped scalar load at a target's structural
    /// position through the byte view: a byte pointer (or a
    /// scalar format argument) aimed at the base of an
    /// aggregate value denotes the bytes at that position, not
    /// the aggregate — a `*const u8` at a struct's address
    /// reads the struct's first byte. The composition applies
    /// only when the value at the position is not already a
    /// scalar the shape flattens (that load is the plain one),
    /// and only when every byte of the shape's width is judged
    /// by the recorded layout; anything else is left to the
    /// existing paths.
    pub(crate) fn byte_view_compose(
        &self,
        frames: &[Frame],
        target: &Resolved,
        shape: &ScalarShape,
    ) -> Option<InterpResult<Value>> {
        if !matches!(
            shape,
            ScalarShape::Int { .. }
                | ScalarShape::Float { .. }
                | ScalarShape::Bool
                | ScalarShape::Char
        ) {
            return None;
        }
        let width = (shape.bits() / 8) as usize;
        if width == 0 || width > 16 {
            return None;
        }
        let (projection, base, base_ty, func, place_desc) =
            self.byte_view_base(frames, target)?;
        if projection
            .iter()
            .any(|s| matches!(s, RefProj::ByteOffset(_)))
        {
            return None;
        }
        let (pos, ..) = self.projection_storage_offset(&base_ty, &projection)?;
        let position_value =
            project_value(base.clone(), &projection, &func, &place_desc).ok()?;
        // A position holding a pointer value is not an
        // aggregate whose bytes the shape reinterprets: a
        // scalar load aimed at the position denotes the
        // pointee, which the plain and shaped paths resolve
        // through the pointer itself. Composing here would
        // read the pointer word's own bytes -- priced through
        // the address model, an interned address's low bytes
        // above all -- as the scalar, which is how a scalar
        // format argument captured as a reference to a value
        // (a downcast payload's `&i32`, whose pointee lives
        // only as a value) came to print the low word of the
        // value's interned address instead of the value.
        // The pointer layout the swap bodies price (see the
        // `Ty::Ref` arm of `byte_layout_of_ty`) serves
        // positions inside aggregates -- a header's pointer
        // field reached by projection -- not a bare pointer
        // at the composed position itself.
        if matches!(
            position_value,
            Value::Ref(_) | Value::FatRef { .. } | Value::DynRef { .. }
        ) {
            return None;
        }
        // A position value that already IS a value of the
        // shape's own kind is the plain load. One that merely
        // flattens under the shape (an unsigned integer under
        // a signed shape of the same width) is a different
        // reading of the position's bits, and the composition
        // below is its reading.
        if self.flatten_scalar(&position_value, shape).is_ok()
            && scalar_agrees_with_shape(&position_value, shape)
        {
            return None;
        }
        let layout = self.byte_layout_of_ty(&base_ty)?;
        let mut bits: u128 = 0;
        let mut indet = 0usize;
        for k in 0..width {
            match self.storage_byte(&base, &layout, pos + k)? {
                Ok(StorageByte::Byte(byte)) => {
                    bits |= u128::from(byte) << (8 * k)
                }
                // A composition over padding bytes: wholly
                // indeterminate bytes compose the indeterminate
                // value; a partly indeterminate composition
                // has no honest scalar and is not judged.
                Ok(StorageByte::Padding) => indet += 1,
                Err(verdict) => {
                    return Some(Err(self.byte_view_error(
                        verdict,
                        &func,
                        &place_desc,
                        true,
                    )))
                }
            }
        }
        if indet > 0 {
            if indet == width {
                return Some(Ok(Value::Uninit));
            }
            return None;
        }
        Some(self.construct_scalar(bits, shape))
    }

    /// The element a scalar-backed slice denotes when the
    /// slice's element type is a scalar of the storage's own
    /// width but a different kind (a punned view: a `&[f32]`
    /// over a `u32` place, a `&[u32]` over an `f32`): the
    /// storage's bytes under its declared layout, constructed
    /// through the element's shape. The storage's own value is
    /// a different reading of the same bytes, so a snapshot
    /// holding it (an iterator's element snapshot) shows the
    /// wrong value to every consumer that resolves the element
    /// directly. `None` when the view is not such a pun --
    /// either side not a scalar, the kinds in agreement, the
    /// widths apart, or the storage's bytes beyond judgement --
    /// in which case the element is the storage value itself.
    pub(crate) fn punned_scalar_element(
        &self,
        frames: &[Frame],
        target: &Resolved,
        elem_tag: &str,
    ) -> Option<Value> {
        let shape = scalar_shape_of_tag(elem_tag)?;
        let root_ty = self.with_byte_view_base(
            frames,
            target,
            |_, _, base_ty, _, _| Some(base_ty.clone()),
        )?;
        let root_kind = match self.byte_layout_of_ty(&root_ty) {
            Some(ByteLayout::Scalar(kind)) => kind,
            _ => return None,
        };
        if scalar_kind_key(root_kind) == scalar_shape_key(&shape) {
            return None;
        }
        let width = root_kind.width();
        if width != (shape.bits() / 8) as usize {
            return None;
        }
        let bytes = self.scalar_storage_layout_bytes(frames, target, width)?;
        let mut bits: u128 = 0;
        for (i, byte) in bytes.iter().enumerate() {
            bits |= u128::from(*byte) << (8 * i);
        }
        self.construct_scalar(bits, &shape).ok()
    }

    /// The pointee a format argument of scalar type `ty`
    /// (the argument's rendered type tag) denotes through a
    /// byte-displaced target: the tag is the load's width, so
    /// the byte view composes the value exactly (see
    /// [`Self::byte_view_shaped_load`]). `None` when the tag
    /// names no scalar shape, the target is not a reference to
    /// a judged position, or the view does not judge it. The
    /// `Pointer` trait never reaches here: it asks for the
    /// argument's address, not its pointee (the caller keeps
    /// it on the plain path).
    pub(crate) fn byte_view_fmt_arg(
        &self,
        frames: &[Frame],
        target: &Value,
        ty: &str,
    ) -> Option<InterpResult<Value>> {
        let shape = scalar_shape_of_tag(ty)?;
        let mut resolved = self.deref_value(frames, target).ok()?;
        // The argument's target can denote a place holding the
        // reference itself (an argument spilled through a
        // local, the shape a raw `core::fmt::rt::Argument`
        // carries): the plain resolution follows the reference
        // chain to the pointee, and the byte view must reach
        // the same position before it can judge it. The hop
        // guard mirrors `resolve_ref`'s: the shapes that
        // resolve to themselves are not followed.
        for _ in 0..8 {
            if let Some(view) = self
                .byte_view_shaped_load(frames, &resolved, &shape)
                .or_else(|| self.byte_view_compose(frames, &resolved, &shape))
            {
                return Some(view);
            }
            let value = self.read_resolved(frames, &resolved).ok()?;
            // A position the byte view cannot place (an
            // element position of a sequence form, above all)
            // whose plainly read value flattens under the
            // shape but is not a value of the shape's own
            // kind: the storage holds the pointee's bits
            // under a different scalar kind (a punned view),
            // and the tag is the reading that counts, so the
            // value is constructed from those bits. A boolean
            // shape has no flattening from an integer value;
            // the byte it denotes is the pattern.
            if !matches!(
                value,
                Value::Ref(_)
                    | Value::FatRef { .. }
                    | Value::DynRef { .. }
            ) && !scalar_agrees_with_shape(&value, &shape)
            {
                let bits = match self.flatten_scalar(&value, &shape) {
                    Ok(bits) => Some(bits),
                    Err(_) => match (&shape, &value) {
                        (ScalarShape::Bool, Value::Uint(b)) => {
                            Some(u128::from(*b != 0))
                        }
                        (ScalarShape::Bool, Value::Int(b)) => {
                            Some(u128::from(*b != 0))
                        }
                        _ => None,
                    },
                };
                if let Some(bits) = bits {
                    if let Ok(constructed) =
                        self.construct_scalar(bits, &shape)
                    {
                        return Some(Ok(constructed));
                    }
                }
            }
            resolved = match &value {
                Value::Ref(RefTarget::Null)
                | Value::Ref(RefTarget::Address(_)) => break,
                Value::FatRef { base, .. }
                    if matches!(
                        &**base,
                        Value::Tuple(_)
                            | Value::SparseVec { .. }
                            | Value::ByteVec { .. }
                            | Value::Ref(RefTarget::Address(_))
                    ) =>
                {
                    break
                }
                Value::Ref(_) | Value::FatRef { .. } => {
                    self.deref_value(frames, &value).ok()?
                }
                _ => break,
            };
        }
        None
    }

    /// The pointee a format argument of array type `ty` (the
    /// argument's rendered type tag) denotes through a fat
    /// pointer cast that regrouped the storage's elements:
    /// the argument's target is an element place of the birth
    /// storage (a `[[u8; 3]; 2]` array) while the tag names
    /// the element under the cast's shape (`[u8; 2]`), so the
    /// element is composed from the storage's bytes at the
    /// access-side offset -- the same composition a body place
    /// read through the cast performs (see
    /// [`Self::foreign_read`]). `None` when the tag names no
    /// array type, the target is not a single index step over
    /// an array birth, the tag's shape is the birth element's
    /// own (the ordinary resolution already reads the
    /// access-side value), the span runs past the storage, or
    /// a byte cannot be judged.
    pub(crate) fn regrouped_fmt_arg(
        &self,
        frames: &[Frame],
        target: &Value,
        ty: &str,
    ) -> Option<InterpResult<Value>> {
        let mut tag = ty;
        loop {
            tag = tag.trim_start();
            if let Some(rest) = tag.strip_prefix("&mut ") {
                tag = rest;
            } else if let Some(rest) = tag.strip_prefix('&') {
                tag = rest;
            } else if let Some(rest) = tag.strip_prefix("*const ") {
                tag = rest;
            } else if let Some(rest) = tag.strip_prefix("*mut ") {
                tag = rest;
            } else {
                break;
            }
        }
        let access = crate::builtins::ty_from_tag(tag)?;
        if !matches!(access, Ty::Array(..)) {
            return None;
        }
        let resolved = self.deref_value(frames, target).ok()?;
        let (birth, projection) = self.target_birth(frames, &resolved)?;
        let Ty::Array(birth_elem, _) = &birth else {
            return None;
        };
        // A denomination the target's dereference recorded
        // (see `RefProj::View`) does not move the position:
        // stripped of it, the step sequence is the element
        // place this composition prices, and its index
        // counts in the recorded view's elements -- the
        // shape the tag names (`access`), so a recorded
        // sequence view denominating by another element is
        // not this composition.
        for step in projection {
            if let RefProj::View(Ty::Slice(e) | Ty::Array(e, _)) = step {
                if **e != access {
                    return None;
                }
            }
        }
        let mut steps = projection
            .iter()
            .filter(|s| !matches!(s, RefProj::View(_)));
        let (Some(RefProj::Index(k)), None) = (steps.next(), steps.next())
        else {
            return None;
        };
        let k = *k;
        if access == **birth_elem {
            return None;
        }
        let elem_size = usize::try_from(self.ty_size(&access)?).ok()?;
        if elem_size == 0 {
            return None;
        }
        let off = k.checked_mul(elem_size)?;
        let birth_size = usize::try_from(self.ty_size(&birth)?).ok()?;
        if off.checked_add(elem_size)? > birth_size {
            return None;
        }
        let layout = self.byte_layout_of_ty(&birth)?;
        let mut bytes = Vec::with_capacity(elem_size);
        self.with_target_root_value(frames, &resolved, |root| {
            for i in 0..elem_size {
                match self.foreign_byte(root, &layout, off + i)? {
                    ForeignByte::Byte(b) => bytes.push(Some(b)),
                    ForeignByte::Padding => bytes.push(None),
                    ForeignByte::Uninit => return None,
                }
            }
            Some(())
        })?;
        self.construct_from_bytes(&access, &bytes).map(Ok)
    }

    /// The re-basing of a shaped store whose position crosses
    /// into a `Vec` field of the base value (see the call in
    /// [`Self::byte_view_shaped_store`]): the longest prefix
    /// of `projection` whose stepped declared type is a Vec,
    /// the remaining steps (an absorbed element position:
    /// index, byte-offset and denomination steps only), the
    /// vector's stored value, the array type that prices its
    /// element list, and the root base and type the composed
    /// vector is stored back into. The element type is priced
    /// from the recorded instance tag of the field step that
    /// enters the vector (`std::vec::Vec<u32, ..>` names its
    /// element), and the stored elements must agree with it
    /// as a scalar form (see [`Self::vec_place_array_ty`]).
    /// `None` when no prefix enters a Vec, the remaining
    /// steps are not an element position, or the records do
    /// not price the list: the store keeps the ordinary path.
    fn nested_vec_rebase(
        &self,
        base: &Value,
        base_ty: &Ty,
        projection: &[RefProj],
    ) -> Option<(Vec<RefProj>, Vec<RefProj>, Value, Ty, Value, Ty)> {
        if projection.len() < 2 {
            return None;
        }
        for k in 1..projection.len() {
            let head = &projection[..k];
            let rest = &projection[k..];
            if !rest.iter().all(|step| matches!(
                step,
                RefProj::Index(_) | RefProj::ByteOffset(_) | RefProj::View(_)
            )) {
                continue;
            }
            let Some(vec_ty) = step_ty_across(
                Some(self.program()),
                Some(base_ty.clone()),
                head,
            ) else {
                continue;
            };
            if !is_vec_adt_ty(&vec_ty) {
                continue;
            }
            // The instance tag of the field step that enters
            // the vector, walked with the variant a downcast
            // step records: it names the element type.
            let mut parent_ty = Some(base_ty.clone());
            let mut variant = 0usize;
            let mut elem_tag: Option<String> = None;
            for (i, step) in head.iter().enumerate() {
                match step {
                    RefProj::Downcast(v) => variant = *v as usize,
                    RefProj::Field(f) => {
                        if i + 1 == head.len() {
                            let Ty::Adt(name) = parent_ty.as_ref()?
                            else {
                                return None;
                            };
                            let key = self
                                .adt_instance_key(name)
                                .unwrap_or_else(|| name.clone());
                            elem_tag = self
                                .adt_field_tag(&key, variant, *f)
                                .and_then(|tag| vec_elem_tag(&tag));
                        }
                        variant = 0;
                        parent_ty = step_ty_across(
                            Some(self.program()),
                            parent_ty,
                            std::slice::from_ref(step),
                        );
                    }
                    RefProj::UnionField { .. } => {
                        if i + 1 == head.len() {
                            return None;
                        }
                        variant = 0;
                        parent_ty = step_ty_across(
                            Some(self.program()),
                            parent_ty,
                            std::slice::from_ref(step),
                        );
                    }
                    _ => {}
                }
            }
            let elem_tag = elem_tag?;
            let elem_ty = self.ty_of_field_tag(&elem_tag)?;
            let (elem_size, _) = self.layout_of(&elem_tag)?;
            let vec_value =
                project_value(base.clone(), head, "<nested-vec>", "<nested-vec>")
                    .ok()?;
            let array_ty = self.vec_place_array_ty(
                Some(u64::try_from(elem_size).ok()?),
                &vec_value,
                &vec_ty,
            )?;
            if array_ty
                != Ty::Array(
                    Box::new(elem_ty),
                    match &vec_value {
                        Value::SparseVec { elems, .. } => elems.len() as u64,
                        Value::ByteVec { len, .. } => *len as u64,
                        Value::Enum { fields, .. } => fields.len() as u64,
                        _ => return None,
                    },
                )
            {
                return None;
            }
            return Some((
                head.to_vec(),
                rest.to_vec(),
                vec_value,
                array_ty,
                base.clone(),
                base_ty.clone(),
            ));
        }
        None
    }

    /// A shaped whole-pointee store through a byte-displaced
    /// target (see [`Self::shaped_store`]): the value's bytes
    /// are spliced into a clone of the base value through the
    /// byte view, and the composed base is written back whole,
    /// so a position the view cannot judge leaves the store
    /// exactly as it was (the caller keeps the existing path)
    /// and a judged position is never half-written.
    pub(crate) fn byte_view_shaped_store(
        &self,
        frames: &mut Vec<Frame>,
        target: &Resolved,
        value: &Value,
        shape: &ScalarShape,
    ) -> Option<InterpResult<()>> {
        let _retention = RetentionGuard::arm();
        let bits = self.flatten_scalar(value, shape).ok()?;
        let width = (shape.bits() / 8) as usize;
        if width == 0 || width > 16 {
            return None;
        }
        // A lone byte store at a byte-denominated position
        // over a handle-held element block whose fiction
        // does not denominate the position as one of its
        // own bytes belongs to the block's guest memory,
        // where the typed write path's byte route puts it
        // (see `write_resolved_typed`): the block's byte
        // readers -- a raw table's control-group loads
        // above all -- consult the memory image at the
        // fiction's uninitialised slots, so a byte spliced
        // into the fiction here is invisible to them and
        // the two storages disagree about the position (a
        // table's control byte held only in the fiction
        // left the memory image's group one full bucket
        // short of the table's item count, and the
        // count-bounded bucket iterator stepped into the
        // replicated control group and formed a bucket
        // pointer before the block). Decline: the caller's
        // ordinary path takes the byte route.
        if width == 1 {
            if let Resolved::Alloc { id, projection } = target {
                if self.alloc_is_handle_held(*id) && self.is_elem_block(*id) {
                    if let [RefProj::ByteOffset(d)] = projection.as_slice() {
                        if *d >= 0
                            && !self.held_fiction_covers_byte(*id, *d as u64)
                        {
                            return None;
                        }
                    }
                }
            }
        }
        let (projection, mut base, mut base_ty, func, place_desc) =
            self.byte_view_base(frames, target)?;
        // A shaped store over an element block whose stored
        // value is the written prefix of a wider allocation
        // (a handle-held block's fiction holds the elements
        // that were written, its unwritten tail padding only
        // in the element reading; see `elem_block_elements`):
        // the byte view prices the block by that prefix, so a
        // store into the unwritten tail -- a hash table's
        // control bytes, set while the bucket region below
        // them is still partly unmaterialised -- judges
        // outside the priced array though it lands inside
        // the block. The creation layout is the block's own
        // extent record: when it denominates in the priced
        // array's element width to a wider count, the base
        // extends to that count with the uninitialised value
        // (the padding the element reading itself applies)
        // and the price follows, so the splice judges the
        // store against the storage the guest allocated.
        if let Resolved::Alloc { id, .. } = target {
            let extension = (|| -> Option<(Value, Ty)> {
                let (Ty::Array(elem, count), Value::Tuple(items)) =
                    (&base_ty, &base)
                else {
                    return None;
                };
                if items.len() as u64 != *count {
                    return None;
                }
                let width = self.ty_size_full(elem)?;
                if width == 0 {
                    return None;
                }
                let (size, _) = self.alloc_creation_layout(*id)?;
                if size % width != 0 {
                    return None;
                }
                let full = size / width;
                if full <= *count {
                    return None;
                }
                let mut items = items.clone();
                items.resize(full as usize, Value::Uninit);
                Some((
                    Value::Tuple(items),
                    Ty::Array(elem.clone(), full),
                ))
            })();
            if let Some((extended_base, extended_ty)) = extension {
                base = extended_base;
                base_ty = extended_ty;
            }
        }
        // A shaped store over a Vec held inside the base value
        // (Issue #501, the nested form): the position's
        // projection crosses a field step into a `Vec` field
        // and then denotes an absorbed element position inside
        // that vector's element list, exactly the root-Vec
        // shape one field deeper. The root pricing below only
        // denominates a base that *is* the vector, so the
        // store fell to the whole-element assignment and a
        // narrower (or wider, or differently-kinded) pointee
        // replaced the denoted element whole. When a prefix
        // of the projection steps into a Vec whose element
        // list the field's recorded instance tag prices as an
        // array, the store is re-based at that vector: the
        // splice runs over the vector's value under the array
        // type, and the composed vector is stored back into
        // the root base at the prefix before the write-back
        // below stores the root whole.
        let mut nested_vec: Option<(Vec<RefProj>, Value, Ty)> = None;
        let nested_projection: Vec<RefProj>;
        let projection: &[RefProj] = if is_vec_adt_ty(&base_ty) {
            &projection
        } else {
            match self.nested_vec_rebase(&base, &base_ty, &projection) {
                Some((head, rest, vec_value, array_ty, root_base, root_ty)) => {
                    nested_projection = rest;
                    nested_vec = Some((head, root_base, root_ty));
                    base = vec_value;
                    base_ty = array_ty;
                    &nested_projection
                }
                None => &projection,
            }
        };
        // A shaped store over a Vec place whose position the
        // offset evaluation absorbed into an element index
        // (Issue #501): the place's declared ADT type does not
        // denominate its element list's storage in bytes, so
        // -- as `byte_view_base` already does for a
        // byte-displaced position -- the view prices the
        // place as the array of its stored elements; a list
        // they do not price keeps the declared type, and the
        // store keeps the ordinary path.
        let base_ty = if matches!(target, Resolved::Place { .. })
            && is_vec_adt_ty(&base_ty)
        {
            let priced = match target {
                Resolved::Place {
                    frame_pos, local, ..
                } => frames.get(*frame_pos).and_then(|frame| {
                    let body = self.program().functions.get(&frame.func)?;
                    self.vec_place_array_ty(
                        body.local_elem_sizes.get(*local).copied().flatten(),
                        &base,
                        &base_ty,
                    )
                }),
                _ => None,
            };
            priced.unwrap_or(base_ty)
        } else {
            base_ty
        };
        let pos = if projection
            .iter()
            .any(|s| matches!(s, RefProj::ByteOffset(_)))
        {
            match self.byte_view_position(&base_ty, &projection, 0)? {
                Ok(p) => p,
                Err(neg) => {
                return Some(Err(InterpError::UnsupportedProjection {
                        kind: format!(
                            "write through a pointer displaced {neg} bytes from a value boundary [W3443]"
                        ),
                    }))
                }
            }
        } else {
            // A shaped store aimed at a structural position
            // whose storage is wider than the shape — a byte
            // store at an element's first byte, whose target
            // the offset evaluation absorbed into the element
            // index, or at an aggregate's base: the plain
            // whole-value store would replace the whole element
            // or aggregate with the byte, so the shape's bytes
            // are spliced at the position instead. A position
            // the shape already covers exactly (a plain scalar
            // store) keeps the whole-value store.
            let (off, pos_ty, pos_size) = self.projection_storage_offset(&base_ty, projection)?;
            let position_value =
                project_value(base.clone(), &projection, &func, &place_desc).ok()?;
            let wider_scalar = matches!(
                (&pos_ty, &position_value),
                (Some(t), Value::Int(_) | Value::Uint(_) | Value::Float(_) | Value::Float128(_) | Value::Bool(_))
                    if self.ty_size(t).is_some_and(|s| s as usize > width)
            );
            let aggregate = matches!(
                position_value,
                Value::Tuple(_) | Value::Enum { .. } | Value::Bytes(_) | Value::Str(_)
            );
            // A shape covering the position exactly is a
            // whole-value store of that position: the plain
            // store denominates the value by the position's
            // own type, while splicing the shape's flattened
            // bytes through the base's byte layout rebuilds
            // the position from its storage image and loses
            // the denomination of any field whose byte
            // layout is a bare scalar (a newtype payload
            // stored through a dereference -- the
            // `Capture::elem` store of an `assert!` capture
            // -- comes back as the bare integer). The splice
            // exists for a shape narrower than the position
            // it lands in, whose whole-value store would
            // replace more than the shape denotes.
            // The denoted position's own scalar denomination,
            // when the type walk names one: a store whose
            // shape is a different scalar kind is not the
            // position's whole-value store even at the same
            // width -- judged by the position's type, the
            // value is rejected or re-denominated instead of
            // landing as the pointee's bytes (Issue #501).
            // The exact-cover declines below therefore stand
            // only when the denomination agrees with the
            // shape (or names no scalar at all, the newtype
            // case the whole-value store denominates).
            let kind_mismatch = pos_ty
                .as_ref()
                .and_then(scalar_shape_of_ty)
                .is_some_and(|ps| ps != *shape)
                && matches!(
                    position_value,
                    Value::Int(_)
                        | Value::Uint(_)
                        | Value::Float(_)
                        | Value::Float128(_)
                        | Value::Bool(_)
                );
            if !kind_mismatch {
                if let Some(t) = &pos_ty {
                    if self
                        .ty_size(t)
                        .is_some_and(|s| s as usize == width)
                    {
                        return None;
                    }
                }
            }
            // The type evidence above ends where the walk's
            // type does — at a union field, whose tag names no
            // laid-out instance (union layouts are not recorded
            // in the field layout tables) — but the walk still
            // priced the position's size out of the same layout
            // rows the splice descends, and a shape covering
            // that size exactly is the same whole-value store:
            // splicing it rebuilds the position from its
            // storage image, so a union position takes the byte
            // form, which the payload-descent reads that a
            // `MaybeUninit` place's readers perform cannot
            // denominate (they carry no union table), where the
            // plain store keeps the value's own form.
            if !kind_mismatch && pos_size.is_some_and(|s| s == width) {
                return None;
            }
            // A shape wider than the denoted position, where
            // the position is an element of a sequence the
            // byte layout prices: the store's remaining bytes
            // land in the following elements, which the
            // splice below composes -- the whole-value store
            // would truncate the shape to the denoted element
            // (Issue #501).
            let spans = pos_size.is_some_and(|s| width > s)
                && matches!(
                    self.byte_layout_of_ty(&base_ty),
                    Some(ByteLayout::Seq(..))
                );
            if !wider_scalar && !aggregate && !kind_mismatch && !spans {
                return None;
            }
            off
        };
        let layout = self.byte_layout_of_ty(&base_ty)?;
        for k in 0..width {
            let byte = ((bits >> (8 * k)) & 0xff) as u8;
            match self.splice_storage_byte(&mut base, &layout, pos + k, byte)? {
                Ok(()) => {}
                Err(ByteVerdict::Padding(_)) => {}
                Err(ByteVerdict::Outside(p)) => {
                    // Past the base local's storage the write
                    // denotes the frame's stack past the local
                    // (see `record_past_end_byte`); a target
                    // that is not a frame place keeps the
                    // verdict.
                    if self
                        .record_past_end_byte(frames, target, &base_ty, p, byte)
                        .is_none()
                    {
                        return Some(Err(self.byte_view_error(
                            ByteVerdict::Outside(p),
                            &func,
                            &place_desc,
                            false,
                        )));
                    }
                }
                Err(verdict) => {
                    return Some(Err(self.byte_view_error(
                        verdict,
                        &func,
                        &place_desc,
                        false,
                    )))
                }
            }
        }
        let base = match nested_vec {
            Some((head, mut root_base, root_ty)) => {
                match assign_projected(
                    &mut root_base,
                    &head,
                    base,
                    &func,
                    &place_desc,
                    false,
                    Some(self.program()),
                    Some(root_ty),
                ) {
                    Ok(()) => root_base,
                    Err(_) => return None,
                }
            }
            None => base,
        };
        let base_target = match target {
            Resolved::Place {
                frame_pos, local, ..
            } => Resolved::Place {
                frame_pos: *frame_pos,
                local: *local,
                projection: Vec::new(),
            },
            Resolved::Static { name, .. } => Resolved::Static {
                name: name.clone(),
                projection: Vec::new(),
            },
            Resolved::Alloc { id, .. } => Resolved::Alloc {
                id: *id,
                projection: Vec::new(),
            },
            _ => return None,
        };
        let mut base = base;
        self.reform_enum_discriminant(&mut base, &base_ty);
        Some(self.write_resolved(frames, &base_target, base))
    }

    /// Read the byte a byte-displaced place/static target
    /// denotes, `extra` bytes past the displaced position (a
    /// sequence access's byte index; zero for a direct deref of
    /// a byte pointer, whose caller has established the access
    /// is one byte wide). `None` when the byte view does not
    /// judge the target (see the byte view above); the caller
    /// then keeps the existing path. A sequence access over a
    /// bare scalar target is the existing indexed byte view's
    /// own case (its storage is the widened slot's), so the
    /// view declines it there and judges scalars only for the
    /// direct deref, whose width is the declared type's.
    pub(crate) fn byte_view_read(
        &self,
        frames: &[Frame],
        target: &Resolved,
        extra: i128,
        seq: bool,
    ) -> Option<InterpResult<Value>> {
        // A value target holding an erased constant block: the
        // block's bytes are the storage itself, so a byte read
        // needs no layout -- the position is the projection's
        // byte displacement (a step that denominates in elements
        // of an unknown size is not priceable over raw bytes and
        // declines, as does a sequence access, whose caller owns
        // the element denomination). A byte the constant left
        // uninitialised reads as the indeterminate value, as a
        // padding byte does below.
        if !seq {
            if let Resolved::Value(base, projection) = target {
                if let Value::ErasedBlock { bytes, .. } = base {
                    let mut pos: i128 = extra;
                    let mut priceable = true;
                    for step in projection {
                        match step {
                            RefProj::ByteOffset(d) => pos += d,
                            RefProj::Index(0) | RefProj::View(_) => {}
                            _ => {
                                priceable = false;
                                break;
                            }
                        }
                    }
                    if priceable && pos >= 0 {
                        match bytes.get(usize::try_from(pos).unwrap_or(usize::MAX)) {
                            Some(Some(byte)) => {
                                return Some(Ok(Value::Uint(u128::from(*byte))));
                            }
                            Some(None) => return Some(Ok(Value::Uninit)),
                            None => {}
                        }
                    }
                }
            }
        }
        self.with_byte_view_base(
            frames,
            target,
            |projection, base, base_ty, func, place_desc| {
        // A base an element block's stored values alone
        // priced as a byte stream (no denomination record;
        // see `foreign_elem_block_birth`): the price is a
        // reading, not a record, so a position it places
        // outside the stream is not a verdict -- the storage
        // may be wider elements the reading cannot see --
        // and the read declines to the other paths instead
        // of erroring.
        let heuristic_byte_price = match target {
            Resolved::Alloc { id, .. } if self.is_elem_block(*id) => {
                self.elem_block_byte_view_ty(*id, base).is_none()
            }
            _ => false,
        };
        // A sequence access over a target that denotes the
        // sequence's base itself (no byte displacement and no
        // element step in its projection): the caller's index
        // already denominates in bytes from the base, which is
        // the position the byte view prices. (Element-stepped
        // targets keep the displaced-position rule below:
        // their index denominates in the sequence's elements,
        // which `seq_element_target` composes.)
        if seq
            && !projection
                .iter()
                .any(|s| matches!(s, RefProj::ByteOffset(_) | RefProj::Index(_)))
        {
            let layout = self.byte_layout_of_ty(base_ty)?;
            if matches!(layout, ByteLayout::Scalar(_)) {
                return None;
            }
            if extra < 0 {
                return Some(Err(InterpError::UnsupportedProjection {
                    kind: format!(
                        "read through a pointer displaced {extra} bytes from a value boundary [R3716]"
                    ),
                }));
            }
            let pos = usize::try_from(extra).ok()?;
            return match self.storage_byte(base, &layout, pos)? {
                Ok(StorageByte::Byte(byte)) => {
                    Some(Ok(Value::Uint(u128::from(byte))))
                }
                Ok(StorageByte::Padding) => Some(Ok(Value::Uninit)),
                Err(verdict) => {
                    if heuristic_byte_price
                        && matches!(verdict, ByteVerdict::Outside(_))
                    {
                        return None;
                    }
                    Some(Err(self.byte_view_error(verdict, func, place_desc, true)))
                }
            };
        }
        let pos = match self.byte_view_position(base_ty, projection, extra)? {
            Ok(p) => p,
            Err(neg) => {
                return Some(Err(InterpError::UnsupportedProjection {
                    kind: format!(
                        "read through a pointer displaced {neg} bytes from a value boundary [R3741]"
                    ),
                }))
            }
        };
        let layout = self.byte_layout_of_ty(base_ty)?;
        if seq && matches!(layout, ByteLayout::Scalar(_)) {
            return None;
        }
        match self.storage_byte(base, &layout, pos)? {
            Ok(StorageByte::Byte(byte)) => {
                Some(Ok(Value::Uint(u128::from(byte))))
            }
            // A padding byte has no definite value: the read
            // yields the model's indeterminate value, which a
            // later use judges like any uninitialised read.
            Ok(StorageByte::Padding) => Some(Ok(Value::Uninit)),
            Err(ByteVerdict::Outside(p)) => {
                // A position past a frame local's storage is
                // the frame's stack past the local (see
                // `record_past_end_byte`): a byte a write left
                // there answers, and a position no write
                // reached is the indeterminate byte of the
                // stack there, as a padding byte is above.
                // Any other target keeps the verdict.
                match self.past_end_byte(frames, target, base_ty, p) {
                    Some(Some(byte)) => {
                        Some(Ok(Value::Uint(u128::from(byte))))
                    }
                    Some(None) => Some(Ok(Value::Uninit)),
                    None => {
                        if heuristic_byte_price {
                            return None;
                        }
                        Some(Err(self.byte_view_error(
                            ByteVerdict::Outside(p),
                            func,
                            place_desc,
                            true,
                        )))
                    }
                }
            }
            Err(verdict) => {
                Some(Err(self.byte_view_error(verdict, func, place_desc, true)))
            }
        }
            },
        )
    }

    /// A whole-value store of an aggregate (array) value
    /// through a byte-displaced target (see
    /// [`Self::byte_view_shaped_store`] for the scalar form):
    /// the value's byte image is spliced into a clone of the
    /// base value through the byte view at the displaced
    /// position, and the composed base is written back whole.
    /// This is the store a transmuted reference performs when
    /// it denotes an array at a byte offset inside differently
    /// typed storage (a `[u8; 32]` written one byte into a
    /// `[u64; 8]`): the position crosses the base storage's
    /// element boundaries, so no structural projection can
    /// denote it, but every byte of it is judged by the byte
    /// view. `None` when the target is not a displaced position
    /// this view judges, the value has no complete byte image,
    /// or a byte cannot be spliced: the caller then keeps the
    /// existing path and its verdicts.
    pub(crate) fn byte_view_displaced_store(
        &self,
        frames: &mut Vec<Frame>,
        target: &Resolved,
        value: &Value,
        place_ty: &Ty,
    ) -> Option<InterpResult<()>> {
        let r = self.byte_view_displaced_store_inner(frames, target, value, place_ty);

        r
    }

    fn byte_view_displaced_store_inner(
        &self,
        frames: &mut Vec<Frame>,
        target: &Resolved,
        value: &Value,
        place_ty: &Ty,
    ) -> Option<InterpResult<()>> {
        let _retention = RetentionGuard::arm();
        let size = usize::try_from(self.ty_size(place_ty)?).ok()?;
        if size == 0 {
            return None;
        }
        let (projection, mut base, base_ty, func, place_desc) =
            self.byte_view_base(frames, target)?;
        if !projection
            .iter()
            .any(|s| matches!(s, RefProj::ByteOffset(_)))
        {
            return None;
        }
        let pos = match self.byte_view_position(&base_ty, &projection, 0)? {
            Ok(p) => p,
            Err(neg) => {
                return Some(Err(InterpError::UnsupportedProjection {
                    kind: format!(
                        "write through a pointer displaced {neg} bytes from a value boundary [W3832]"
                    ),
                }))
            }
        };
        // A chunk value the storage never determined -- the
        // uninitialised union form a dead field's chunk read
        // answers -- extracts as the all-indeterminate image:
        // the splice below skips indeterminate bytes, so the
        // store writes no definite byte, exactly what
        // exchanging dead storage means. A partly determined
        // value whose extraction declines stays a decline.
        let bytes = match self.written_value_bytes(value, place_ty, size) {
            Some(bytes) => bytes,
            None if super::alloc::value_wholly_uninit(value) => {
                vec![None; size]
            }
            None => return None,
        };
        let layout = self.byte_layout_of_ty(&base_ty)?;
        for (i, b) in bytes.iter().enumerate() {
            let Some(b) = b else { continue };
            match self.splice_storage_byte(&mut base, &layout, pos + i, *b)? {
                Ok(()) => {}
                Err(ByteVerdict::Padding(_)) => {}
                Err(ByteVerdict::Outside(p)) => {
                    // As in the shaped store: past a frame
                    // local's storage the write denotes the
                    // frame's stack past the local (see
                    // `record_past_end_byte`); any other
                    // target keeps the verdict.
                    if self
                        .record_past_end_byte(frames, target, &base_ty, p, *b)
                        .is_none()
                    {
                        return Some(Err(self.byte_view_error(
                            ByteVerdict::Outside(p),
                            &func,
                            &place_desc,
                            false,
                        )));
                    }
                }
                Err(verdict) => {
                    return Some(Err(self.byte_view_error(
                        verdict,
                        &func,
                        &place_desc,
                        false,
                    )))
                }
            }
        }
        let base_target = match target {
            Resolved::Place {
                frame_pos, local, ..
            } => Resolved::Place {
                frame_pos: *frame_pos,
                local: *local,
                projection: Vec::new(),
            },
            Resolved::Static { name, .. } => Resolved::Static {
                name: name.clone(),
                projection: Vec::new(),
            },
            Resolved::Alloc { id, .. } => Resolved::Alloc {
                id: *id,
                projection: Vec::new(),
            },
            _ => return None,
        };
        self.reform_enum_discriminant(&mut base, &base_ty);
        Some(self.write_resolved(frames, &base_target, base))
    }

    /// A single-byte store whose target position is a
    /// union (a byte pointer cast from a union pointer,
    /// stored through with no displacement): the byte is
    /// one byte of the union's storage, not a replacement
    /// for the union value — storing it as the position's
    /// whole value drops the storage's other bytes, which
    /// a later read of the held payload then misses. The
    /// byte splices into the base value's storage image at
    /// the position, through the same byte view the
    /// displaced store uses. `None` when the store is not
    /// a single byte, the target is displaced or viewed
    /// (those stores have their own paths), the position's
    /// declared type is not a union wider than the byte,
    /// or the byte view cannot judge the position.
    pub(crate) fn union_byte_base_write(
        &self,
        frames: &mut Vec<Frame>,
        target: &Resolved,
        value: &Value,
    ) -> Option<InterpResult<()>> {
        let byte = value_as_storage_byte(value)?;
        let (projection, mut base, base_ty, func, place_desc) =
            self.byte_view_base(frames, target)?;
        if projection.iter().any(|s| {
            matches!(
                s,
                RefProj::ByteOffset(_)
                    | RefProj::View(_)
                    | RefProj::Index(_)
                    | RefProj::Subslice { .. }
                    | RefProj::VecLen
                    | RefProj::UnionField { .. }
            )
        }) {
            return None;
        }
        // The store belongs to a union's storage when
        // some position on the descent from the birth root
        // is declared as a union wider than the byte: the
        // steps below it price inside the union's storage
        // (a `MaybeUninit<T>` byte pointer denominates the
        // store at the wrapped value inside the union's
        // field, one field step below the union itself).
        let mut cur = base_ty.clone();
        let mut variant = 0usize;
        let mut positions: Vec<Ty> = vec![cur.clone()];
        for step in projection.iter() {
            match step {
                RefProj::Field(i) => {
                    let Ty::Adt(name) = &cur else {
                        return None;
                    };
                    // A field whose recorded type is absent
                    // (its type mentions a generic parameter
                    // at its head) steps by its field tag
                    // instead: the tag names the field's
                    // instance type, which is all the
                    // container identification below asks
                    // for.
                    cur = match self.instance_field_ty(name, &cur, variant, *i)
                    {
                        Some(ty) => ty,
                        None => {
                            let tag =
                                self.adt_field_tag(name, variant, *i)?;
                            Ty::Adt(tag.trim().to_string())
                        }
                    };
                    variant = 0;
                    positions.push(cur.clone());
                }
                RefProj::Downcast(v) => variant = *v as usize,
                _ => return None,
            }
        }
        // The first position on the descent declared as a
        // union wider than the byte: the store's position
        // is inside that union's storage. The steps below
        // the union are the pointer resolution's descent
        // through the held field's transparent wrappers
        // (a `ManuallyDrop` around the payload), each of
        // which sits at offset zero like the union's own
        // fields; any other step below the union is a
        // position this offer does not price.
        let mut union_at: Option<usize> = None;
        for (i, ty) in positions.iter().enumerate() {
            if let Ty::Adt(name) = ty {
                if self.adt_is_union(name) {
                    if let Some((union_size, _)) =
                        self.program().adt_layouts.get(name)
                    {
                        if *union_size > 1 {
                            union_at = Some(i);
                            break;
                        }
                    }
                }
            }
        }
        let union_at = union_at?;
        if !projection[union_at..]
            .iter()
            .all(|s| matches!(s, RefProj::Field(0)))
        {
            return None;
        }
        let (pos, ..) =
            self.projection_storage_offset(&base_ty, &projection[..union_at])?;
        let pos = usize::try_from(pos).ok()?;
        let layout = self.byte_layout_of_ty(&base_ty)?;
        match self.splice_storage_byte(&mut base, &layout, pos, byte)? {
            Ok(()) => {}
            Err(ByteVerdict::Padding(_)) => {}
            Err(verdict) => {
                return Some(Err(self.byte_view_error(
                    verdict,
                    &func,
                    &place_desc,
                    false,
                )))
            }
        }
        let base_target = match target {
            Resolved::Place {
                frame_pos, local, ..
            } => Resolved::Place {
                frame_pos: *frame_pos,
                local: *local,
                projection: Vec::new(),
            },
            Resolved::Static { name, .. } => Resolved::Static {
                name: name.clone(),
                projection: Vec::new(),
            },
            Resolved::Alloc { id, .. } => Resolved::Alloc {
                id: *id,
                projection: Vec::new(),
            },
            _ => return None,
        };
        self.reform_enum_discriminant(&mut base, &base_ty);
        Some(self.write_resolved(frames, &base_target, base))
    }

    /// The load side of [`Self::byte_view_displaced_store`]:
    /// the bytes at the displaced position are read through
    /// the byte view of the base value's storage and composed
    /// into a value of the place's declared type. `None` under
    /// the same conditions as the store; a judged
    /// uninitialised byte in the span is the load's error, as
    /// on the foreign path.
    /// The byte-stream price of an element block no
    /// denomination record prices (see
    /// `foreign_elem_block_birth`), packaged as the base a
    /// composition walk consumes. Only the composition
    /// consumers use it — the displaced and shaped loads,
    /// whose spans are checked against the priced storage
    /// byte by byte as they compose — never the single-byte
    /// read/write verdicts, for which a reading of the
    /// stored values is not a denomination: a wider element
    /// stored with a small value is indistinguishable from
    /// a byte, and pricing it as one corrupts the element
    /// paths' storage.
    fn byte_rule_base(
        &self,
        frames: &[Frame],
        target: &Resolved,
    ) -> Option<(Vec<RefProj>, Value, Ty, String, String)> {
        let Resolved::Alloc { id, projection } = target else {
            return None;
        };
        if !self.is_elem_block(*id) {
            return None;
        }
        let base = self.alloc_value(*id)?;
        let base_ty = self.foreign_elem_block_birth(*id, &base)?;
        let func = frames
            .last()
            .map(|f| f.func.clone())
            .unwrap_or_else(|| "<allocation>".to_string());
        Some((
            projection.clone(),
            base,
            base_ty,
            func,
            format!("allocation #{id}"),
        ))
    }

    pub(crate) fn byte_view_displaced_load(
        &self,
        frames: &[Frame],
        target: &Resolved,
        place_ty: &Ty,
    ) -> Option<InterpResult<Value>> {
        let size = usize::try_from(self.ty_size(place_ty)?).ok()?;
        if size == 0 {
            return None;
        }
        let (projection, base, base_ty, func, place_desc) =
            match self.byte_view_base(frames, target) {
                Some(base) => base,
                None => self.byte_rule_base(frames, target)?,
            };
        if !projection
            .iter()
            .any(|s| matches!(s, RefProj::ByteOffset(_)))
        {
            return None;
        }
        self.byte_view_compose_load(
            frames,
            target,
            &projection,
            &base,
            &base_ty,
            func,
            place_desc,
            place_ty,
        )
    }

    /// An array-typed read at an indexed position over a
    /// byte-denominated base (a string or byte string
    /// held as a value, or an element block a byte-array
    /// birth denominates): the position steps denominate in
    /// the base's bytes -- an index step over a byte
    /// sequence is the position a byte pointer displaced
    /// into the storage denotes, and byte displacements
    /// sum with it -- so the array the place's type names
    /// is the consecutive elements starting at that byte,
    /// not the one byte the ordinary projection answers
    /// there (the byte at the position is the answer for a
    /// byte-typed place, and the projection cannot tell
    /// the two apart; the place's declared type can, see
    /// `read_place`). `None` when the target is not of
    /// this form, when a step is not a byte position, or
    /// when the span the array denotes leaves the base's
    /// storage.
    pub(crate) fn byte_view_indexed_array_load(
        &self,
        target: &Resolved,
        place_ty: &Ty,
    ) -> Option<InterpResult<Value>> {
        let projection: &[RefProj] = match target {
            Resolved::Value(_, projection) => projection,
            Resolved::Alloc { projection, .. } => projection,
            _ => return None,
        };
        // The position the steps denote in the base's bytes:
        // byte displacements and index steps sum, and
        // one-field wrapper steps are transparent wherever
        // they appear in the chain -- the spelling a pointer
        // into the storage carries when it was formed
        // through the wrappers around the sequence (an
        // `OsStr` slice's target descends through the
        // wrapper chain, is displaced, and is wrapped again,
        // interleaving the field steps with the position
        // steps) -- the wrapper's only field starting where
        // the wrapped value starts. The base is a flat byte
        // sequence, so its steps carry no other field
        // descent for the reading to price; any other step
        // declines.
        let mut pos: i128 = 0;
        for step in projection {
            match step {
                RefProj::ByteOffset(d) => pos += d,
                RefProj::Index(k) => pos += *k as i128,
                RefProj::Field(0) => {}
                _ => return None,
            }
        }
        let size = usize::try_from(self.ty_size(place_ty)?).ok()?;
        if size == 0 {
            return None;
        }
        let start = usize::try_from(pos).ok()?;
        let span: Vec<Option<u8>> = match target {
            Resolved::Value(base, _) => {
                let bytes: &[u8] = match base {
                    Value::Str(text) => text.as_bytes(),
                    Value::Bytes(b) => b,
                    _ => return None,
                };
                bytes
                    .get(start..start + size)?
                    .iter()
                    .map(|b| Some(*b))
                    .collect()
            }
            // The same judgement over an element block a
            // byte-array birth denominates (see
            // `foreign_elem_block_birth`): the block's storage
            // is the byte sequence, so an index step over it
            // is the byte position a pointer displaced into
            // the allocation denotes, exactly as over a value
            // base -- a bulk-copied buffer's bytes live in
            // such a block, and a word-width array load over
            // the file name a path operation sliced out of it
            // (the `[u8; 2]` load of the `== b".." guards)
            // met only the ordinary projection there, which
            // answers the one byte at the position. The span
            // is read through the birth's own layout, so a
            // position the layout does not judge, or a byte
            // that is not a definite byte of the storage,
            // declines the load to the ordinary path; bytes
            // outside the span are never judged, so the
            // unwritten tail of a `with_capacity` buffer's
            // slack is no obstacle.
            Resolved::Alloc { id, .. } if self.is_elem_block(*id) => {
                let Some(base) = self.alloc_value(*id) else {
                    // The block's storage never took a value
                    // form: its bytes live in guest memory (a
                    // bulk copy filled a raw allocation -- the
                    // `with_capacity` buffer an
                    // `extend_from_slice_unchecked` built).
                    // The denomination is the recorded one:
                    // an access denominated the block's
                    // elements as single bytes, and the
                    // allocator's recorded layout bounds the
                    // span. The bytes are the guest store's
                    // own, read at the block's address; an
                    // unwritten byte of the span composes as
                    // the indeterminate byte it is.
                    if self.elem_block_width(*id) != Some(1) {
                        return None;
                    }
                    let (extent, _) = self.alloc_layout(*id)?;
                    if start.checked_add(size)?
                        > usize::try_from(extent).ok()?
                    {
                        return None;
                    }
                    let addr = self.alloc_address(*id)?;
                    let bytes = match self.memory.borrow().read_bytes_maybe(
                        addr + start as u64,
                        size as u64,
                    ) {
                        Ok(bytes) => bytes,
                        Err(_) => return None,
                    };
                    return self
                        .construct_from_bytes(place_ty, &bytes)
                        .map(Ok);
                };
                let birth = self.foreign_elem_block_birth(*id, &base)?;
                let Ty::Array(elem, count) = &birth else {
                    return None;
                };
                if !matches!(
                    &**elem,
                    Ty::Uint(UintTy::U8) | Ty::Int(IntTy::I8)
                ) {
                    return None;
                }
                if start.checked_add(size)? > usize::try_from(*count).ok()? {
                    return None;
                }
                let layout = self.byte_layout_of_ty(&birth)?;
                let mut span = Vec::new();
                for at in start..start + size {
                    match self.storage_byte(&base, &layout, at) {
                        Some(Ok(StorageByte::Byte(b))) => {
                            span.push(Some(b))
                        }
                        _ => return None,
                    }
                }
                span
            }
            _ => return None,
        };
        self.construct_from_bytes(place_ty, &span).map(Ok)
    }

    /// Compose a load of `place_ty` from the byte view of
    /// a priced base storage at the position `projection`
    /// denotes in it (the shared tail of the displaced and
    /// scalar loads): the position walk prices the steps
    /// against the base's layout, each byte of the load's
    /// width is read from the base's storage, and the
    /// composed bytes are constructed through the place
    /// type. `None` when the view cannot judge a byte.
    #[allow(clippy::too_many_arguments)]
    fn byte_view_compose_load(
        &self,
        frames: &[Frame],
        target: &Resolved,
        projection: &[RefProj],
        base: &Value,
        base_ty: &Ty,
        func: String,
        place_desc: String,
        place_ty: &Ty,
    ) -> Option<InterpResult<Value>> {
        let size = usize::try_from(self.ty_size(place_ty)?).ok()?;
        if size == 0 {
            return None;
        }
        let pos = match self.byte_view_position(base_ty, projection, 0)? {
            Ok(p) => p,
            Err(neg) => {
                return Some(Err(InterpError::UnsupportedProjection {
                    kind: format!(
                        "read through a pointer displaced {neg} bytes from a value boundary [R4296]"
                    ),
                }))
            }
        };
        let layout = self.byte_layout_of_ty(base_ty)?;
        let mut bytes = Vec::with_capacity(size);
        for i in 0..size {
            let foreign = match self.foreign_byte(base, &layout, pos + i) {
                Some(f) => f,
                None => {
                    // The byte view cannot judge the position:
                    // past a frame local's storage it is the
                    // frame's stack past the local (see
                    // `record_past_end_byte`) -- a byte a
                    // write left there answers, and a position
                    // no write reached is undetermined, as a
                    // padding byte is. Any other target keeps
                    // the decline.
                    match self.past_end_byte(frames, target, base_ty, pos + i) {
                        Some(Some(b)) => {
                            bytes.push(Some(b));
                            continue;
                        }
                        Some(None) => {
                            bytes.push(None);
                            continue;
                        }
                        None => return None,
                    }
                }
            };
            match foreign {
                ForeignByte::Byte(b) => bytes.push(Some(b)),
                ForeignByte::Padding => bytes.push(None),
                ForeignByte::Uninit => {
                    return Some(Err(InterpError::UninitializedRead {
                        func,
                        place: place_desc.clone(),
                    }))
                }
            }
        }
        self.construct_from_bytes(place_ty, &bytes).map(Ok)
    }

    /// Write `value` (a byte value) through a byte-displaced
    /// place/static target, `extra` bytes past the displaced
    /// position (see [`Self::byte_view_read`] for the contract).
    pub(crate) fn byte_view_write(
        &self,
        frames: &mut Vec<Frame>,
        target: &Resolved,
        extra: i128,
        value: &Value,
        seq: bool,
    ) -> Option<InterpResult<()>> {
        let byte = value_as_storage_byte(value)?;
        let (projection, base_ty, func, place_desc) = match target {
            Resolved::Place {
                frame_pos,
                local,
                projection,
            } => {
                let frame = frames.get(*frame_pos)?;
                let body = self.program().functions.get(&frame.func)?;
                let base_ty = body.local_tys.get(*local)?.clone();
                (
                    projection,
                    base_ty,
                    frame.func.clone(),
                    describe_resolved(*local, projection),
                )
            }
            Resolved::Static { name, projection } => {
                let base_ty = self.program().static_tys.get(name)?.clone();
                (
                    projection,
                    base_ty,
                    "<static>".to_string(),
                    format!("static {name}"),
                )
            }
            Resolved::Alloc { id, projection } => {
                if self.is_elem_block(*id) {
                    return None;
                }
                let base_ty = self.alloc_ty(*id)?;
                (
                    projection,
                    base_ty,
                    "<allocation>".to_string(),
                    format!("allocation #{id}"),
                )
            }
            _ => return None,
        };
        let pos = match self.byte_view_position(&base_ty, projection, extra)? {
            Ok(p) => p,
            Err(neg) => {
                return Some(Err(InterpError::UnsupportedProjection {
                    kind: format!(
                        "write through a pointer displaced {neg} bytes from a value boundary [W4398]"
                    ),
                }))
            }
        };
        let layout = self.byte_layout_of_ty(&base_ty)?;
        if seq && matches!(layout, ByteLayout::Scalar(_)) {
            return None;
        }
        let verdict = match target {
            Resolved::Place {
                frame_pos, local, ..
            } => {
                let frame = frames.get(*frame_pos)?;
                let mut root = self.load_local(frame, *local).ok()?;
                let verdict = self.splice_storage_byte(&mut root, &layout, pos, byte)?;
                // The splice's own mutations of the root are
                // the write; a byte the verdict places outside
                // the root's storage is not (it lands in the
                // frame's stack bytes through the past-end
                // path below).
                if !matches!(verdict, Err(ByteVerdict::Outside(_))) {
                    self.store_local(frames, frame, *local, root).ok()?;
                }
                verdict
            }
            Resolved::Static { name, .. } => {
                if self.static_is_handle_held(name) {
                    let mut store = self.static_handles.borrow_mut();
                    let slot = store.get_mut(name)?;
                    self.splice_storage_byte(slot, &layout, pos, byte)?
                } else {
                    let mut root = self.static_value(name).ok()?;
                    let verdict =
                        self.splice_storage_byte(&mut root, &layout, pos, byte)?;
                    self.store_static_value(name, root);
                    verdict
                }
            }
            Resolved::Alloc { id, .. } => {
                let mut root = self.alloc_value(*id)?;
                let verdict =
                    self.splice_storage_byte(&mut root, &layout, pos, byte)?;
                self.store_alloc_value(frames, *id, root);
                verdict
            }
            _ => return None,
        };
        Some(match verdict {
            Ok(()) => Ok(()),
            // A byte written into padding is discarded: padding
            // holds no value (the read side symmetrically
            // yields the indeterminate value for it), and
            // byte-wise copies over an aggregate write its
            // padding bytes along with its fields.
            Err(ByteVerdict::Padding(_)) => Ok(()),
            // Past a frame local's storage the byte denotes
            // the frame's stack past the local (see
            // `record_past_end_byte`); any other target keeps
            // the verdict.
            Err(ByteVerdict::Outside(p)) => {
                match self.record_past_end_byte(frames, target, &base_ty, p, byte) {
                    Some(()) => Ok(()),
                    None => Err(self.byte_view_error(
                        ByteVerdict::Outside(p),
                        &func,
                        &place_desc,
                        false,
                    )),
                }
            }
            Err(verdict) => Err(self.byte_view_error(verdict, &func, &place_desc, false)),
        })
    }

    /// The declared type of the value a place denotes, walked
    /// over the place's own projection (the type a direct deref
    /// of the place reads or writes). `None` when a step's type
    /// is not determined by the local's declared type alone (a
    /// field of an ADT, a deref of an ADT-typed local such as a
    /// `Box`).
    pub(crate) fn place_result_ty(&self, body: &Body, place: &Place) -> Option<Ty> {
        let mut ty = body.local_ty(place.local)?.clone();
        // The variant the walk is inside: field steps on an ADT
        // read the field type of the variant a preceding downcast
        // selected (0 when none did -- a struct's only variant,
        // or a field step the MIR spells without one).
        let mut variant = 0usize;
        for elem in &place.projection {
            ty = projection_step_ty(&ty, elem)?;
        }
        Some(ty)
    }

    /// The declared type of the value at the root of the target
    /// a place resolves to: the place walk's type after its last
    /// `Deref` step (the pointee type the resolved target's own
    /// projection starts from), or the local's declared type
    /// when the place never dereferences. Projected-assignment
    /// navigation walks this type alongside the resolved
    /// projection so its wrapper judgments can consult the
    /// declared types (see `wrapper_descent_sanctioned`).
    pub(crate) fn resolved_root_ty(&self, body: &Body, place: &Place) -> Option<Ty> {
        let mut ty = body.local_ty(place.local)?.clone();
        let mut root = ty.clone();
        let mut variant = 0usize;
        for elem in &place.projection {
            match (elem, &ty) {
                (ProjectionElem::Deref, Ty::Ref(inner)) => {
                    ty = (**inner).clone();
                    root = ty.clone();
                    variant = 0;
                }
                (ProjectionElem::Field(i), Ty::Tuple(ts)) => {
                    ty = ts.get(*i)?.clone();
                }
                (ProjectionElem::Field(i), Ty::Adt(_)) => {
                    ty = self.adt_field_ty(&ty, variant, *i)?;
                }
                (ProjectionElem::Index(_), Ty::Array(elem, _))
                | (ProjectionElem::Index(_), Ty::Slice(elem))
                | (ProjectionElem::ConstantIndex { .. }, Ty::Array(elem, _))
                | (ProjectionElem::ConstantIndex { .. }, Ty::Slice(elem)) => {
                    ty = (**elem).clone();
                }
                (ProjectionElem::Downcast(v), _) => {
                    variant = *v as usize;
                }
                (ProjectionElem::Subslice { .. }, Ty::Array(elem, _)) => {
                    ty = Ty::Array(elem.clone(), 0);
                }
                (ProjectionElem::Subslice { .. }, Ty::Slice(elem)) => {
                    ty = Ty::Slice(elem.clone());
                }
                _ => return None,
            }
        }
        Some(root)
    }

    /// Whether the byte view judges byte positions over the
    /// position `projection` denotes in a place/static target:
    /// the position's declared type is an ADT instance with a
    /// recorded field layout and the value there is the ADT
    /// aggregate. Over such a position a byte displacement
    /// denotes a storage byte, never an element index into the
    /// field vector, so `offset_projection` must not absorb it
    /// into one: an ADT's fields are not its elements, and a
    /// byte offset reinterpreted as a field index names a
    /// different field than the byte's (a byte-2 read over a
    /// three-field struct returned the third field's first
    /// byte). Positions the view cannot judge — a tuple field's
    /// interior, an ADT with no recorded layout, a value that
    /// is not the aggregate — keep the absorption unchanged.
    pub(crate) fn byte_view_covers(
        &self,
        frames: &[Frame],
        place: Option<(u64, usize)>,
        static_name: Option<&str>,
        projection: &[RefProj],
        base: Option<&Value>,
    ) -> bool {
        let base_ty = match (static_name, place) {
            (Some(name), _) => self.program().static_tys.get(name).cloned(),
            (None, Some((frame_id, local))) => {
                let pos = self.frame_pos(frames, frame_id).ok();
                pos.and_then(|pos| {
                    let frame = frames.get(pos)?;
                    let body = self.program().functions.get(&frame.func)?;
                    body.local_tys.get(local).cloned()
                })
            }
            (None, None) => None,
        };
        let Some(base_ty) = base_ty else { return false };
        let Some((_, Some(Ty::Adt(name)), _)) =
            self.projection_storage_offset(&base_ty, projection)
        else {
            return false;
        };
        // The recorded field layout lives under the
        // rendered instance name (see `adt_instance_key`).
        let key = self.adt_instance_key(&name).unwrap_or(name);
        if !self.program().adt_field_layouts.contains_key(&key) {
            return false;
        }
        let Some(base) = base else { return false };
        matches!(
            project_value(base.clone(), projection, "<offset>", "pointer target"),
            Ok(Value::Enum { .. })
        )
    }

    /// The integer a sequence target denotes as a whole, when a
    /// bulk-memory operation's pointer names a scalar place: the
    /// address of an integer local cast to a byte pointer (the
    /// shape `ptr::copy_nonoverlapping` into a `u32` in
    /// `core::hash::sip`'s integer loads takes) makes the
    /// operation's sequence the scalar's own bytes, which the
    /// indexed access cannot express. A target ending in an index
    /// step denotes one element of an aggregate instead and keeps
    /// the element treatment, as does any non-integer value.
    pub(crate) fn seq_scalar(
        &self,
        frames: &[Frame],
        target: &Resolved,
    ) -> InterpResult<Option<Value>> {
        let projection = match target {
            Resolved::Place { projection, .. }
            | Resolved::Static { projection, .. }
            | Resolved::Alloc { projection, .. }
            | Resolved::Value(_, projection) => projection,
        };
        if matches!(projection.last(), Some(RefProj::Index(_))) {
            return Ok(None);
        }
        // A byte-displaced target denotes a byte inside the
        // scalar's storage, not the scalar as a whole: the
        // indexed byte view (read / write _resolved_at) owns
        // those reads, and the whole-value read of a displaced
        // position is an unsupported projection, not a scalar.
        if projection
            .iter()
            .any(|s| matches!(s, RefProj::ByteOffset(d) if *d != 0))
        {
            return Ok(None);
        }
        match self.read_resolved(frames, target) {
            Ok(v @ (Value::Int(_) | Value::Uint(_))) => Ok(Some(v)),
            Ok(_) => Ok(None),
            Err(InterpError::UninitializedRead { .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Whether `target` denotes a scalar value whose declared
    /// type is a scalar of width `width`: the target's storage
    /// is then exactly one element of that width (the shape
    /// `slice::from_ref` / `slice::from_mut` over a scalar
    /// place forms — the fat pointer's base is the scalar's own
    /// place). The target must denote the storage itself (an
    /// empty projection): a target ending at an element
    /// position, or displaced into the storage, denotes a part
    /// of some other value, which the sibling and byte readings
    /// judge instead.
    pub(crate) fn target_is_scalar_storage(
        &self,
        frames: &[Frame],
        target: &Resolved,
        width: usize,
    ) -> bool {
        let Some((projection, root_ty)) = self.with_byte_view_base(
            frames,
            target,
            |projection, _, base_ty, _, _| {
                Some((projection.clone(), base_ty.clone()))
            },
        )
        else {
            return false;
        };
        if !projection_denotes_root(&projection) {
            return false;
        }
        let root_width = match self.byte_layout_of_ty(&root_ty) {
            Some(ByteLayout::Scalar(kind)) => kind.width(),
            _ => return false,
        };
        if root_width != width {
            return false;
        }
        matches!(
            self.read_resolved(frames, target),
            Ok(v) if scalar_storage_len(&v).is_some()
        )
    }

    /// The first `count` bytes of the scalar storage
    /// `target` denotes, read under the storage's declared
    /// layout (see `storage_byte`): a float storage yields
    /// its own width's bytes, not the widened model's. `None`
    /// when the target does not denote the storage itself (an
    /// empty projection) as a scalar with a known layout, or
    /// a byte position holds no definite storage byte.
    pub(crate) fn scalar_storage_layout_bytes(
        &self,
        frames: &[Frame],
        target: &Resolved,
        count: usize,
    ) -> Option<Vec<u8>> {
        let (projection, root_ty) = self.with_byte_view_base(
            frames,
            target,
            |projection, _, base_ty, _, _| {
                Some((projection.clone(), base_ty.clone()))
            },
        )?;
        if !projection_denotes_root(&projection) {
            return None;
        }
        let layout = self.byte_layout_of_ty(&root_ty)?;
        if !matches!(layout, ByteLayout::Scalar(_)) {
            return None;
        }
        let scalar = self.read_resolved(frames, target).ok()?;
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            match self.storage_byte(&scalar, &layout, i) {
                Some(Ok(StorageByte::Byte(b))) => out.push(b),
                _ => return None,
            }
        }
        Some(out)
    }

    /// Whether the position `target` resolves to is the root
    /// of a scalar storage viewed through a byte-width element
    /// of a different scalar kind (a `&[u8]` over a `bool`):
    /// the position denotes the storage's byte, not the
    /// scalar. Only a positively identified mismatch answers
    /// true; an element type that is not a byte-width scalar,
    /// or a root kind that cannot be determined, answers
    /// false.
    pub(crate) fn scalar_storage_is_byte_view(
        &self,
        frames: &[Frame],
        target: &Resolved,
        elem_ty: Option<&Ty>,
    ) -> bool {
        let Some(elem_ty) = elem_ty else {
            return false;
        };
        let elem_kind = match self.byte_layout_of_ty(elem_ty) {
            Some(ByteLayout::Scalar(kind)) if kind.width() == 1 => kind,
            _ => return false,
        };
        let Some((projection, root_ty)) = self.with_byte_view_base(
            frames,
            target,
            |projection, _, base_ty, _, _| {
                Some((projection.clone(), base_ty.clone()))
            },
        )
        else {
            return false;
        };
        if !projection_denotes_root(&projection) {
            return false;
        }
        match self.byte_layout_of_ty(&root_ty) {
            Some(ByteLayout::Scalar(root_kind)) => root_kind != elem_kind,
            _ => false,
        }
    }

    /// Whether the position a fat dereference left in `target`
    /// is the storage of a scalar-backed slice whose element
    /// type is `elem_ty`: the element is then the scalar the
    /// target denotes itself (see
    /// [`Self::target_is_scalar_storage`]). A byte-width
    /// element of a different scalar kind never denotes the
    /// storage: a byte view of a boolean's storage (a `&[u8]`
    /// over a `bool`) denotes the storage's byte, not the
    /// boolean, and the byte projection owns those reads. (A
    /// wider element of a different kind but the storage's
    /// width still denotes the storage: a typed read of the
    /// position reinterprets the storage's bytes, while the
    /// byte projection reads only one byte of it.) An element
    /// type with no scalar layout (an ADT, a reference, ...)
    /// never denotes the storage.
    /// Whether the position a fat dereference left in
    /// `target` is an ADT element itself while the slice's
    /// element type is that ADT: the position the
    /// `slice::from_ref` / `slice::from_mut` formation leaves,
    /// whose base denotes the one element the slice holds --
    /// the element step over it does not move the position,
    /// exactly as for a scalar-backed slice's element (see
    /// [`Self::fat_denotes_scalar_element`]). The judgement is
    /// the value's shape against the element type's recorded
    /// shape (see `value_matches_adt_shape`), gated on the
    /// fat length: a base denoting an element of a longer
    /// sequence denotes a position in that sequence, whose
    /// following elements are the element's siblings, not the
    /// element alone. A vector value in any of its forms is a
    /// storage aggregate, never the element, and a shape the
    /// tables do not record judges no element.
    pub(crate) fn fat_denotes_adt_element(
        &self,
        frames: &[Frame],
        target: &Resolved,
        fat_len: u128,
        elem_ty: Option<&Ty>,
    ) -> bool {
        if fat_len != 1 {
            return false;
        }
        let Some(elem_ty) = elem_ty else {
            return false;
        };
        if !matches!(elem_ty, Ty::Adt(_)) || is_vec_adt_ty(elem_ty) {
            return false;
        }
        match self.read_resolved_peek(frames, target) {
            Ok(value) => {
                matches!(&*value, Value::Enum { .. })
                    && crate::builtins::vec_real_aggregate_parts(&value).is_none()
                    && value_matches_adt_shape(self.program(), &value, elem_ty, 0)
            }
            Err(_) => false,
        }
    }

    pub(crate) fn fat_denotes_scalar_element(
        &self,
        frames: &[Frame],
        target: &Resolved,
        elem_ty: Option<&Ty>,
    ) -> bool {
        let Some(elem_ty) = elem_ty else {
            return false;
        };
        let elem_kind = match self.byte_layout_of_ty(elem_ty) {
            Some(ByteLayout::Scalar(kind)) => kind,
            _ => return false,
        };
        if elem_kind.width() == 1 {
            let Some((projection, root_ty)) = self
                .with_byte_view_base(
                    frames,
                    target,
                    |projection, _, base_ty, _, _| {
                        Some((projection.clone(), base_ty.clone()))
                    },
                )
            else {
                return false;
            };
            if projection_denotes_root(&projection) {
                let root_kind = match self.byte_layout_of_ty(&root_ty) {
                    Some(ByteLayout::Scalar(kind)) => kind,
                    _ => return false,
                };
                if root_kind != elem_kind {
                    return false;
                }
            }
        }
        self.target_is_scalar_storage(frames, target, elem_kind.width())
    }

    /// Whether the position a fat dereference left in `target`
    /// is a scalar's own storage while the slice's element type
    /// `elem_ty` is a scalar of a different width (and not a
    /// byte): a punned view of the storage, whose elements the
    /// storage does not hold as values. The bare index step's
    /// reading of such a position is a byte of the storage, so
    /// the access must decline explicitly rather than read one.
    pub(crate) fn fat_denotes_punned_scalar_element(
        &self,
        frames: &[Frame],
        target: &Resolved,
        elem_ty: Option<&Ty>,
    ) -> bool {
        let Some(elem_ty) = elem_ty else {
            return false;
        };
        let elem_width = match self.byte_layout_of_ty(elem_ty) {
            Some(ByteLayout::Scalar(kind)) => kind.width(),
            _ => return false,
        };
        if elem_width == 1 {
            return false;
        }
        let Some((projection, root_ty)) = self.with_byte_view_base(
            frames,
            target,
            |projection, _, base_ty, _, _| {
                Some((projection.clone(), base_ty.clone()))
            },
        )
        else {
            return false;
        };
        if !projection_denotes_root(&projection) {
            return false;
        }
        let root_width = match self.byte_layout_of_ty(&root_ty) {
            Some(ByteLayout::Scalar(kind)) => kind.width(),
            _ => return false,
        };
        if root_width == elem_width {
            return false;
        }
        matches!(
            self.read_resolved(frames, target),
            Ok(v) if scalar_storage_len(&v).is_some()
        )
    }

    /// Read an integer of `bits` width at `target` by composing
    /// the bytes of the byte sequence the target addresses, when
    /// the target denotes one byte of such a sequence: the shape
    /// a type-punned pointer has (a `*const u16` into a `[u8]`
    /// buffer, the access `unaligned_volatile_load` performs).
    /// The interpreter's values are not byte-addressed, so a
    /// wider-than-byte access through such a pointer can only be
    /// honoured by composing the stored bytes (little-endian, the
    /// only target layout the model uses). `None` when the target
    /// does not denote a byte sequence position with enough bytes
    /// left — the plain element read is then the access's meaning.
    pub(crate) fn read_punned_int(
        &self,
        frames: &[Frame],
        target: &Resolved,
        bits: u32,
        signed: bool,
    ) -> InterpResult<Option<Value>> {
        let n = (bits / 8) as usize;
        if n <= 1 {
            return Ok(None);
        }
        let mut raw: u128 = 0;
        for k in 0..n {
            let byte = match self.read_seq_at(frames, target, k) {
                Ok(Value::Uint(b)) if b <= 0xFF => b,
                Ok(Value::Int(b)) if (0..=0xFF).contains(&b) => b as u128,
                _ => return Ok(None),
            };
            raw |= byte << (8 * k);
        }
        if signed {
            let shift = 128 - bits;
            Ok(Some(Value::Int(((raw << shift) as i128) >> shift)))
        } else {
            let mask = if bits >= 128 { u128::MAX } else { (1u128 << bits) - 1 };
            Ok(Some(Value::Uint(raw & mask)))
        }
    }

    /// The store matching [`Self::read_punned_int`]: decompose
    /// `value`'s low `bits` into bytes over the byte sequence at
    /// `target`. Returns `false` (and writes nothing) when the
    /// target does not denote a byte sequence position with
    /// enough bytes left.
    pub(crate) fn write_punned_int(
        &self,
        frames: &mut Vec<Frame>,
        target: &Resolved,
        bits: u32,
        value: &Value,
    ) -> InterpResult<bool> {
        let n = (bits / 8) as usize;
        if n <= 1 {
            return Ok(false);
        }
        // Probe first: every byte of the access must land on a
        // stored byte, so a non-byte target writes nothing.
        for k in 0..n {
            match self.read_seq_at(frames, target, k) {
                Ok(Value::Uint(b)) if b <= 0xFF => {}
                Ok(Value::Int(b)) if (0..=0xFF).contains(&b) => {}
                _ => return Ok(false),
            }
        }
        let mask = if bits >= 128 { u128::MAX } else { (1u128 << bits) - 1 };
        let raw = match value {
            Value::Uint(u) => *u & mask,
            Value::Int(i) => (*i as u128) & mask,
            _ => return Ok(false),
        };
        for k in 0..n {
            let byte = (raw >> (8 * k)) & 0xFF;
            self.write_seq_at(frames, target, k, Value::Uint(byte))?;
        }
        Ok(true)
    }

    /// The number of slots one element of a bulk access spans
    /// in the sequence `target` denotes, when the access's
    /// element type is wider than the sequence's own elements
    /// (a `usize` copy into a byte array's storage reached
    /// through a unit-changing pointer cast chain: the
    /// sequence's slots are bytes, so one element spans eight).
    /// The sequence's own element size is the one conversion
    /// recorded for the target's field path (the same
    /// `field_elem_sizes` record the pointer arithmetic model
    /// prices with), or the array element size for a bare
    /// array local. Any shape whose sizes are not recorded, do
    /// not divide evenly, or match already spans one slot.
    fn seq_slot_stride(
        &self,
        frames: &[Frame],
        target: &Resolved,
        path: &[RefProj],
        elem: Option<&Ty>,
    ) -> usize {
        let Some(elem) = elem else { return 1 };
        let Some(elem_size) = self.ty_size_full(elem) else {
            return 1;
        };
        let Resolved::Place {
            frame_pos, local, ..
        } = target
        else {
            return 1;
        };
        let Some(frame) = frames.get(*frame_pos) else {
            return 1;
        };
        let Some(body) = self.program().functions.get(&frame.func) else {
            return 1;
        };
        let mut field_path = Vec::new();
        for step in path {
            match step {
                RefProj::Field(f) => field_path.push(*f),
                _ => return 1,
            }
        }
        let target_elem_size = if field_path.is_empty() {
            match body.local_tys.get(*local) {
                Some(Ty::Array(elem_ty, _)) => self.ty_size(elem_ty),
                _ => None,
            }
        } else {
            body.field_elem_sizes
                .get(*local)
                .and_then(|sizes| sizes.get(&field_path))
                .copied()
        };
        match target_elem_size {
            Some(t) if t > 0 && elem_size % t == 0 => (elem_size / t) as usize,
            // An access element narrower than the sequence's
            // slots spans no whole slot: the stride is zero,
            // and the composed access in `seq_element_target`
            // declines on it, leaving the position to the byte
            // view, which denominates in bytes. (Answering 1
            // here priced a byte position as an element
            // position, so a byte copy over a wider-element
            // array read its elements as its bytes and ran
            // past the stored value at the array's length.)
            Some(t) if t > 0 && elem_size < t => 0,
            _ => 1,
        }
    }

    /// The size in bytes of one slot of the sequence `target`
    /// denotes at `path` (the target's projection up to the
    /// sequence's base), when conversion recorded it: the
    /// `field_elem_sizes` record for the field path (whose
    /// components are field indices -- a union field step is a
    /// field index in that record, as conversion walks unions
    /// like structs), or the array element size for a bare
    /// array local. A path with no record of its own falls
    /// back to the declared types along the path, walked
    /// through the fields' recorded type tags, when the path
    /// ends at an array. `None` for every other shape: a
    /// non-place target, a path with a step that is not a
    /// field step, or no record and no such walk for the path.
    pub(crate) fn seq_slot_size(
        &self,
        frames: &[Frame],
        target: &Resolved,
        path: &[RefProj],
    ) -> Option<u64> {
        let Resolved::Place {
            frame_pos, local, ..
        } = target
        else {
            return None;
        };
        let frame = frames.get(*frame_pos)?;
        let body = self.program().functions.get(&frame.func)?;
        let mut field_path = Vec::new();
        for step in path {
            match step {
                RefProj::Field(f) => field_path.push(*f),
                RefProj::UnionField { idx, .. } => field_path.push(*idx),
                _ => return None,
            }
        }
        if field_path.is_empty() {
            match body.local_tys.get(*local) {
                Some(Ty::Array(elem_ty, _)) => self.ty_size(elem_ty),
                _ => None,
            }
        } else if let Some(size) = body
            .field_elem_sizes
            .get(*local)
            .and_then(|sizes| sizes.get(&field_path))
            .copied()
        {
            Some(size)
        } else {
            // No record for the path: conversion's walk does
            // not enter every wrapper (a union's fields above
            // all), so a path through such a wrapper to an
            // array field has no record of its own. The array's
            // element size is still derivable from the declared
            // type the path denotes.
            match self.target_denoted_ty(frames, target, path) {
                Some(Ty::Array(elem, _)) => self.ty_size(&elem),
                _ => None,
            }
        }
    }

    /// The declared type a place target's projection denotes,
    /// walked through the program's field-type table (the walk
    /// [`Self::seq_slot_size`]'s fallback takes). `None` when
    /// the target is not a place, a step is not a field step,
    /// or a field's type is not recorded.
    pub(crate) fn target_denoted_ty(
        &self,
        frames: &[Frame],
        target: &Resolved,
        path: &[RefProj],
    ) -> Option<Ty> {
        let Resolved::Place {
            frame_pos, local, ..
        } = target
        else {
            return None;
        };
        let frame = frames.get(*frame_pos)?;
        let body = self.program().functions.get(&frame.func)?;
        let mut ty = body.local_tys.get(*local)?.clone();
        let mut variant = 0usize;
        for step in path {
            let (i, union) = match step {
                RefProj::Field(i) => (*i, false),
                RefProj::UnionField { idx, .. } => (*idx, true),
                RefProj::Downcast(v) => {
                    variant = *v as usize;
                    continue;
                }
                _ => return None,
            };
            let Ty::Adt(name) = &ty else {
                return None;
            };
            let name = name.clone();
            ty = self.instance_field_ty(
                &name,
                &ty,
                if union { 0 } else { variant },
                i,
            )?;
            variant = 0;
        }
        Some(ty)
    }

    /// Whether the byte pricing of a byte-denominated
    /// sequence composition over element block `id` can
    /// be served from the block's stored elements (see
    /// `seq_element_target`'s denomination judgement and
    /// the sequence accessors' `seq_byte_denom_storage`):
    /// the block is handle-held with an element tuple
    /// stored, its recorded type names a scalar element
    /// of the block's width, so the elements' flattened
    /// images are the position's bytes. Any other block
    /// keeps the element denomination its typed paths
    /// price.
    fn seq_byte_denom_servable(&self, id: u64, width: u64) -> bool {
        let Some(ty) = self.alloc_ty(id) else {
            return false;
        };
        let elem_ty = match ty {
            Ty::Array(elem, _) | Ty::Slice(elem) => *elem,
            ty => ty,
        };
        if self.ty_size_full(&elem_ty) != Some(width) {
            return false;
        }
        let Some(shape) = scalar_shape_of_ty(&elem_ty) else {
            return false;
        };
        if !matches!(
            shape,
            ScalarShape::Int { .. }
                | ScalarShape::Float { .. }
                | ScalarShape::Bool
                | ScalarShape::Char
        ) {
            return false;
        }
        let store = self.alloc_handles.borrow();
        matches!(store.get(&id), Some(Value::Tuple(_)))
    }

    /// The directly-resolved target of element `index` of the
    /// sequence starting at `target`, when `target` denotes a
    /// single element of it (see [`Self::read_seq_at`]); `None`
    /// when the plain indexed access applies. An unreadable
    /// element (a buffer being filled element by element) still
    /// denotes its position, so the adjustment applies to it as
    /// well; any other read failure is the failure the plain
    /// access would report, so it propagates unchanged. A value
    /// target carries its projection like the other targets, so
    /// an element pointer into a constant aggregate adjusts the
    /// same way; the index step the access composes with may
    /// sit behind whole-value entry steps (a transparent
    /// wrapper's field-0 entry, a downcast), which the composed
    /// target keeps; a target with no such index step takes the
    /// plain access.
    pub(crate) fn seq_element_target(
        &self,
        frames: &[Frame],
        target: &Resolved,
        index: usize,
        elem: Option<&Ty>,
    ) -> InterpResult<Option<Resolved>> {
        // A block-base target (the empty projection a raw
        // allocation pointer carries): the sequence runs
        // over the block's own flat element sequence from
        // its first slot. Without this the sequence write
        // falls to the scalar byte-patch fallback, which
        // reads the fresh block's storage as a word and
        // writes the word back with one byte replaced --
        // a multi-element copy into a fresh allocation
        // (an `alloc` block filled by `copy_nonoverlapping`)
        // stored arena garbage beside the first element.
        if let Resolved::Alloc { id, projection } = target {
            if projection.is_empty() && self.is_elem_block(*id) {
                return Ok(Some(Resolved::Alloc {
                    id: *id,
                    projection: vec![RefProj::Index(index)],
                }));
            }
        }
        // A byte-displaced allocation target: the position
        // denominates in bytes, so the sequence's elements
        // advance from it by their byte size. The flat index
        // rule below advances the raw slot by the element
        // count instead, which conflates the byte position
        // with an element position whenever an element is
        // wider than a byte (a raw table's resize moving a
        // bucket value whole from a byte-computed pointer:
        // the second bucket landed one byte past the first
        // rather than one element past it).
        if let Resolved::Alloc { id, projection } = target {
            if self.is_elem_block(*id) {
                if let [RefProj::ByteOffset(d)] = projection.as_slice() {
                    // The stride is the element's full byte
                    // size. `ty_size` declines the composite
                    // element types -- a multi-field tuple, an
                    // array of one, an ADT only the instance
                    // table sizes -- whose layout the value
                    // model itself records, and pricing one of
                    // those at a single byte walks the sequence
                    // through the previous element's interior
                    // (a raw table's bulk bucket copy reading
                    // every bucket after the first out of the
                    // first bucket's own bytes).
                    // `ty_size_full` prices exactly those
                    // composites and agrees with `ty_size`
                    // wherever `ty_size` answers.
                    let elem_size = elem
                        .and_then(|ty| self.ty_size_full(ty))
                        .unwrap_or(1);
                    let Some(step) =
                        (index as i128).checked_mul(elem_size as i128)
                    else {
                        return Ok(None);
                    };
                    let Some(at) = d.checked_add(step) else {
                        return Ok(None);
                    };
                    return Ok(Some(Resolved::Alloc {
                        id: *id,
                        projection: vec![RefProj::ByteOffset(at)],
                    }));
                }
            }
        }
        // A byte-denominated allocation target (see
        // `elem_block_projection`) reads its elements at the
        // byte slot, as the plain read/write paths do.
        // The untranslated projection is kept: which
        // denomination a folded index carries is a fact
        // about how the position was formed, and the fold
        // erases it (see the single-index rule below).
        let orig_projection: &[RefProj] = match target {
            Resolved::Alloc { projection, .. } => projection,
            _ => &[],
        };
        let byte_translated = match target {
            Resolved::Alloc { id, projection } => Some(Resolved::Alloc {
                id: *id,
                projection: self.elem_block_projection(*id, projection),
            }),
            _ => None,
        };
        let target = byte_translated.as_ref().unwrap_or(target);
        // A raw element block target carrying a single index
        // step denotes a position in the block's flat sequence:
        // the sequence continues at the following slots, never
        // inside the value stored at this slot (which may be a
        // structured element a byte-granular copy moves whole).
        if let Resolved::Alloc { id, projection } = target {
            if self.is_elem_block(*id) {
                if let [RefProj::Index(a)] = projection.as_slice() {
                    // The step's denomination is the
                    // position's own, decided where the
                    // position was formed. A bare index step
                    // denominates in elements: it is the
                    // composition of element pointer
                    // arithmetic, and the plain paths price
                    // it by the block's element width (a
                    // deque growth copying its ring from
                    // the head element's pointer continues
                    // at the next element, whatever type
                    // the block has on record). An index
                    // `elem_block_projection` folded out of
                    // a byte displacement denominates in
                    // bytes -- the sequence advances by the
                    // copy's element size in bytes, since
                    // advancing a byte slot by the element
                    // count would land each wider element
                    // one byte past the previous one's
                    // start -- unless the fold itself
                    // divided the displacement into an
                    // element index (a sequence type on
                    // record whose element size divides
                    // the displacement, the fold's own
                    // predicate). Any other shape keeps the
                    // block's record as its denomination
                    // evidence, as before.
                    // The byte stride is priced by
                    // `ty_size_full`, as in the byte-displaced
                    // rule above: a composite element the
                    // plain size table declines still
                    // advances the sequence by its full size.
                    let elem_size = elem
                        .and_then(|ty| self.ty_size_full(ty))
                        .unwrap_or(1);
                    let bare_index = matches!(
                        orig_projection,
                        [RefProj::Index(_)]
                    );
                    let folded = !bare_index
                        && orig_projection.iter().any(|s| {
                            matches!(s, RefProj::ByteOffset(_))
                        });
                    let folded_element = folded
                        && match self.alloc_ty(*id) {
                            Some(
                                Ty::Array(elem_ty, _)
                                | Ty::Slice(elem_ty),
                            ) => orig_projection
                                .iter()
                                .find_map(|s| match s {
                                    RefProj::ByteOffset(d) => {
                                        usize::try_from(*d).ok()
                                    }
                                    _ => None,
                                })
                                .and_then(|i| {
                                    self.ty_size_full(&elem_ty)
                                        .filter(|size| {
                                            *size > 0
                                                && i as u64 % size
                                                    == 0
                                        })
                                })
                                .is_some(),
                            _ => false,
                        };
                    // A bare index step denominates in the
                    // block's elements, but an access whose
                    // element size is known and differs from
                    // the block's element width cannot
                    // compose in that denomination: its steps
                    // would land one block element apart
                    // where they mean one access element
                    // (a byte-array read over a word buffer
                    // walks out of the buffer by its third
                    // byte). The position is priced in bytes
                    // outright -- the base index by the
                    // block's width, the step by the access's
                    // size -- which is the plain paths' own
                    // pricing of the position the step names.
                    // The block's width is the evidence the
                    // `elem_block_projection` fold prices
                    // with (see `elem_block_elem_size`). The
                    // byte pricing is the sequence accessors'
                    // to serve, and only over a block whose
                    // stored elements price it (see
                    // `seq_byte_denom_servable`): a block
                    // whose positions the typed element paths
                    // already price -- a memory-resident
                    // block a wide typed read composes over
                    // -- keeps the element denomination, as
                    // does an access carrying no element
                    // type or over a block with no width on
                    // record.
                    if bare_index {
                        if let Some(access_size) = elem
                            .and_then(|ty| self.ty_size_full(ty))
                        {
                            if access_size > 0 {
                                if let Some(width) =
                                    self.elem_block_elem_size(*id)
                                {
                                    if access_size != width
                                        && self.seq_byte_denom_servable(
                                            *id, width,
                                        )
                                    {
                                        let base = (*a as i128)
                                            .checked_mul(width as i128);
                                        let step = (index as i128)
                                            .checked_mul(
                                                access_size as i128,
                                            );
                                        if let Some(at) = base
                                            .zip(step)
                                            .and_then(|(b, s)| {
                                                b.checked_add(s)
                                            })
                                        {
                                            return Ok(Some(
                                                Resolved::Alloc {
                                                    id: *id,
                                                    projection: vec![
                                                        RefProj::ByteOffset(
                                                            at,
                                                        ),
                                                    ],
                                                },
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                    }
                    let element_denominated = bare_index
                        || folded_element
                        || (!folded && self.alloc_ty(*id).is_some());
                    let step = if element_denominated {
                        index
                    } else {
                        index * elem_size as usize
                    };
                    return Ok(Some(Resolved::Alloc {
                        id: *id,
                        projection: vec![RefProj::Index(a + step)],
                    }));
                }
            }
        }
        // A raw element block target carrying two index steps —
        // an offset absorbed into an element index, followed by
        // the first-element step of an array-to-element cast —
        // denotes the flat sequence starting at the sum of the
        // two indices, unless the value stored at the first
        // index is itself an aggregate the second index ranges
        // over (a nested array value in the block, including
        // the single-array-field pun `project_value` reads
        // through): that shape keeps the trailing-index
        // reading below.
        if let Resolved::Alloc { id, projection } = target {
            if self.is_elem_block(*id) {
                if let [RefProj::Index(a), RefProj::Index(b)] = projection.as_slice() {
                    let (a, b) = (*a, *b);
                    let head = Resolved::Alloc {
                        id: *id,
                        projection: vec![RefProj::Index(a)],
                    };
                    match self.read_resolved(frames, &head) {
                        Ok(v) => {
                            // The nested reading is only
                            // available while the trailing index
                            // ranges inside the stored value: a
                            // byte-granular sequence running past
                            // the value's own length is the flat
                            // continuation (a raw table's resize
                            // copying a structured bucket value
                            // byte by byte reads past the bucket's
                            // field count immediately).
                            let inner_len = match &v {
                                Value::Tuple(items) => Some(items.len()),
                                Value::Bytes(bytes) => Some(bytes.len()),
                                Value::Str(text) => Some(text.len()),
                                Value::Enum { fields, .. }
                                    if fields.len() == 1 =>
                                {
                                    match &fields[0] {
                                        Value::Tuple(items) => Some(items.len()),
                                        Value::Bytes(bytes) => Some(bytes.len()),
                                        _ => None,
                                    }
                                }
                                _ => None,
                            };
                            let nested = match &v {
                                Value::Tuple(_)
                                | Value::Bytes(_)
                                | Value::Str(_)
                                | Value::FatRef { .. } => {
                                    inner_len.is_none_or(|l| b + index < l)
                                }
                                Value::Enum { fields, .. } => {
                                    fields.len() == 1
                                        && matches!(
                                            fields[0],
                                            Value::Tuple(_) | Value::Bytes(_)
                                        )
                                        && inner_len.is_none_or(|l| b + index < l)
                                }
                                _ => false,
                            };
                            if !nested {
                                return Ok(Some(Resolved::Alloc {
                                    id: *id,
                                    projection: vec![RefProj::Index(a + b + index)],
                                }));
                            }
                        }
                        Err(InterpError::UninitializedRead { .. }) => {
                            return Ok(Some(Resolved::Alloc {
                                id: *id,
                                projection: vec![RefProj::Index(a + b + index)],
                            }));
                        }
                        // A live raw block with no whole
                        // value at the first index (see the
                        // trailing-index probe below): no
                        // nested aggregate stands there, so
                        // the flat continuation applies.
                        Err(ref e)
                            if is_missing_alloc_error(e)
                                && self.alloc_entry(*id).is_some() =>
                        {
                            return Ok(Some(Resolved::Alloc {
                                id: *id,
                                projection: vec![
                                    RefProj::Index(a + b + index),
                                ],
                            }));
                        }
                        Err(e) => return Err(e),
                    }
                }
            }
        }
        let projection = match target {
            Resolved::Place { projection, .. }
            | Resolved::Static { projection, .. }
            | Resolved::Alloc { projection, .. }
            | Resolved::Value(_, projection) => projection,
        };
        // The element step the access composes with: the
        // projection's trailing index step, or the index step
        // its trailing whole-value entry steps enter (field-0
        // and downcast steps -- the shape an array-to-element
        // pointer cast through a transparent wrapper leaves:
        // `[.., Index(k), Field(0)]` denotes element `k` of the
        // outer sequence entered through the wrapper, so the
        // sequence continues at the following elements entered
        // the same way, and the composed access advances the
        // index step and keeps the entry steps). A trailing
        // denomination step (see `RefProj::View`) is an entry
        // step of the same kind: it names the reading of the
        // element position the steps before it denote, without
        // moving it, so the composed access advances the index
        // step ahead of it and keeps it. Any other trailing
        // shape (a genuine field of the element, a byte
        // displacement) takes the plain indexed access.
        let mut at = projection.len();
        while at > 0 {
            match projection[at - 1] {
                RefProj::Field(0)
                | RefProj::Downcast(_)
                | RefProj::View(_) => at -= 1,
                _ => break,
            }
        }
        let Some((&RefProj::Index(start), head)) = projection[..at].split_last()
        else {
            // A bare sequence base (a leading field path with
            // no element step) whose slots are narrower than
            // the access's elements: the plain indexed access
            // would land the access's element `index` in slot
            // `index`, but the element spans `stride` slots and
            // sits at slot `index * stride` (a byte array's
            // storage filled with wider elements through a
            // unit-changing pointer cast chain). Compose the
            // element step here; any other bare shape takes
            // the plain access.
            // A union field base: the projection's last
            // position step enters a union field, so the target
            // denotes the field's storage. When the field's
            // recorded shape is an array, the field holds the
            // sequence and the element step composes after the
            // field step, ahead of the entry steps the peel
            // above separated -- the projection algebra's own
            // reading of the pair (a field step into an array,
            // then the element's index in it). Any other field
            // shape keeps the plain access: a scalar field's
            // bytes are the byte view's to price, not an
            // element position's.
            if let Some((
                RefProj::UnionField { table, idx, .. },
                head,
            )) = projection[..at].split_last()
            {
                let array_field = self
                    .program()
                    .union_tables
                    .get(*table)
                    .and_then(|shapes| shapes.get(*idx))
                    .and_then(|shape| shape.as_ref())
                    .is_some_and(|shape| {
                        matches!(
                            shape,
                            crate::ir::ScalarShape::Array(..)
                        )
                    });
                if array_field {
                    let stride = self.seq_slot_stride(
                        frames,
                        target,
                        &projection[..at],
                        elem,
                    );
                    if stride == 0 {
                        return Ok(None);
                    }
                    let mut composed = head.to_vec();
                    composed.push(projection[at - 1].clone());
                    composed.push(RefProj::Index(index * stride));
                    composed.extend_from_slice(&projection[at..]);
                    let projection = composed;
                    return Ok(Some(match target {
                        Resolved::Place {
                            frame_pos, local, ..
                        } => Resolved::Place {
                            frame_pos: *frame_pos,
                            local: *local,
                            projection,
                        },
                        Resolved::Static { name, .. } => {
                            Resolved::Static {
                                name: name.clone(),
                                projection,
                            }
                        }
                        Resolved::Alloc { id, .. } => Resolved::Alloc {
                            id: *id,
                            projection,
                        },
                        Resolved::Value(base, _) => {
                            Resolved::Value(base.clone(), projection)
                        }
                    }));
                }
            }
            // A window base: the projection's last position
            // step is a sub-slice step, so the target denotes
            // the window itself and the element step composes
            // after it, ahead of the entry steps the peel above
            // separated -- the projection algebra's own reading
            // of the pair (the index is window-relative; the
            // window step composes its offset into the base).
            // The stride judgement runs over the head, the
            // sequence the window windows into, as for the
            // trailing index composition below; a zero stride
            // declines the same way. The composed step is the
            // window's own start advanced by the access's
            // index -- (offset + index) elements into the
            // head, in the head's slots -- exactly as the
            // trailing index composition below advances from
            // the position its step denotes: composing the
            // bare index alone would read the window's
            // elements from the head's first slot, the
            // misread a byte range over a sub-slice of a
            // buffer made (a `compare_bytes` over a path's
            // file name read the buffer's head bytes).
            if let Some((RefProj::Subslice { offset, .. }, head)) =
                projection[..at].split_last()
            {
                let stride =
                    self.seq_slot_stride(frames, target, head, elem);
                if stride == 0 {
                    return Ok(None);
                }
                let mut composed = head.to_vec();
                composed.push(RefProj::Index(
                    offset.saturating_add(index) * stride,
                ));
                composed.extend_from_slice(&projection[at..]);
                let projection = composed;
                return Ok(Some(match target {
                    Resolved::Place {
                        frame_pos, local, ..
                    } => Resolved::Place {
                        frame_pos: *frame_pos,
                        local: *local,
                        projection,
                    },
                    Resolved::Static { name, .. } => Resolved::Static {
                        name: name.clone(),
                        projection,
                    },
                    Resolved::Alloc { id, .. } => Resolved::Alloc {
                        id: *id,
                        projection,
                    },
                    Resolved::Value(base, _) => {
                        Resolved::Value(base.clone(), projection)
                    }
                }));
            }
            if at == projection.len() {
                // A bare union base whose payload holds the
                // sequence's raw storage (a `MaybeUninit`
                // temporary buffer addressed through a cast of
                // the union's own pointer): the element position
                // is composed through the payload's storage
                // component.
                if let Some(composed) = self.union_storage_seq_target(
                    frames, target, projection, index, elem,
                )? {
                    return Ok(Some(composed));
                }
                let stride = self.seq_slot_stride(frames, target, projection, elem);
                if stride > 1 {
                    let mut projection = projection.to_vec();
                    projection.push(RefProj::Index(index * stride));
                    return Ok(Some(match target {
                        Resolved::Place {
                            frame_pos, local, ..
                        } => Resolved::Place {
                            frame_pos: *frame_pos,
                            local: *local,
                            projection,
                        },
                        Resolved::Static { name, .. } => Resolved::Static {
                            name: name.clone(),
                            projection,
                        },
                        Resolved::Alloc { id, .. } => Resolved::Alloc {
                            id: *id,
                            projection,
                        },
                        Resolved::Value(base, _) => {
                            Resolved::Value(base.clone(), projection)
                        }
                    }));
                }
            }
            return Ok(None);
        };
        let entry = &projection[at..];
        // The slots one element of this access spans in the
        // sequence the target denotes (see `seq_slot_stride`):
        // the composed step advances by whole elements of the
        // access, priced in the sequence's own slots.
        let stride = self.seq_slot_stride(frames, target, head, elem);
        if stride == 0 {
            // The access's elements are narrower than the
            // sequence's slots (see `seq_slot_stride`): no
            // whole-slot composition denominates the position,
            // so the caller's byte view owns the access.
            return Ok(None);
        }
        match self.read_resolved(frames, target) {
            // Whatever value sits at the position — a structured
            // element included — the target denotes that element
            // of the outer sequence: the composed index below is
            // the sequence access. (Reading *into* the element
            // instead hands a bulk copy the element's first
            // component: a vector of tuples built from an array
            // stored the first leaf where the tuple belonged.)
            Ok(_) | Err(InterpError::UninitializedRead { .. }) => {}
            // A position one past the container's end — the
            // append point a tail write targets (a `Vec::append`
            // copy's destination) — reads as an index panic.
            // The position still denotes its slot: the composed
            // access re-validates, so a read there reports the
            // same panic and a write extends the aggregate, as
            // `navigate_mut`'s element arms provide.
            Err(ref e) if is_index_oob_error(e) => {}
            // A live raw block with no whole value at the
            // position (a partially written allocation
            // buffer with no recorded type): the position
            // holds no aggregate for the sequence to
            // continue inside, so the flat composition
            // below applies, exactly as for an
            // uninitialised position. A freed block keeps
            // the failure: the access names storage the
            // model no longer holds.
            Err(ref e)
                if is_missing_alloc_error(e)
                    && matches!(target, Resolved::Alloc { id, .. }
                        if self.alloc_entry(*id).is_some()) =>
            {
            }
            Err(e) => return Err(e),
        }
        let mut projection = head.to_vec();
        projection.push(RefProj::Index(start + index * stride));
        projection.extend_from_slice(entry);
        Ok(Some(match target {
            Resolved::Place {
                frame_pos, local, ..
            } => Resolved::Place {
                frame_pos: *frame_pos,
                local: *local,
                projection,
            },
            Resolved::Static { name, .. } => Resolved::Static {
                name: name.clone(),
                projection,
            },
            Resolved::Alloc { id, .. } => Resolved::Alloc {
                id: *id,
                projection,
            },
            Resolved::Value(base, _) => Resolved::Value(base.clone(), projection),
        }))
    }

    /// The element position of a sequence access whose base is
    /// a union place with no element step: the shape a
    /// `MaybeUninit` temporary buffer takes in core's slice
    /// rotation, where the buffer pointer is the union's own
    /// address cast to the element type (`rawarray.as_mut_ptr()
    /// as *mut T`), so the access's target is the bare union
    /// place. The union's storage is its payload: descending
    /// the held field (and any single-field wrapper forms the
    /// payload arrives in) reaches the payload value, and the
    /// raw storage component inside it -- its longest tuple
    /// field, or a flat tuple payload itself -- is the sequence
    /// the pointer denotes.
    /// Elements are denominated one per storage slot, whole in
    /// the slot: the denomination every access to this buffer
    /// shares, since the buffer is only ever reached through
    /// this pointer. Declines when: the element type is unknown
    /// or byte-width (byte accesses keep the byte paths); the
    /// base is not a union, or its stored form is not the
    /// aggregate held-field form (a byte-form union is the byte
    /// view's); the payload itself fits the element type (the
    /// position then holds one element whole, and the caller's
    /// single-element judgement owns it); the payload holds no
    /// raw storage component; or the index runs past the
    /// storage's slots.
    fn union_storage_seq_target(
        &self,
        frames: &[Frame],
        target: &Resolved,
        projection: &[RefProj],
        index: usize,
        elem: Option<&Ty>,
    ) -> InterpResult<Option<Resolved>> {
        let Some((descent, storage_len)) =
            self.union_storage_descent(frames, target, projection, elem)?
        else {
            return Ok(None);
        };
        if index >= storage_len {
            return Ok(None);
        }
        let mut projection = projection.to_vec();
        projection.extend_from_slice(&descent);
        projection.push(RefProj::Index(index));
        Ok(Some(match target {
            Resolved::Place {
                frame_pos, local, ..
            } => Resolved::Place {
                frame_pos: *frame_pos,
                local: *local,
                projection,
            },
            Resolved::Static { name, .. } => Resolved::Static {
                name: name.clone(),
                projection,
            },
            Resolved::Alloc { id, .. } => Resolved::Alloc {
                id: *id,
                projection,
            },
            Resolved::Value(base, _) => {
                Resolved::Value(base.clone(), projection)
            }
        }))
    }

    /// The descent into a union place's raw storage component
    /// and that storage's slot count, when the place denotes
    /// a sequence buffer in the sense of
    /// [`Self::union_storage_seq_target`]. Shared with the bulk
    /// copy's own single-element judgements, which must not
    /// take such a buffer for one element: the union's stored
    /// form is an enum value, which those judgements otherwise
    /// read as a non-aggregate element and replace whole.
    pub(crate) fn union_storage_descent(
        &self,
        frames: &[Frame],
        target: &Resolved,
        projection: &[RefProj],
        elem: Option<&Ty>,
    ) -> InterpResult<Option<(Vec<RefProj>, usize)>> {
        let Some(elem) = elem else {
            return Ok(None);
        };
        if matches!(
            elem,
            Ty::Uint(UintTy::U8) | Ty::Int(IntTy::I8) | Ty::Bool
        ) {
            return Ok(None);
        }
        let Some(Ty::Adt(union_name)) =
            self.target_denoted_ty(frames, target, projection)
        else {
            return Ok(None);
        };
        if !self.adt_is_union(&union_name) {
            return Ok(None);
        }
        let Ok(value) = self.read_resolved(frames, target) else {
            return Ok(None);
        };
        let Value::Enum { fields, .. } = &value else {
            return Ok(None);
        };
        if fields.len() != 1 {
            return Ok(None);
        }
        let payload = &fields[0];
        // The payload fitting the element type as it stands
        // means the position holds one element whole (a swap
        // temporary's `MaybeUninit<T>`): not a buffer.
        if value_fits_ty(payload, elem) {
            return Ok(None);
        }
        // Descend the held field and any single-field wrapper
        // forms to the payload's storage component.
        let mut descent: Vec<RefProj> = vec![RefProj::Field(0)];
        let mut cur = payload;
        let storage_len = loop {
            if descent.len() > 6 {
                return Ok(None);
            }
            match cur {
                Value::Enum { fields, .. } if fields.len() == 1 => {
                    descent.push(RefProj::Field(0));
                    cur = &fields[0];
                }
                Value::Tuple(items) => {
                    // A storage component among the fields: the
                    // longest tuple field of length at least
                    // two. The payload tuple's other fields are
                    // the zero-sized tail the buffer type pairs
                    // with its storage. The slots' contents are
                    // no guide -- before the buffer is written
                    // they are uninitialised, afterwards they
                    // hold the elements themselves -- so the
                    // component is judged by shape alone, and
                    // two candidate components of the same
                    // length decline rather than guess.
                    let mut component: Option<(usize, usize)> = None;
                    for (j, item) in items.iter().enumerate() {
                        if let Value::Tuple(slots) = item {
                            if slots.len() >= 2 {
                                match component {
                                    None => component = Some((j, slots.len())),
                                    Some((_, len)) if slots.len() > len => {
                                        component = Some((j, slots.len()));
                                    }
                                    Some((_, len)) if slots.len() == len => {
                                        return Ok(None);
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    if let Some((j, len)) = component {
                        descent.push(RefProj::Field(j));
                        break len;
                    }
                    // The payload tuple itself is the storage:
                    // a bare array field's stored form, a flat
                    // tuple of element values with no container
                    // field of its own.
                    if items.len() >= 2
                        && items.iter().all(|item| {
                            !matches!(item, Value::Tuple(_) | Value::Bytes(_))
                        })
                    {
                        break items.len();
                    }
                    return Ok(None);
                }
                _ => return Ok(None),
            }
        };
        Ok(Some((descent, storage_len)))
    }

    /// The live place a `&RefCell` / `&mut RefCell` argument points
    /// at. Borrowing needs a place: the flag lives inside the cell's
    /// storage and must be written back, which a constant aggregate
    /// (`RefTarget::Value`) cannot do — that case is an explicit
    /// unsupported error, never a silent no-op.
    pub(crate) fn refcell_place(&self, value: &Value, name: &str) -> InterpResult<RefTarget> {
        match value {
            // A receiver that arrived through an unsizing
            // coercion (an `Rc<RefCell<dyn Trait>>` deref, a
            // `Box<RefCell<dyn Trait>>` deref) is a dyn reference
            // whose base is the reference to the cell place: the
            // coercion changes the reference's denomination, not
            // the place it denotes, so unwrap to the base. A fat
            // reference unwraps the same way.
            Value::DynRef { base, .. } | Value::FatRef { base, .. } => {
                self.refcell_place(base, name)
            }
            // A smart-pointer handle in aggregate form (the base
            // an unsizing coercion of an `Rc` / `Arc` handle
            // carries, or the handle handed over directly): the
            // cell place is the stored-value field of the
            // handle's inner allocation, the same place the
            // handle's own dereference denotes.
            _ if crate::interp::rc_handle_id(value).is_some() => {
                let id = crate::interp::rc_handle_id(value).expect("guard checked");
                Ok(RefTarget::Alloc {
                    id,
                    projection: vec![RefProj::Field(2)],
                })
            }
            // A one-field pointer wrapper in aggregate form (a
            // `Box` the coercion carried as the aggregate itself):
            // the cell place is the place its field denotes.
            Value::Enum { fields, .. } if fields.len() == 1 => {
                self.refcell_place(&fields[0], name)
            }
            Value::Ref(
                target @ (RefTarget::Place { .. }
                | RefTarget::Static { .. }
                | RefTarget::Alloc { .. }),
            ) => Ok(target.clone()),
            Value::Ref(_) => Err(InterpError::UnsupportedTerminator {
                kind: format!(
                    "runtime support: {name} on a RefCell with no live place \
                     (constant aggregate) cannot track borrows"
                ),
            }),
            other => Err(InterpError::type_mismatch(
                name,
                "reference to RefCell",
                other.kind_name(),
            )),
        }
    }

    /// Read the borrow flag of the `Cell` aggregate `flag_cell`
    /// points at: 0 = unused, -1 = mutably borrowed, n > 0 = n
    /// shared borrows.
    pub(crate) fn refcell_flag(
        &self,
        frames: &[Frame],
        flag_cell: &RefTarget,
    ) -> InterpResult<i128> {
        let resolved = self.deref_value(frames, &Value::Ref(flag_cell.clone()))?;
        let cell = self.read_resolved(frames, &resolved)?;
        match cell {
            Value::Enum { fields, .. } if fields.len() == 1 => match &fields[0] {
                Value::Enum { fields: inner, .. } if inner.len() == 1 => match inner[0] {
                    Value::Int(flag) => Ok(flag),
                    // A flag materialised from a constant whose
                    // signed context was lost arrives as an
                    // unsigned word; the flag values (0, -1,
                    // small counts) reinterpret exactly.
                    Value::Uint(flag) => Ok(flag as i128),
                    ref other => Err(InterpError::type_mismatch(
                        "RefCell borrow flag",
                        "isize flag",
                        other.kind_name(),
                    )),
                },
                other => Err(InterpError::type_mismatch(
                    "RefCell borrow flag",
                    "UnsafeCell aggregate",
                    other.kind_name(),
                )),
            },
            ref other => Err(InterpError::type_mismatch(
                "RefCell borrow flag",
                "Cell aggregate",
                other.kind_name(),
            )),
        }
    }

    /// Write the borrow flag of the `Cell` aggregate `flag_cell`
    /// points at, rebuilding the `Cell { UnsafeCell { flag } }`
    /// aggregate in place.
    pub(crate) fn refcell_set_flag(
        &mut self,
        frames: &mut Vec<Frame>,
        flag_cell: &RefTarget,
        flag: i128,
    ) -> InterpResult<()> {
        let resolved = self.deref_value(frames, &Value::Ref(flag_cell.clone()))?;
        let cell = Value::Enum {
            variant: 0,
            fields: vec![Value::Enum {
                variant: 0,
                fields: vec![Value::Int(flag)],
            }],
        };
        self.write_resolved(frames, &resolved, cell)
    }

    /// Release the borrow held by a `Ref` / `RefMut` guard value:
    /// field 1 is the reference to the cell's borrow-flag `Cell`.
    /// A shared release decrements the count; a mutable release
    /// resets the flag to unused (0).
    pub(crate) fn release_refcell_borrow(
        &mut self,
        frames: &mut Vec<Frame>,
        guard: &Value,
        mutable: bool,
    ) -> InterpResult<()> {
        let fields = match refcell_guard_fields(guard) {
            Some(fields) => fields,
            None => {
                return Err(InterpError::type_mismatch(
                    "RefCell guard drop",
                    "Ref/RefMut guard aggregate",
                    guard.kind_name(),
                ))
            }
        };
        let flag_target = match refcell_guard_ref(&fields[1]) {
            Some(target) => target.clone(),
            None => {
                return Err(InterpError::type_mismatch(
                    "RefCell guard drop",
                    "reference to the borrow-flag Cell",
                    fields[1].kind_name(),
                ))
            }
        };
        let flag = self.refcell_flag(frames, &flag_target)?;
        let next = if mutable { 0 } else { flag - 1 };
        self.refcell_set_flag(frames, &flag_target, next)
    }

    // ----- foreign-view accesses ------------------------------
    //
    // A place reached through a reference whose pointee type
    // differs from the type the storage was born with — the
    // shape a `mem::transmute` of `&mut Enum` into `&mut Repr`
    // produces, where the repr is a struct or union laid out
    // over the same bytes — is a foreign access: the
    // projection was converted against the accessing type, but
    // the stored value is a value of the birth type, and the
    // structural projectors would compose the accessing type's
    // field tree inside the birth value's field slots, leaving
    // a shape no birth-typed read can interpret (the tag value
    // sitting in the payload slot, the payload union nested
    // beside it, the discriminant never written). The byte
    // view owns such accesses instead: the projection's byte
    // span is priced through the accessing type's recorded
    // layouts, and the bytes move through the birth value's
    // storage with the same primitives the displaced-pointer
    // view uses — a write of the tag field's bytes re-forms
    // the enum at the named variant with the surviving storage
    // spliced into it, exactly as the storage's bytes dictate,
    // and a read constructs the accessing type's value from
    // the span's bytes. An access is foreign only when the
    // accessing and birth root types are different ADT
    // instances and the reference's pointee extent agrees
    // with the span its stored prefix denotes in the birth
    // storage; anything the view cannot price or move
    // declines to the ordinary paths, which keep their
    // current behaviour there. The same view serves a
    // sequence root on both sides — a pointer cast that
    // regroups an array storage's elements under a wider or
    // narrower element shape (the `[[u8; 3]; 2]` storage read
    // as `[[u8; 2]]` that RFC 0401 blesses): the birth side
    // is the array the storage was born as, the accessing
    // side the array or slice the cast names, and the span
    // prices through the accessing side's element size.

    /// The declared (birth) root type of a resolved target and
    /// its root-relative projection, for the foreign view's
    /// detection (see above). `None` for a value target (a
    /// constant's storage has no birth type to translate
    /// against), for an element block (whose storage the
    /// element model owns), and for a target whose birth type
    /// is not recorded.
    pub(crate) fn target_birth<'t>(
        &self,
        frames: &[Frame],
        target: &'t Resolved,
    ) -> Option<(Ty, &'t [RefProj])> {
        match target {
            Resolved::Place {
                frame_pos,
                local,
                projection,
            } => {
                let frame = frames.get(*frame_pos)?;
                let body = self.program().get(&frame.func)?;
                let ty = body.local_tys.get(*local)?.clone();
                Some((ty, projection))
            }
            Resolved::Static { name, projection } => {
                let ty = self.program().static_tys.get(name)?.clone();
                Some((ty, projection))
            }
            Resolved::Alloc { id, projection } => {
                if self.is_elem_block(*id) {
                    return None;
                }
                let ty = self.alloc_ty(*id)?;
                Some((ty, projection))
            }
            Resolved::Value(..) => None,
        }
    }

    /// The (function, place description) pair an error about
    /// `target` reports, mirroring `read_resolved_typed`.
    fn target_desc(&self, frames: &[Frame], target: &Resolved) -> (String, String) {
        match target {
            Resolved::Place {
                frame_pos,
                local,
                projection,
            } => {
                let func = frames
                    .get(*frame_pos)
                    .map(|f| f.func.clone())
                    .unwrap_or_default();
                (func, describe_resolved(*local, projection))
            }
            Resolved::Static { name, .. } => {
                let func = frames
                    .last()
                    .map(|f| f.func.clone())
                    .unwrap_or_else(|| "<static>".to_string());
                (func, format!("static {name}"))
            }
            Resolved::Alloc { id, .. } => {
                let func = frames
                    .last()
                    .map(|f| f.func.clone())
                    .unwrap_or_else(|| "<allocation>".to_string());
                (func, format!("allocation #{id}"))
            }
            Resolved::Value(..) => (
                "<constant>".to_string(),
                "constant aggregate".to_string(),
            ),
        }
    }

    /// The birth root type of a foreign access (see the
    /// section comment): the accessing root type and the
    /// target's birth root type denominate the storage
    /// differently — different ADT instances, or sequence
    /// roots (an array birth read as an array or slice of a
    /// differently-shaped element) — and the target's
    /// projection contains no step whose span the layouts do
    /// not determine (a byte displacement is the displaced
    /// view's own case, and the vector length slot is not
    /// storage; a sub-slice step's span is its window, which
    /// `access_span` prices like any other sequence step).
    /// The extent agreement the access needs — an ADT view
    /// denoting the whole storage, a sequence view's bytes
    /// covered by the birth storage — is
    /// [`Self::foreign_span`]'s check, not this one's.
    /// [`Self::target_birth`] for the foreign view: an
    /// element block has no birth type (its storage is the
    /// element model's flat sequence, which `target_birth`
    /// leaves to that model), but a foreign access over it —
    /// a word load over a buffer's bytes — is denominated
    /// by the same array the byte view prices the block by
    /// (see `elem_block_byte_view_ty`): the block's elements
    /// are its storage. A block that pricing does not judge
    /// keeps the decline.
    fn foreign_target_birth<'t>(
        &self,
        frames: &[Frame],
        target: &'t Resolved,
    ) -> Option<(Ty, &'t [RefProj])> {
        if let Some(pair) = self.target_birth(frames, target) {
            return Some(pair);
        }
        // A value-carried fat reference (a `&str` or
        // `&[u8]` argument's data, carried as the value
        // itself rather than as a place) has no birth
        // type from its target, but its base value's own
        // form denominates it when the base is a tuple of
        // plain byte scalars: the byte array of the
        // tuple's length, the same denomination an
        // element block of plain byte scalars takes (see
        // `foreign_elem_block_birth`). An aggregate-wrapped
        // unit is an element in its own right and keeps
        // the decline, as there.
        if let Resolved::Value(value, projection) = target {
            let Value::FatRef { base, .. } = value else {
                return None;
            };
            if let Some(birth) = Self::byte_tuple_birth(base) {
                return Some((birth, projection.as_slice()));
            }
            return None;
        }
        let Resolved::Alloc { id, projection } = target else {
            return None;
        };
        if !self.is_elem_block(*id) {
            return None;
        }
        let base = self.alloc_value(*id)?;
        // Only a recorded denomination prices the block
        // here: the foreign view composes whole values
        // through the birth, and a reading of the stored
        // values is not a denomination (a wider element
        // stored with a small value is indistinguishable
        // from a byte), so an unrecorded block keeps the
        // decline the ordinary paths answer.
        let birth = self.elem_block_byte_view_ty(*id, &base)?;
        Some((birth, projection.as_slice()))
    }

    /// The byte-view birth of an element block's stored
    /// sequence: the element-array pricing the byte view
    /// itself keeps (`elem_block_byte_view_ty`), which
    /// denominates the block from its records — the layout
    /// the allocator created it with (recorded by the
    /// allocator shim; see `Builtin::RustAlloc`), a width a
    /// pointer offset denominated it by, and the stored
    /// elements' corroboration at that width. A block no
    /// record denominates keeps the decline: the stored
    /// values alone do not denominate a block, since a
    /// wider element stored with a small value is
    /// indistinguishable from a byte.
    fn foreign_elem_block_birth(&self, id: u64, base: &Value) -> Option<Ty> {
        if let Some(ty) = self.elem_block_byte_view_ty(id, base) {
            return Some(ty);
        }
        let Value::Tuple(items) = base else {
            return None;
        };
        if items.is_empty() || !items.iter().all(Self::byte_like_unit) {
            return None;
        }
        if !items.iter().all(|item| {
            matches!(
                item,
                Value::Uint(_) | Value::Int(_) | Value::Bool(_)
            )
        }) {
            return None;
        }        // The byte-like reading of the stored units is a
        // value judgement, not a type judgement: a wider
        // element whose payload happens to fit in a byte
        // passes the same shape check as a stored byte when
        // the element is stored in its one-field aggregate
        // form (a collect-built Vec buffer of one-field
        // structs over u32, payloads all small: the shaped
        // load a raw-pointer element read lowers to then
        // composed its scalar from the neighbouring
        // elements priced as bytes). No record on the block
        // corroborates either reading -- the allocation
        // record carries the allocator's carve, not the
        // element layout -- so the units' own forms are the
        // evidence that decides: the birth stands only for
        // units stored as plain scalars, the form byte
        // storage's elements take. An aggregate-wrapped
        // unit is an element in its own right, however small
        // its payload, and the block declines, so its loads
        // keep the typed read that serves them. (A block of
        // plain wider scalars -- a collected Vec<u32> --
        // is indistinguishable in form from byte storage
        // and keeps the birth: a recorded remainder, priced
        // as the byte stream its form names.)

        Some(Ty::Array(
            Box::new(Ty::Uint(UintTy::U8)),
            items.len() as u64,
        ))
    }

    /// The byte-array birth a tuple of plain byte scalars
    /// denominates: the array of the tuple's length over
    /// `u8`. The units must be plain scalars in byte
    /// range -- the form byte storage's elements take;
    /// an aggregate-wrapped unit, however small its
    /// payload, is an element in its own right and
    /// denominates nothing here (the judgement
    /// `foreign_elem_block_birth` makes for element
    /// blocks, applied to a value-carried base).
    fn byte_tuple_birth(base: &Value) -> Option<Ty> {
        let Value::Tuple(items) = base else {
            return None;
        };
        if items.is_empty() || !items.iter().all(Self::byte_like_unit) {
            return None;
        }
        if !items.iter().all(|item| {
            matches!(
                item,
                Value::Uint(_) | Value::Int(_) | Value::Bool(_)
            )
        }) {
            return None;
        }
        Some(Ty::Array(
            Box::new(Ty::Uint(UintTy::U8)),
            items.len() as u64,
        ))
    }

    /// A stored unit in byte form: a byte-valued scalar, or
    /// a one-field wrapper over one (the unit test
    /// `shaped_bits_from_elements` applies to a block's
    /// first element).
    fn byte_like_unit(value: &Value) -> bool {
        match value {
            Value::Uint(b) => *b <= 0xFF,
            Value::Int(b) => (-128..=255).contains(b),
            Value::Enum { fields, .. } if fields.len() == 1 => {
                Self::byte_like_unit(&fields[0])
            }
            _ => false,
        }
    }

    /// Whether the type is a scalar newtype: an ADT with
    /// a single variant of a single field whose own layout
    /// is a scalar. The value model stores such a type as
    /// the leaf itself (see `field_byte_layout`), never as
    /// a wrapped aggregate, so a byte construction for it
    /// would not be the value the ordinary paths hold.
    fn scalar_newtype_layout(&self, ty: &Ty) -> bool {
        let Ty::Adt(name) = ty else {
            return false;
        };
        let key = self
            .adt_instance_key(name)
            .unwrap_or_else(|| name.clone());
        let Some(rows) = self.program().adt_field_layouts.get(&key)
        else {
            return false;
        };
        if rows.len() != 1 || rows[0].len() != 1 {
            return false;
        }
        let Some(tag) = self.adt_field_tag(&key, 0, 0) else {
            return false;
        };
        matches!(
            self.byte_layout_of_tag(&tag),
            Some(ByteLayout::Scalar(_))
        )
    }

    fn foreign_birth_ty(
        &self,
        frames: &[Frame],
        target: &Resolved,
        access_root: &Ty,
    ) -> Option<Ty> {
        let (birth, projection) = self.foreign_target_birth(frames, target)?;
        let birth = self.foreign_instance_ty(&birth);
        if projection.iter().any(|s| {
            matches!(s, RefProj::ByteOffset(_) | RefProj::VecLen)
        }) {
            return None;
        }
        // The same type on both sides is the ordinary path's
        // own access, not a view over the storage.
        if access_root == &birth {
            return None;
        }
        // A value-carried target read through a scalar
        // newtype (see `scalar_newtype_layout`) is the
        // ordinary path's own access too: the value model
        // stores such a type as the scalar leaf itself, so
        // a value constructed from the carried bytes would
        // be the wrapped aggregate -- a form the consumer
        // holds nowhere else, and the two-byte literal scan
        // over a carried string answers wrong through it.
        // The carried base's byte denomination exists for
        // the wide accesses the ordinary path cannot price
        // (a vector load over a string's data); a scalar
        // newtype's read declines here, as it did before
        // value targets had a birth at all.
        if matches!(target, Resolved::Value(..))
            && self.scalar_newtype_layout(access_root)
        {
            return None;
        }
        match (access_root, &birth) {
            (Ty::Adt(access_name), Ty::Adt(birth_name)) => {
                if !self.program().adt_layouts.contains_key(access_name)
                    || !self.program().adt_layouts.contains_key(birth_name)
                {
                    return None;
                }
            }
            // A sequence root on both sides (see the section
            // comment): the birth side is the sized array the
            // storage was born as — a slice is never storage's
            // own type — and its bytes must be extractable.
            (Ty::Array(..) | Ty::Slice(_), Ty::Array(..)) => {
                self.byte_layout_of_ty(&birth)?;
            }
            // A typed aggregate read out of byte storage (the
            // byte-form `ptr::read` shape): the accessing root
            // is an ADT with a recorded layout, the birth
            // storage a byte array whose bytes are extractable.
            // The extent agreement — the access must fit inside
            // the storage — is `foreign_span`'s check, as for
            // the pairs above.
            (Ty::Adt(access_name), Ty::Array(..)) => {
                if !self.program().adt_layouts.contains_key(access_name) {
                    return None;
                }
                self.byte_layout_of_ty(&birth)?;
            }
            // A tuple read out of byte storage, the same shape
            // with the tuple's recorded field spans as the
            // construction (see `construct_from_bytes`).
            (Ty::Tuple(_), Ty::Array(..)) => {
                self.byte_layout_of_ty(&birth)?;
            }
            _ => return None,
        }
        Some(birth)
    }

    /// The byte span (offset, size) a root-relative projection
    /// denotes within the storage of a value of type `root_ty`,
    /// priced through the recorded field layouts — the foreign
    /// view's addressing (see the section comment). A field
    /// step prices through the instance's recorded layout row
    /// for the variant the walk is inside; a union field step
    /// adds nothing (every field starts at the union's base)
    /// and takes the field's recorded span as the size. `None`
    /// when a step's offset the recorded layouts do not
    /// determine (a tuple step, an unrecorded field type on
    /// the way in, an index into a non-array).
    fn access_span(
        &self,
        root_ty: &Ty,
        projection: &[RefProj],
        root_extent: usize,
    ) -> Option<(usize, usize)> {
        let mut ty: Option<Ty> = Some(root_ty.clone());
        let mut off: usize = 0;
        let mut size: usize = root_extent;
        let mut variant: usize = 0;
        for (n, step) in projection.iter().enumerate() {
            let last = n + 1 == projection.len();
            match step {
                RefProj::Field(i) | RefProj::UnionField { idx: i, .. } => {
                    let cur = ty.as_ref()?;
                    let Ty::Adt(name) = cur else {
                        return None;
                    };
                    // A field step into a union prices as a
                    // union field step however the projection
                    // spells it: a stored projection records a
                    // plain field step when the place was formed
                    // through a body that projects the union's
                    // field as a field (a `MaybeUninit` payload
                    // pointer formed by `as_ptr`), and the
                    // storage fact is the same.
                    let union = matches!(step, RefProj::UnionField { .. })
                        || self.adt_is_union(name)
                        || self.adt_is_union(
                            name.split('<').next().unwrap_or(name),
                        );
                    let (fo, fs) = if union {
                        // A union's fields all start at its
                        // base; a field's span is its own size.
                        // The recorded layout row says so when
                        // the instance has one; a union instance
                        // that appears only as another ADT's
                        // field may have none, and then the
                        // field's declared type sizes it.
                        match self
                            .program()
                            .adt_field_layouts
                            .get(name)
                            .and_then(|rows| rows.first())
                            .and_then(|row| row.get(*i))
                        {
                            Some(&(fo, fs)) => (fo, fs),
                            None => {
                                // The field-type table is keyed
                                // by definition name, so an
                                // instance-named parent retries
                                // under its definition's name.
                                let fty = self
                                    .instance_field_ty(name, cur, 0, *i)
                                    .or_else(|| {
                                        let base = name
                                            .split('<')
                                            .next()
                                            .unwrap_or(name);
                                        self.instance_field_ty(
                                            base,
                                            &Ty::Adt(base.to_string()),
                                            0,
                                            *i,
                                        )
                                    })?;
                                (0, self.ty_size(&fty)?)
                            }
                        }
                    } else {
                        let rows =
                            self.program().adt_field_layouts.get(name)?;
                        let row = rows.get(variant)?;
                        *row.get(*i)?
                    };
                    off = off.checked_add(usize::try_from(fo).ok()?)?;
                    size = usize::try_from(fs).ok()?;
                    if !last {
                        ty = Some(self.instance_field_ty(
                            name,
                            cur,
                            if union { 0 } else { variant },
                            *i,
                        )?);
                        variant = 0;
                    }
                }
                RefProj::Downcast(v) => {
                    variant = *v as usize;
                }
                RefProj::Index(k) => {
                    let cur = ty.as_ref()?;
                    let (es, elem) = match cur {
                        Ty::Array(elem, _) | Ty::Slice(elem) => {
                            let es =
                                usize::try_from(self.ty_size(elem)?).ok()?;
                            (es, Some((**elem).clone()))
                        }
                        Ty::Adt(name) => {
                            // The span pricing over a
                            // collection's own value serves
                            // the MIR-sysroot configuration,
                            // where the collection's storage
                            // is the body's own; in the
                            // default configuration the
                            // modelled value's positions are
                            // the model's own steps, which
                            // this pricing would misname.
                            if !self.program().mir_std {
                                return None;
                            }
                            // A stored projection indexes a
                            // modelled collection's elements
                            // directly (a `Vec` value's buffer
                            // positions are steps into the value
                            // itself): the element denomination
                            // is the instance's first generic
                            // argument, priced from its
                            // rendered tag, as the
                            // projection-offset walk prices it
                            // (see `sequence_elem`). The element
                            // type is a tag, not a `Ty`, so the
                            // walk cannot continue past this
                            // step: a further step declines, as
                            // the whole access did before.
                            let key = self.adt_instance_key(name)?;
                            let elem_tag = tag_sequence_elem(&key)?;
                            let (elem_size, _) = self.layout_of(elem_tag)?;
                            (usize::try_from(elem_size).ok()?, None)
                        }
                        _ => return None,
                    };
                    off = off.checked_add(k.checked_mul(es)?)?;
                    size = es;
                    if !last {
                        ty = elem;
                    }
                }
                RefProj::Subslice { offset, len } => {
                    // A sub-slice step windows the sequence
                    // the walk is inside: the window starts
                    // `offset` elements in and spans `len`
                    // elements, and the walk continues over
                    // the window as a slice of the same
                    // element.
                    let cur = ty.as_ref()?;
                    let elem = match cur {
                        Ty::Array(elem, _) | Ty::Slice(elem) => {
                            (**elem).clone()
                        }
                        _ => return None,
                    };
                    let es = usize::try_from(self.ty_size(&elem)?).ok()?;
                    off = off.checked_add(offset.checked_mul(es)?)?;
                    size = len.checked_mul(es)?;
                    if !last {
                        ty = Some(Ty::Slice(Box::new(elem)));
                    }
                }
                RefProj::View(view) => {
                    // The recorded denomination of the
                    // dereference this access performs (see
                    // `RefProj::View`): the steps after it
                    // price through the view's type, which is
                    // the accessing type this walk prices by.
                    // A trailing record denotes the whole
                    // pointee, whose span is its own size.
                    ty = Some(view.clone());
                    variant = 0;
                    if last {
                        size = usize::try_from(self.ty_size(view)?).ok()?;
                    }
                }
                _ => return None,
            }
        }
        Some((off, size))
    }

    /// The byte span a foreign access denotes, split at the
    /// access's own dereference: the target's projection is
    /// the reference's stored prefix (formed when the
    /// reference was created) followed by the steps the
    /// access's place adds past its dereference (formed
    /// against the accessing type). The tail prices over the
    /// accessing type. When the stored projection is exactly
    /// the tail, the whole projection prices over the
    /// accessing type. When it carries a prefix beyond the
    /// tail, the prefix prices over the birth type — the
    /// steps a stored reference carries were formed against
    /// the type of the place that created it, which for an
    /// ordinary borrow is the birth type — and the access
    /// must fit inside the birth storage from the prefix's
    /// position. A
    /// denomination step (`RefProj::View`) in the projection
    /// keeps the decline for the prefix case: the steps
    /// around it were formed against the view's type, whose
    /// pricing the birth walk cannot reproduce, so such
    /// accesses (a reference extracted from a transmuted view
    /// and used elsewhere) keep the ordinary structural
    /// path. The exception is a trailing denomination step
    /// naming the accessing type itself, which contributes
    /// no offset and names the access's own extent (see the
    /// prefix case below).
    /// For a reference to the storage root itself the prefix
    /// is empty and the tail is the whole projection.
    fn foreign_span(
        &self,
        frames: &[Frame],
        body: &Body,
        target: &Resolved,
        access_root: &Ty,
        birth: &Ty,
        place: &Place,
    ) -> Option<(usize, usize)> {
        let projection: &[RefProj] = match target {
            Resolved::Place { projection, .. }
            | Resolved::Static { projection, .. }
            | Resolved::Alloc { projection, .. }
            | Resolved::Value(_, projection) => projection,
        };
        let tail_len = place
            .projection
            .iter()
            .rposition(|e| matches!(e, ProjectionElem::Deref))
            .map(|p| place.projection.len() - p - 1)?;
        // A denomination step the target recorded at its
        // dereference (see `RefProj::View`) is not a step of
        // the tail: it names the type the tail prices
        // through, which is the accessing type this span
        // prices by (see the `View` arm of `access_span`).
        let step_count = projection
            .iter()
            .filter(|s| !matches!(s, RefProj::View(_)))
            .count();
        if step_count < tail_len {
            return None;
        }
        if step_count > tail_len {
            // The stored projection carries steps past the
            // access's own tail: a prefix formed against the
            // birth type when the reference was created (an
            // element step into the birth array, a field step
            // into the birth aggregate — a `MaybeUninit`'s
            // payload field, say). The prefix prices through
            // the birth type's layouts, the tail through the
            // accessing type, and the access must fit inside
            // the birth storage from the prefix's position. A
            // denomination step (`RefProj::View`) in the
            // projection keeps the decline: the steps around
            // it were formed against the view's type, whose
            // pricing the birth walk cannot reproduce. The
            // one exception is a trailing denomination step
            // naming the accessing type itself: a pointer
            // formed at a position inside the birth storage
            // and cast to the type this access dereferences
            // (an array element pointer cast to the vector
            // type a load reads through, the `_mm256_load`
            // shape) records exactly that step last, and it
            // contributes no offset of its own -- the steps
            // before it price through the birth type, and
            // the pointee it names is the access's own
            // extent, which the fit check below prices.
            if projection.iter().enumerate().any(|(i, step)| {
                matches!(step, RefProj::View(view) if !(i + 1 == projection.len() && view == access_root))
            }) {
                return None;
            }
            if !matches!(access_root, Ty::Adt(_) | Ty::Tuple(_)) {
                return None;
            }
            let birth_size = usize::try_from(self.ty_size(birth)?).ok()?;
            let split = projection.len() - tail_len;
            let (off_prefix, _) =
                self.access_span(birth, &projection[..split], birth_size)?;
            let access_extent =
                usize::try_from(self.ty_size_full(access_root)?).ok()?;
            let (off_tail, size) = self.access_span(
                access_root,
                &projection[split..],
                access_extent,
            )?;
            let off = off_prefix.checked_add(off_tail)?;
            if off.checked_add(size)? > birth_size {
                return None;
            }
            return Some((off, size));
        }
        let birth_size = usize::try_from(self.ty_size(birth)?).ok()?;
        // The extent of the storage the accessing root ranges
        // over, and the agreement it keeps with the birth
        // storage: an ADT view denotes the whole storage, so
        // the two sizes are equal; a sequence view denotes its
        // elements' bytes — an array's own size, a slice's fat
        // length times its element size — which the birth
        // storage must cover (a cast may regroup a prefix of
        // the storage it points into).
        let access_extent = match access_root {
            Ty::Adt(name) => {
                let size =
                    usize::try_from(self.program().adt_layouts.get(name)?.0)
                        .ok()?;
                if size != birth_size {
                    return None;
                }
                size
            }
            Ty::Array(..) => {
                let size = usize::try_from(self.ty_size(access_root)?).ok()?;
                if size > birth_size {
                    return None;
                }
                size
            }
            Ty::Tuple(_) => {
                let size =
                    usize::try_from(self.ty_size_full(access_root)?).ok()?;
                if size > birth_size {
                    return None;
                }
                size
            }
            Ty::Slice(elem) => {
                let fat_len = self.fat_prefix_deref_len(frames, body, place)?;
                let elem_size = usize::try_from(self.ty_size(elem)?).ok()?;
                let size = usize::try_from(fat_len)
                    .ok()?
                    .checked_mul(elem_size)?;
                if size > birth_size {
                    return None;
                }
                size
            }
            _ => return None,
        };
        let (off, size) = self.access_span(access_root, projection, access_extent)?;
        if off.checked_add(size)? > access_extent {
            return None;
        }
        Some((off, size))
    }

    /// One byte of a value's storage, for the foreign view
    /// (see [`Self::storage_byte`]): a definite byte, an
    /// indeterminate (padding) byte, or a byte of storage
    /// never written. `None` when the layout cannot judge the
    /// position at all.
    fn foreign_byte(
        &self,
        value: &Value,
        layout: &ByteLayout,
        pos: usize,
    ) -> Option<ForeignByte> {
        match self.storage_byte(value, layout, pos)? {
            Ok(StorageByte::Byte(b)) => Some(ForeignByte::Byte(b)),
            Ok(StorageByte::Padding) => Some(ForeignByte::Padding),
            Err(ByteVerdict::Uninit) => Some(ForeignByte::Uninit),
            Err(_) => None,
        }
    }

    /// The byte image of a complete value of type `ty` being
    /// written through a foreign view: per position, the
    /// definite byte the value's storage holds there, or
    /// `None` for a position the value does not determine
    /// (its padding, which a write leaves as it lies). The
    /// whole image is `None` (the access declines) when any
    /// position's byte the value leaves uninitialised or the
    /// layout cannot judge — a partial image spliced into
    /// foreign storage would invent bytes. A niche-encoded
    /// enum value in a niche variant has no field bytes to
    /// extract: its image is the niche scalar's own pattern
    /// at the recorded offset, padding elsewhere; the same
    /// holds for the scalar form such a value flattens to.
    /// The address word of an allocation-rooted pointer
    /// value, peeling one-field wrappers: the target's
    /// address from the allocation registry walk alone
    /// (see the caller in `written_value_bytes` for why
    /// this price is sound for allocation roots while
    /// the frameless pricing declines it). `None` for
    /// any other root, or a target the walk cannot
    /// denominate.
    fn alloc_pointer_bits(&self, value: &Value) -> Option<u128> {
        let mut cur = value;
        loop {
            match cur {
                Value::Ref(target) => {
                    if !matches!(target, RefTarget::Alloc { .. }) {
                        return None;
                    }
                    let addr = self.target_address(&[], target, None)?;
                    return Some(u128::from(addr));
                }
                Value::Enum { fields, .. } if fields.len() == 1 => {
                    cur = &fields[0];
                }
                Value::Tuple(items) if items.len() == 1 => {
                    cur = &items[0];
                }
                _ => return None,
            }
        }
    }

    fn written_value_bytes(
        &self,
        value: &Value,
        ty: &Ty,
        size: usize,
    ) -> Option<Vec<Option<u8>>> {
        // A pointer value written as a whole word of bytes
        // (a MaybeUninit chunk read out of a pointer field
        // and written into another value's storage by the
        // generic swap bodies): the chunk's declared type
        // denominates the word as bytes, but the value the
        // chunk carries is the field's pointer, whose bytes
        // are its address's -- the same price the pointer
        // arms of the byte layouts give it. The guards in
        // pointer_scalar_bits (no place roots, no interior
        // projections, no identity prices) keep every
        // pointer whose address does not denote its
        // pointee out of this arm.
        if size == 8 {
            if let Some(bits) = self.pointer_scalar_bits(value, ByteScalar::Ptr) {
                return Some(
                    bits.to_le_bytes()[..size]
                        .iter()
                        .map(|b| Some(*b))
                        .collect(),
                );
            }
            // An allocation-rooted pointer whose interior
            // projection the frameless pricing above
            // declines: an allocation is not frame state,
            // and the registry walk denominates the
            // projection in the allocation's own storage
            // shape -- the same price the framed address
            // resolution gives the pointer (a table's
            // control pointer into its bucket allocation
            // is the measured shape). The interned-identity
            // fallback is not used: the word must name the
            // allocation's storage, never the pointer
            // itself.
            if let Some(bits) = self.alloc_pointer_bits(value) {
                return Some(
                    bits.to_le_bytes()[..size]
                        .iter()
                        .map(|b| Some(*b))
                        .collect(),
                );
            }
            // The same verbatim-word case for the word
            // scalars: a chunk read out of a word field
            // (a table's counters, say) carries the field's
            // integer or float value, and its bytes are the
            // value's bits in the word the chunk spans.
            let word_bits: Option<u128> = match value {
                Value::Uint(bits) => Some(*bits),
                Value::Int(bits) => Some(*bits as u128),
                Value::Float(f) => Some(u128::from(f.to_bits())),
                _ => None,
            };
            if let Some(bits) = word_bits {
                return Some(
                    bits.to_le_bytes()[..size]
                        .iter()
                        .map(|b| Some(*b))
                        .collect(),
                );
            }
        }
        if let Ty::Adt(name) = ty {
            if let Some(niche) = self.program().adt_niches.get(name) {
                let scalar = match value {
                    Value::Enum { variant, .. }
                        if *variant != niche.untagged_variant
                            && (niche.niche_variants.0..=niche.niche_variants.1)
                                .contains(variant) =>
                    {
                        Some(
                            niche.niche_start
                                + u128::from(variant - niche.niche_variants.0),
                        )
                    }
                    Value::Uint(bits) => Some(*bits),
                    Value::Int(bits) => Some(*bits as u128),
                    _ => None,
                };
                if let Some(scalar) = scalar {
                    let width = usize::try_from(niche.tag_bits / 8).ok()?;
                    let off = usize::try_from(niche.niche_offset).ok()?;
                    if off + width > size {
                        return None;
                    }
                    // The bare-word image is the whole value
                    // only when there is no payload: a scalar
                    // spelling of the type, or a variant with
                    // no fields. An enum value carrying fields
                    // has its payload at the fields' own spans
                    // in the image, and returning the word
                    // alone would drop those bytes -- a later
                    // construction from the image then reads
                    // the fields back uninitialised. Such a
                    // value falls through to the general walk
                    // below, which prices the payload field by
                    // field and answers the niche window with
                    // this same encoding.
                    let fieldless = match value {
                        Value::Enum { fields, .. } => fields.is_empty(),
                        _ => true,
                    };
                    if fieldless {
                        let mut bytes = vec![None; size];
                        for i in 0..width {
                            bytes[off + i] = Some((scalar >> (8 * i)) as u8);
                        }
                        return Some(bytes);
                    }
                }
            }
        }
        // A `MaybeUninit` value extracts through its
        // payload: the union adds no representation of its
        // own, so both forms the value circulates in -- the
        // canonical union form, whose one field is the
        // payload, and the payload's own form (see
        // `construct_from_bytes`) -- hold the payload's
        // bytes. A byte-form union value keeps the union's
        // own walk below.
        if is_maybe_uninit_ty(ty) {
            if let Some(payload) = Self::maybe_uninit_payload_ty(ty) {
                match value {
                    Value::Enum { fields, .. } if fields.len() == 1 => {
                        return self.written_value_bytes(
                            &fields[0],
                            &payload,
                            size,
                        );
                    }
                    Value::Enum { .. } | Value::UnionBytes { .. } => {}
                    _ => {
                        return self.written_value_bytes(value, &payload, size);
                    }
                }
            }
        }
        let layout = self.byte_layout_of_ty(ty)?;
        let mut bytes = Vec::with_capacity(size);
        for pos in 0..size {
            match self.foreign_byte(value, &layout, pos)? {
                ForeignByte::Byte(b) => bytes.push(Some(b)),
                ForeignByte::Padding => bytes.push(None),
                ForeignByte::Uninit => {
                    return None;
                }
            }
        }
        Some(bytes)
    }

    /// Construct the value of type `ty` whose storage bytes
    /// are `bytes` (the foreign view's read): a definite byte
    /// per position, `None` where the source storage held
    /// padding there. `None` (the access declines) when the
    /// type's value cannot be built from bytes here — a
    /// pointer, or a byte the construction cannot judge. An
    /// ADT value is
    /// built by splicing the bytes into an uninitialised
    /// skeleton of the type, so an enum's tag bytes re-form
    /// the skeleton at the variant they name, carrying the
    /// already-spliced payload bytes across; a niche-encoded
    /// enum whose niche window holds a niche variant's
    /// pattern is that variant's value directly.
    pub(crate) fn construct_from_bytes(
        &self,
        ty: &Ty,
        bytes: &[Option<u8>],
    ) -> Option<Value> {
        // A `MaybeUninit` value in storage form is the
        // payload itself (see `normalize_for_ty`): the union
        // adds no representation of its own, so the value the
        // bytes construct is the payload's value.
        if is_maybe_uninit_ty(ty) {
            if let Some(payload) = Self::maybe_uninit_payload_ty(ty) {
                return self.construct_from_bytes(&payload, bytes);
            }
        }
        match ty {
            Ty::Bool | Ty::Int(_) | Ty::Uint(_) | Ty::Float(_) => {
                let mut bits: u128 = 0;
                for (i, b) in bytes.iter().enumerate() {
                    bits |= u128::from((*b)?) << (8 * i);
                }
                let shape = match ty {
                    Ty::Bool => ScalarShape::Bool,
                    Ty::Int(t) => ScalarShape::Int {
                        bits: t.bits(),
                        signed: true,
                    },
                    Ty::Uint(t) => ScalarShape::Int {
                        bits: t.bits(),
                        signed: false,
                    },
                    Ty::Float(t) => ScalarShape::Float { bits: t.bits() },
                    _ => unreachable!(),
                };
                self.construct_scalar(bits, &shape).ok()
            }
            Ty::Array(elem, n) => {
                let count = usize::try_from(*n).ok()?;
                let es = usize::try_from(self.ty_size(elem)?).ok()?;
                let mut items = Vec::with_capacity(count);
                for i in 0..count {
                    let slice = bytes.get(i * es..(i + 1) * es)?;
                    items.push(self.construct_from_bytes(elem, slice)?);
                }
                Some(Value::Tuple(items))
            }
            Ty::Tuple(ts) => {
                // A tuple's fields sit at the declaration-order
                // layout the value model stores them in (see
                // `tuple_layout`); each field's span constructs
                // recursively, as an array's elements do.
                let (spans, _total) = self.tuple_layout(ts)?;
                let mut items = Vec::with_capacity(ts.len());
                for (field, &(off, size)) in ts.iter().zip(spans.iter()) {
                    let off = usize::try_from(off).ok()?;
                    let size = usize::try_from(size).ok()?;
                    let slice = bytes.get(off..off + size)?;
                    items.push(self.construct_from_bytes(field, slice)?);
                }
                Some(Value::Tuple(items))
            }
            Ty::Adt(name) => {
                // The variant the byte splice below starts
                // from: variant 0, except for a niche-encoded
                // enum whose niche window is judged and holds
                // no niche variant's pattern -- that value is
                // the untagged variant, and its payload bytes
                // must splice into that variant's skeleton (a
                // niche enum has no tag bytes to re-form a
                // variant-0 skeleton at the untagged variant,
                // so the payload spliced nowhere and the value
                // read back as the niche variant).
                let mut skeleton_variant = 0;
                if let Some(niche) = self.program().adt_niches.get(name) {
                    let width = usize::try_from(niche.tag_bits / 8).ok()?;
                    let off = usize::try_from(niche.niche_offset).ok()?;
                    let mut bits: u128 = 0;
                    let mut judged = true;
                    for i in 0..width {
                        match bytes.get(off + i) {
                            Some(Some(b)) => bits |= u128::from(*b) << (8 * i),
                            _ => {
                                judged = false;
                                break;
                            }
                        }
                    }
                    if judged
                        && bits >= niche.niche_start
                        && bits - niche.niche_start
                            <= u128::from(
                                niche.niche_variants.1 - niche.niche_variants.0,
                            )
                    {
                        let variant = niche.niche_variants.0
                            + u32::try_from(bits - niche.niche_start).ok()?;
                        // The niche word names the variant;
                        // the variant's payload still lives in
                        // the byte image at the recorded field
                        // spans, so the fields are constructed
                        // from those spans exactly as the
                        // untagged variant's skeleton is filled
                        // below. A field whose span the image
                        // does not cover, whose type the
                        // conversion did not record, or whose
                        // own construction declines keeps the
                        // uninitialised marker.
                        let rows = self
                            .program()
                            .adt_field_layouts
                            .get(name)
                            .and_then(|rows| rows.get(variant as usize));
                        let tys = crate::interp::project::adt_field_tys_of(
                            self.program(),
                            name,
                        )
                        .and_then(|variants| variants.get(variant as usize));
                        let fields: Vec<Value> = match rows {
                            Some(row) => row
                                .iter()
                                .enumerate()
                                .map(|(i, &(off, size))| {
                                    let fty = tys
                                        .and_then(|tys| tys.get(i))
                                        .and_then(|t| t.as_ref());
                                    let span = (|| {
                                        let off = usize::try_from(off).ok()?;
                                        let size = usize::try_from(size).ok()?;
                                        bytes.get(off..off + size)
                                    })();
                                    match (fty, span) {
                                        (Some(fty), Some(span)) => self
                                            .construct_from_bytes(fty, span)
                                            .unwrap_or(Value::Uninit),
                                        _ => Value::Uninit,
                                    }
                                })
                                .collect(),
                            None => Vec::new(),
                        };
                        return Some(Value::Enum { variant, fields });
                    }
                    if judged {
                        skeleton_variant = niche.untagged_variant;
                    }
                }
                // A directly tagged enum whose tag bytes the
                // image fully determines starts from the
                // variant the tag names. The byte-at-a-time
                // splice below re-forms a variant only when
                // every intermediate tag pattern names one,
                // which a multi-byte tag's first byte need
                // not: a discriminant of 256 spliced over a
                // skeleton at discriminant 1 passes through
                // 0, which names no variant, and the
                // construction declines. With the skeleton
                // already at the named variant, the tag
                // bytes splice as the no-ops they are and
                // the payload bytes land in that variant's
                // own fields.
                if let Some(tag) = self.program().adt_tag_layouts.get(name) {
                    let off = usize::try_from(tag.offset).ok()?;
                    let size = usize::try_from(tag.size).ok()?;
                    if size > 0 && size <= 16 {
                        let mut bits: u128 = 0;
                        let mut judged = true;
                        for i in 0..size {
                            match bytes.get(off + i) {
                                Some(Some(b)) => {
                                    bits |= u128::from(*b) << (8 * i);
                                }
                                _ => {
                                    judged = false;
                                    break;
                                }
                            }
                        }
                        if judged {
                            let mask: u128 = if size >= 16 {
                                u128::MAX
                            } else {
                                (1u128 << (8 * size)) - 1
                            };
                            if let Some(v) = tag
                                .discriminants
                                .iter()
                                .position(|d| d & mask == bits)
                            {
                                skeleton_variant = u32::try_from(v).ok()?;
                            }
                        }
                    }
                }
                let rows = self.program().adt_field_layouts.get(name)?;
                let row0 = rows
                    .get(skeleton_variant as usize)
                    .or_else(|| rows.first())?;
                let mut skeleton = Value::Enum {
                    variant: skeleton_variant,
                    fields: vec![Value::Uninit; row0.len()],
                };
                let layout = ByteLayout::Adt(name.clone());
                for (pos, b) in bytes.iter().enumerate() {
                    let Some(b) = b else {
                        continue;
                    };
                    match self.splice_storage_byte(&mut skeleton, &layout, pos, *b)? {
                        Ok(()) => {}
                        Err(ByteVerdict::Padding(_)) => {}
                        Err(_) => return None,
                    }
                }
                Some(skeleton)
            }
            _ => None,
        }
    }

    /// The current root value of a resolved target, cloned;
    /// `None` when the target holds no storage the foreign
    /// view may move (a value target, a missing local, an
    /// unseeded static, a freed allocation) — the access
    /// declines and the ordinary path judges the target.
    fn target_root_value(&self, frames: &[Frame], target: &Resolved) -> Option<Value> {
        match target {
            Resolved::Place {
                frame_pos, local, ..
            } => self.local_value_opt(frames.get(*frame_pos)?, *local),
            Resolved::Static { name, .. } => self.static_value(name).ok(),
            Resolved::Alloc { id, .. } => self.alloc_base(*id).ok(),
            Resolved::Value(..) => None,
        }
    }

    /// Run `f` over the target's current root value,
    /// borrowed from the handle table when the root is
    /// held there (a place local or an allocation), so a
    /// byte read or a form inspection over a large root
    /// does not clone the whole value the way
    /// [`Self::target_root_value`] does; a root held
    /// anywhere else is materialised once, as there.
    /// `None` under the same conditions as
    /// `target_root_value`, or when `f` declines.
    fn with_target_root_value<R>(
        &self,
        frames: &[Frame],
        target: &Resolved,
        f: impl FnOnce(&Value) -> Option<R>,
    ) -> Option<R> {
        match target {
            Resolved::Place {
                frame_pos, local, ..
            } => {
                let frame = frames.get(*frame_pos)?;
                {
                    let handles = self.local_handles.borrow();
                    if let Some(value) =
                        handles.get(&(frame.id, *local))
                    {
                        return f(value);
                    }
                }
                let value = self.local_value_opt(frame, *local)?;
                f(&value)
            }
            Resolved::Static { name, .. } => {
                let value = self.static_value(name).ok()?;
                f(&value)
            }
            Resolved::Alloc { id, .. } => {
                {
                    let handles = self.alloc_handles.borrow();
                    if let Some(value) = handles.get(id) {
                        return f(value);
                    }
                }
                let value = self.alloc_base(*id).ok()?;
                f(&value)
            }
            Resolved::Value(..) => None,
        }
    }

    /// Store `value` as the root value of a resolved target;
    /// `None` under the same conditions as
    /// [`Self::target_root_value`].
    fn store_target_root(
        &self,
        frames: &mut Vec<Frame>,
        target: &Resolved,
        value: Value,
    ) -> Option<InterpResult<()>> {
        match target {
            Resolved::Place {
                frame_pos, local, ..
            } => {
                let frame = frames.get(*frame_pos)?;
                Some(self.store_local(frames, frame, *local, value))
            }
            Resolved::Static { name, .. } => {
                if self.static_value(name).is_err() {
                    return None;
                }
                self.store_static_value(name, value);
                Some(Ok(()))
            }
            Resolved::Alloc { id, .. } => {
                if self.alloc_entry(*id).is_none() {
                    return None;
                }
                self.store_alloc_value(frames, *id, value);
                Some(Ok(()))
            }
            Resolved::Value(..) => None,
        }
    }

    /// The accessing root type of a place, for the foreign
    /// view: the pointee type the place's last dereference
    /// denotes, walked from the place's local with the same
    /// steps [`Self::resolved_root_ty`] takes, plus the union
    /// field step that walk cannot price (a union field's
    /// declared type is its field type at variant 0). `None`
    /// when the walk meets a step it cannot type.
    fn foreign_access_root(&self, body: &Body, place: &Place) -> Option<Ty> {
        self.foreign_place_walk(body, place)
            .map(|(root, _)| self.foreign_body_instance_ty(body, &root))
    }

    /// [`Self::foreign_instance_ty`] resolved through the
    /// executing body first: the body's own types name the
    /// instance its places denote (see
    /// `ir::Body::adt_instance_names`), which decides the
    /// bare names the program-wide reading finds ambiguous —
    /// a generic wrapper instantiated at two widths in one
    /// program, `Unaligned<u32>` beside `Unaligned<u64>`,
    /// resolves to the instance the executing body denotes.
    /// A name the body does not decide keeps the
    /// program-wide reading.
    fn foreign_body_instance_ty(&self, body: &Body, ty: &Ty) -> Ty {
        // The per-body resolution names the instance a
        // body's own locals denote. It engages in two
        // cases. The reinterpretation wrappers
        // (`ptr::Unaligned`, `mem::MaybeUninit`) denote
        // their parameter in every configuration: their
        // bodies are the load/store machinery itself, and
        // a wrapper place read through any other instance
        // is the wrong access. Any other ADT engages only
        // in the MIR-sysroot configuration, where the
        // bodies executing are the real std bodies: in the
        // default configuration the same bodies can run
        // over modelled values (a drop glue over a modelled
        // collection), whose forms are the model's own, and
        // a resolution that engages the foreign view there
        // composes through a layout the value does not
        // have, so the default configuration keeps the
        // program-wide resolution for them exactly.
        if let Ty::Adt(name) = ty {
            let wrapper = matches!(
                name.rsplit("::").next(),
                Some("Unaligned" | "MaybeUninit")
            );
            if (wrapper || self.program().mir_std)
                && !self.program().adt_layouts.contains_key(name)
            {
                if let Some(instance) = body.adt_instance_names.get(name) {
                    return Ty::Adt(instance.clone());
                }
            }
        }
        self.foreign_instance_ty(ty)
    }

    /// An ADT type named by its bare definition, upgraded to
    /// the one recorded instance of that definition when the
    /// bare name itself has no recorded layout and the
    /// instance is unambiguous (see `adt_instance_key`): the
    /// byte machinery is keyed by instance, so a root type
    /// that stays a bare definition name — a generic wrapper
    /// whose generic arguments the IR types drop
    /// (`MaybeUninit`, `Unaligned`) — cannot be priced or
    /// constructed. Any other type is returned as it stands.
    fn foreign_instance_ty(&self, ty: &Ty) -> Ty {
        if let Ty::Adt(name) = ty {
            if !self.program().adt_layouts.contains_key(name) {
                if let Some(key) = self.adt_instance_key(name) {
                    return Ty::Adt(key);
                }
            }
        }
        ty.clone()
    }

    /// The declared type of the value a place denotes, for
    /// the foreign view: the full walk of
    /// [`Self::foreign_access_root`], returning the type at
    /// the end of the projection (the value the access reads
    /// or writes) alongside the accessing root type.
    /// (`place_result_ty` cannot serve here: it prices no
    /// field step into an ADT.)
    fn foreign_place_ty(&self, body: &Body, place: &Place) -> Option<Ty> {
        self.foreign_place_walk(body, place)
            .map(|(_, ty)| self.foreign_body_instance_ty(body, &ty))
    }

    /// The walk behind [`Self::foreign_access_root`] and
    /// [`Self::foreign_place_ty`]: (accessing root type,
    /// result type) of a place.
    /// The type of an ADT field for the foreign walks: the
    /// declared-type table's skeleton, upgraded to the field's
    /// full instance when the skeleton names only the generic
    /// definition (its bare name has no recorded layout) and
    /// the parent's recorded field tag names an instance that
    /// does. The byte machinery is keyed by instance, so a
    /// place whose type stays a bare definition name cannot
    /// be extracted or constructed.
    pub(crate) fn instance_field_ty(
        &self,
        parent_name: &str,
        parent: &Ty,
        variant: usize,
        field: usize,
    ) -> Option<Ty> {
        let ty = match self.adt_field_ty(parent, variant, field) {
            Some(ty) => ty,
            None => self.instance_field_ty_fallback(
                parent_name,
                parent,
                variant,
                field,
            )?,
        };
        if let Ty::Adt(name) = &ty {
            if !self.program().adt_layouts.contains_key(name) {
                if let Some(tag) = self.adt_field_tag(parent_name, variant, field) {
                    let tag = tag.trim();
                    if self.program().adt_layouts.contains_key(tag) {
                        return Some(Ty::Adt(tag.to_string()));
                    }
                }
            }
        }
        Some(ty)
    }

    /// The field type the primary record does not name
    /// for `instance_field_ty`: the converter records an
    /// instantiated ADT's generic fields under the
    /// definition alone, and a field whose type is a
    /// generic parameter under neither key. One guarded
    /// recovery, standing only on evidence that cannot
    /// name a different field: the definition's recorded
    /// field type, accepted when it is concrete (a
    /// non-ADT type, or an ADT with recorded layouts -- a
    /// bare generic ADT name is not accepted, as it names
    /// the definition where an instance is meant).
    /// Anything else keeps the decline. (The field's
    /// debug tag is deliberately NOT consulted here: a
    /// tag-named type reroutes this function's other
    /// consumers away from the structural machinery that
    /// serves them today; the span walk consults the tag
    /// through its own private source instead -- see
    /// `span_field_ty`.)
    fn instance_field_ty_fallback(
        &self,
        parent_name: &str,
        parent: &Ty,
        variant: usize,
        field: usize,
    ) -> Option<Ty> {
        let Ty::Adt(name) = parent else {
            return None;
        };
        let definition = name.split('<').next().unwrap_or(name);
        if definition != name {
            if let Some(ty) = self.adt_field_ty(
                &Ty::Adt(definition.to_string()),
                variant,
                field,
            ) {
                match &ty {
                    Ty::Adt(field_name)
                        if !self
                            .program()
                            .adt_layouts
                            .contains_key(field_name) =>
                    {
                        // A bare generic ADT name: the tag
                        // path below is the only evidence
                        // that can instantiate it.
                    }
                    _ => return Some(ty),
                }
            }
        }
        None
    }

    fn foreign_place_walk(
        &self,
        body: &Body,
        place: &Place,
    ) -> Option<(Ty, Ty)> {
        let mut ty = body.local_ty(place.local)?.clone();
        let mut root = ty.clone();
        let mut variant = 0usize;
        for elem in &place.projection {
            match (elem, &ty) {
                (ProjectionElem::Deref, Ty::Ref(inner)) => {
                    ty = (**inner).clone();
                    root = ty.clone();
                    variant = 0;
                }
                (ProjectionElem::Field(i), Ty::Tuple(ts)) => {
                    ty = ts.get(*i)?.clone();
                }
                (ProjectionElem::Field(i), Ty::Adt(name)) => {
                    let name = name.clone();
                    ty = self.instance_field_ty(&name, &ty, variant, *i)?;
                }
                (ProjectionElem::UnionField { idx, .. }, Ty::Adt(name)) => {
                    let name = name.clone();
                    ty = self.instance_field_ty(&name, &ty, 0, *idx)?;
                }
                (ProjectionElem::Index(_), Ty::Array(elem, _))
                | (ProjectionElem::Index(_), Ty::Slice(elem))
                | (ProjectionElem::ConstantIndex { .. }, Ty::Array(elem, _))
                | (ProjectionElem::ConstantIndex { .. }, Ty::Slice(elem)) => {
                    ty = (**elem).clone();
                }
                (ProjectionElem::Downcast(v), _) => {
                    variant = *v as usize;
                }
                (ProjectionElem::Subslice { .. }, Ty::Array(elem, _)) => {
                    ty = Ty::Array(elem.clone(), 0);
                }
                (ProjectionElem::Subslice { .. }, Ty::Slice(elem)) => {
                    ty = Ty::Slice(elem.clone());
                }
                _ => return None,
            }
        }
        Some((root, ty))
    }

    /// Whether a birth denomination and a pointee of these
    /// shapes can denominate the same storage at all: the
    /// sequence and ADT pairs are judged by their own arms,
    /// and of the rest only same-kind pairs are comparable.
    /// A mixed pair (a container ADT against the sequence it
    /// holds, an ADT against a scalar payload, a sequence
    /// against an ADT view) is a formation the access-side
    /// machinery already prices -- a `Vec` dereference to its
    /// slice above all -- not a regrouping of the storage's
    /// elements, so it records no denomination.
    fn comparable_shape(a: &Ty, b: &Ty) -> bool {
        use std::mem::discriminant;
        discriminant(a) == discriminant(b)
    }

    /// Whether a type is a flat byte chunk: a byte array, or
    /// a `MaybeUninit` of one -- the shapes a byte-wise
    /// formation (above all the chunked swap machinery of
    /// `core::ptr::swap_nonoverlapping`) casts storage into.
    /// The `MaybeUninit` payload is read from the rendered
    /// instance name, as a collection's sequence element is
    /// read from its tag (see `tag_sequence_elem`): the IR
    /// type names the instance, whose argument the name
    /// carries.
    fn byte_chunk_ty(ty: &Ty) -> bool {
        match ty {
            Ty::Array(elem, _) => matches!(
                &**elem,
                Ty::Uint(UintTy::U8) | Ty::Int(IntTy::I8)
            ),
            Ty::Adt(_) => match Self::maybe_uninit_payload_ty(ty) {
                Some(payload) => Self::byte_chunk_ty(&payload),
                None => false,
            },
            _ => false,
        }
    }

    /// The payload type of a `MaybeUninit` instance, read
    /// from the rendered instance name (see `byte_chunk_ty`
    /// for the naming). `None` for any other type, and for a
    /// payload the simple tag grammar does not name.
    fn maybe_uninit_payload_ty(ty: &Ty) -> Option<Ty> {
        let Ty::Adt(name) = ty else {
            return None;
        };
        let inner = name
            .split("MaybeUninit<")
            .nth(1)
            .and_then(|rest| rest.strip_suffix('>'))?;
        ty_of_simple_tag(inner)
    }

    /// Record the denomination of a dereference on the
    /// target it resolved to (see
    /// [`RefProj::View`]): the steps a walk appends after the
    /// dereference price through the pointee type, while the
    /// target's consumers price its steps through the birth
    /// type of the storage the target's root names -- the two
    /// agree for an ordinary borrow and differ exactly when
    /// the pointer's formation regrouped the storage (a raw
    /// pointer cast, a transmute). The record is appended only
    /// where the denominations provably differ: the birth
    /// type at the resolved position is stepped from the
    /// target's birth root type, and a sequence pointee
    /// denominates its index steps by its element, any other
    /// comparable pointee by itself. Two ADT instances over
    /// one storage (a container against its inner
    /// representation, a sized value against its unsized
    /// wrapper) record nothing: their steps are field steps,
    /// which the tables price from the birth type, and the
    /// access-side foreign view prices the formation itself;
    /// a stored record would re-denominate the root storage
    /// under the pointee's layout, which no consumer prices.
    /// A position the type tables cannot step to, a storage
    /// with no byte layout, and a value target (a
    /// constant's storage has no birth type) record nothing,
    /// keeping today's targets.
    pub(crate) fn denominate_fat_deref(
        &self,
        frames: &[Frame],
        resolved: Resolved,
        pointee: &Ty,
    ) -> Resolved {
        let (birth, projection) = match self.target_birth(frames, &resolved) {
            Some(pair) => pair,
            None => return resolved,
        };
        if self.byte_layout_of_ty(&birth).is_none() {
            return resolved;
        }
        let pos_ty = step_ty_across(
            Some(self.program()),
            Some(birth.clone()),
            projection,
        );
        // A stepped empty tuple is the walk's placeholder for
        // a position whose denomination the tables do not
        // record (a union field above all): like a position
        // the tables cannot step to, it records nothing --
        // the placeholder denominates no storage, so its
        // difference from the pointee is not a regrouping.
        if matches!(pos_ty, Some(Ty::Tuple(ref items)) if items.is_empty()) {
            return resolved;
        }
        // The ordinary comparison: sequences by their
        // elements, comparable shapes by themselves, ADT pairs
        // and mixed shapes not at all (see the arms).
        let ordinary = match (pos_ty.as_ref(), pointee) {
            (
                Some(Ty::Array(e1, _) | Ty::Slice(e1)),
                Ty::Array(e2, _) | Ty::Slice(e2),
            ) => e1 != e2,
            (Some(Ty::Adt(_)), Ty::Adt(_)) => false,
            (Some(other), _) => {
                Self::comparable_shape(other, pointee)
                    && other != pointee
            }
            (None, _) => false,
        };
        // One position the ordinary comparison misjudges: a
        // fat dereference denotes its pointee through the
        // pointee's first element, so the resolved target can
        // end in an index step landing on an ELEMENT of the
        // sequence the dereference denominates -- the stepped
        // type is then the element type, which the ordinary
        // comparison cannot set against the sequence. A
        // sequence pointee denominates by its element, so the
        // comparison there is element against element. An
        // index step landing on a nested sequence (a row of a
        // matrix) is not this position: its stepped type is
        // the sequence itself, and the ordinary comparison
        // already judges it.
        // A trailing byte displacement over the sequence
        // lands on the same byte position an index step
        // does: the formation that produced the target (a
        // `Pod` read's window pointer, displaced to the
        // member's offset in the buffer before its cast to
        // the aggregate pointer) spells the position as a
        // displacement, not an index, and the judgements
        // below are about the position, not its spelling.
        let element_position = matches!(
            projection.last(),
            Some(RefProj::Index(_)) | Some(RefProj::ByteOffset(_))
        ) && !matches!(
            pos_ty,
            Some(Ty::Array(..) | Ty::Slice(..))
        );
        // A byte-chunk pointee (see `byte_chunk_ty`)
        // denominates the storage it denotes in bytes, not in
        // the position's own elements: the formation that
        // produced the target (a cast chain through `*mut u8`,
        // the shape `core::ptr`'s swap machinery forms) priced
        // its steps in the birth type's elements, so a position
        // the tables step to any other type -- a whole
        // aggregate, one scalar field of it -- is a regrouping
        // of exactly the recorded kind, whatever the two
        // sizes' agreement. A position that already
        // denominates in the chunk itself records nothing.
        // The pointee the walk carries names the bare
        // definition (the IR types erase generic arguments),
        // so the chunk judgement reads the instance the
        // executing body denotes, as the foreign view does
        // (see `foreign_body_instance_ty`); the record below
        // carries that instance, whose layout the consumers
        // price.
        let chunk_pointee = match frames.last() {
            Some(frame) => match self.program().functions.get(&frame.func) {
                Some(body) => self.foreign_body_instance_ty(body, pointee),
                None => pointee.clone(),
            },
            None => pointee.clone(),
        };
        let chunk_regroup = Self::byte_chunk_ty(&chunk_pointee)
            && pos_ty.as_ref() != Some(&chunk_pointee);
        let differ = if element_position {
            match pointee {
                Ty::Array(e2, _) | Ty::Slice(e2) => {
                    // A position the type tables cannot step
                    // to records nothing, as above.
                    match pos_ty.as_ref() {
                        Some(t) => t != e2.as_ref(),
                        None => false,
                    }
                }
                _ => ordinary,
            }
        } else {
            ordinary
        };
        // One more position the comparisons above misjudge:
        // an aggregate pointee at a byte position. The
        // position is an element of a byte sequence -- the
        // stepped type is the byte itself, or the tables
        // cannot step the root's element step at all (a
        // `Vec` root, whose element the root local's
        // recorded element size names as one byte) -- and
        // the formation that produced the target (a `Pod`
        // read over a byte slice, a cast of the slice's
        // pointer to a struct pointer) regrouped the byte
        // storage under the aggregate's shape: the steps
        // that follow the dereference are the aggregate's
        // own (its fields above all), which no element
        // reading of the storage can price, exactly as a
        // chunk cast's steps price through the chunk. The
        // ordinary comparison declines the pair (a byte
        // against an ADT is a mixed shape), so the
        // denomination is recorded here and the byte view
        // prices the steps. A pointee the byte layout does
        // not price, or one no wider than the byte it would
        // replace, keeps the decline: the structural
        // readings serve those (a one-byte wrapper's field
        // step is the byte itself under the projector's
        // wrapper arms). The width is priced through the
        // full walk: the pointee names the bare definition
        // (the IR types erase generic arguments), whose
        // size only the instance-resolving walk prices --
        // the plain walk has no layout under the bare name
        // of a generic ADT (a `FileHeader64<E>` read over a
        // byte vector's storage), and the gate declined
        // those casts wholesale.
        let byte_position = element_position
            && matches!(pointee, Ty::Adt(_) | Ty::Tuple(_))
            && self.byte_layout_of_ty(pointee).is_some()
            && self.ty_size_full(pointee).is_some_and(|size| size > 1)
            && (matches!(
                pos_ty,
                Some(Ty::Uint(UintTy::U8)) | Some(Ty::Int(IntTy::I8))
            ) || (pos_ty.is_none()
                && self.place_root_elem_size(frames, &resolved) == Some(1)));
        let differ = differ || byte_position;
        if !differ && !chunk_regroup {
            return resolved;
        }
        // A record the byte-position judgement makes names
        // the instance the executing body denotes, as the
        // chunk record does: the consumers price the
        // recorded type under its recorded name (the plain
        // layout walk), and a bare generic name -- a
        // `FileHeader64` stripped of its arguments, an
        // `Unaligned` wrapper stripped of its parameter --
        // prices nowhere there, so a record under the bare
        // name would decline at every consumer and the
        // access would fall back to the structural path
        // carrying a denomination it cannot price.
        let step = RefProj::View(if chunk_regroup || byte_position {
            chunk_pointee
        } else {
            pointee.clone()
        });
        match resolved {
            Resolved::Place {
                frame_pos,
                local,
                mut projection,
            } => {
                projection.push(step);
                Resolved::Place {
                    frame_pos,
                    local,
                    projection,
                }
            }
            Resolved::Static {
                name,
                mut projection,
            } => {
                projection.push(step);
                Resolved::Static { name, projection }
            }
            Resolved::Alloc {
                id,
                mut projection,
            } => {
                projection.push(step);
                Resolved::Alloc { id, projection }
            }
            Resolved::Value(..) => resolved,
        }
    }

    /// The byte span a target carrying a recorded denomination
    /// (see [`RefProj::View`]) denotes within its root
    /// storage: the (offset, span size, denoted type) the
    /// target's projection prices to, segment by segment --
    /// the steps before the first denomination step price
    /// through the root's birth type, each denomination step
    /// replaces the pricing type for the steps that follow
    /// it. `None` when the target carries no denomination
    /// step, is a value target or an element block (whose
    /// storage has no birth type to price against), a step's
    /// span the recorded layouts do not determine, or the
    /// span runs past the storage. The denoted type is the
    /// type of the value the whole projection denotes, for
    /// the caller's construction (read) and byte extraction
    /// (write).
    /// The element size conversion recorded for a place
    /// target's root local (see `ir::Body::local_elem_sizes`):
    /// the denomination a leading element step over the
    /// place's storage counts in. `None` for non-place
    /// targets and locals with no record.
    pub(crate) fn place_root_elem_size(
        &self,
        frames: &[Frame],
        target: &Resolved,
    ) -> Option<u64> {
        let Resolved::Place {
            frame_pos, local, ..
        } = target
        else {
            return None;
        };
        let frame = frames.get(*frame_pos)?;
        let body = self.program().functions.get(&frame.func)?;
        body.local_elem_sizes.get(*local).copied().flatten()
    }

    /// The size conversion recorded for a place target's
    /// root local (see `ir::Body::local_sizes`, with the
    /// root field-layout entry as its companion source, as
    /// in `byte_view_place_base_ty`). `None` for non-place
    /// targets and locals with no record.
    fn place_root_size(
        &self,
        frames: &[Frame],
        target: &Resolved,
    ) -> Option<u64> {
        let Resolved::Place {
            frame_pos, local, ..
        } = target
        else {
            return None;
        };
        let frame = frames.get(*frame_pos)?;
        let body = self.program().functions.get(&frame.func)?;
        body.local_sizes
            .get(*local)
            .copied()
            .flatten()
            .or_else(|| {
                body.local_field_layouts
                    .get(*local)
                    .and_then(|m| m.get(&Vec::new()))
                    .map(|&(size, _)| size)
            })
    }

    /// The field type for the span walk's own steps
    /// ([`Self::view_span`]): the shared
    /// [`Self::instance_field_ty`] first; where it
    /// declines, the field's debug tag, accepted when
    /// the type it names has a size and the size is
    /// the field's recorded row size. The tag stands
    /// only on evidence that cannot name a different
    /// field, but a tag-named type is also a path
    /// selection: fed through the shared function it
    /// reroutes that function's other consumers away
    /// from the structural machinery that serves
    /// them today, so the recovery is the walk's
    /// alone -- no other consumer sees a type the
    /// shared record does not name.
    fn span_field_ty(
        &self,
        parent_name: &str,
        parent: &Ty,
        variant: usize,
        field: usize,
    ) -> Option<Ty> {
        let r = self.span_field_ty_inner(parent_name, parent, variant, field);

        r
    }

    fn span_field_ty_inner(
        &self,
        parent_name: &str,
        parent: &Ty,
        variant: usize,
        field: usize,
    ) -> Option<Ty> {
        if let Some(ty) =
            self.instance_field_ty(parent_name, parent, variant, field)
        {
            return Some(ty);
        }
        let Ty::Adt(name) = parent else {
            return None;
        };
        let tag = self.adt_field_tag(parent_name, variant, field);

        let tag = tag?;
        let ty = self.ty_of_field_tag(tag.trim());

        let ty = ty?;
        let definition = name.split('<').next().unwrap_or(name);
        // The layout rows are recorded under the rendered
        // instance name; a parent the walk names by its
        // definition alone (a generic wrapper's birth above
        // all) resolves through the same instance key the
        // span walk's own field pricing uses, so the size
        // check stands on the rows that priced the field.
        let instance_key = self.adt_instance_key(parent_name);
        let row_size = self
            .program()
            .adt_field_layouts
            .get(parent_name)
            .or_else(|| self.program().adt_field_layouts.get(definition))
            .or_else(|| {
                instance_key
                    .as_ref()
                    .and_then(|key| self.program().adt_field_layouts.get(key))
            })?
            .get(variant)?
            .get(field)?
            .1;

        if self.ty_size(&ty) == Some(row_size) {
            Some(ty)
        } else {
            None
        }
    }

    fn view_span(
        &self,
        frames: &[Frame],
        target: &Resolved,
    ) -> Option<(usize, usize, Ty)> {
        let (birth, projection) = self.target_birth(frames, target)?;
        if !projection
            .iter()
            .any(|s| matches!(s, RefProj::View(_)))
        {
            return None;
        }
        // A bare ADT birth the recorded layouts do not
        // name under the key the definition resolves to
        // (a definition several instances share -- a
        // scope-guard birth above all): the walk's field
        // steps price by the instance the target's own
        // evidence names, exactly as the birth layout's
        // resolution denominates it (see
        // `view_birth_layout`): the root body's recorded
        // instance name first, then the guarded narrowing
        // over the root's size. The substitution stands
        // only when the stored form agrees with the named
        // instance -- an ADT value's field count is its
        // variant's row count there. A birth no evidence
        // decides, or whose stored form disagrees, keeps
        // the bare name and the decline it met.
        let birth = if let Ty::Adt(name) = &birth {
            let key = self
                .adt_instance_key(name)
                .unwrap_or_else(|| name.clone());
            if self.program().adt_field_layouts.contains_key(&key) {
                birth
            } else {
                match self.view_root_instance(frames, target, name) {
                    Some(instance) => {
                        let agrees = self
                            .with_target_root_value(
                                frames,
                                target,
                                |root| {
                                    Some(match root {
                                        Value::Enum {
                                            variant,
                                            fields,
                                        } => self
                                            .program()
                                            .adt_field_layouts
                                            .get(&instance)
                                            .and_then(|layouts| {
                                                layouts.get(
                                                    *variant as usize,
                                                )
                                            })
                                            .is_some_and(|rows| {
                                                rows.len()
                                                    == fields.len()
                                            }),
                                        _ => true,
                                    })
                                },
                            )
                            .unwrap_or(true);
                        if agrees {
                            Ty::Adt(instance)
                        } else {
                            birth
                        }
                    }
                    None => birth,
                }
            }
        } else {
            birth
        };
        // The birth storage's size, by the full walk: a
        // tuple birth's size is its layout's total, which the
        // direct walk does not size (see `ty_size_full`). A
        // bare ADT birth the walk cannot size (a `Vec` birth
        // above all: the name alone names no instance) takes
        // the size conversion recorded for the root local,
        // the same evidence `byte_view_place_base_ty`
        // consults.
        let birth_size = usize::try_from(
            self.ty_size_full(&birth)
                .or_else(|| self.place_root_size(frames, target))?,
        )
        .ok()?;
        // A `Vec` birth in its element form: the storage
        // the projection ranges over is the buffer, whose
        // extent is the element sequence's (see
        // `sequence_birth_layout`), not the vector struct's
        // own size the walk above prices.
        let birth_size = match self.sequence_birth_layout(frames, target, &birth)
        {
            Some((_, extent)) => extent,
            None => birth_size,
        };
        let mut ty: Option<Ty> = Some(birth);
        let birth_ty = ty.clone();
        let mut off: usize = 0;
        let mut size: Option<usize> = Some(birth_size);
        let mut variant: usize = 0;
        let mut viewed = false;
        let mut displaced = false;
        for (n, step) in projection.iter().enumerate() {
            let last = n + 1 == projection.len();
            match step {
                RefProj::View(view) => {
                    viewed = true;
                    // The recorded denomination: the steps
                    // after it price through the view's type.
                    // A trailing record denotes the whole
                    // pointee, whose span is its own size (an
                    // unsized pointee's span is not recorded
                    // anywhere, so the walk declines).
                    ty = Some(view.clone());
                    variant = 0;
                    size = if last {
                        Some(usize::try_from(self.ty_size(view)?).ok()?)
                    } else {
                        None
                    };
                }
                RefProj::Field(i) | RefProj::UnionField { idx: i, .. } => {
                    let union = matches!(step, RefProj::UnionField { .. });
                    let cur = ty.as_ref()?;
                    if let Ty::Tuple(ts) = cur {
                        // A field step over a tuple prices
                        // through the tuple's own layout, as an
                        // index step over it does (see the
                        // Index arm).
                        let (spans, _) = self.tuple_layout(ts)?;
                        let &(fo, fs) = spans.get(*i)?;
                        off = off.checked_add(usize::try_from(fo).ok()?)?;
                        size = Some(usize::try_from(fs).ok()?);
                        ty = Some(ts.get(*i)?.clone());
                        variant = 0;
                        continue;
                    }
                    let Ty::Adt(name) = cur else { return None };
                    let (fo, fs) = if union {
                        let field_ty = self.span_field_ty(
                            name,
                            cur,
                            0,
                            *i,
                        )?;
                        let fs = usize::try_from(
                            self.ty_size(&field_ty)?,
                        )
                        .ok()?;
                        (0u64, fs as u64)
                    } else {
                        // The field rows are recorded under
                        // the rendered instance name; the
                        // walk's type can name the definition
                        // alone (a scope-guard birth above
                        // all), so the key resolves exactly
                        // as in `projection_storage_offset`.
                        let key = self
                            .adt_instance_key(name)
                            .unwrap_or_else(|| name.clone());
                        let layouts = self
                            .program()
                            .adt_field_layouts
                            .get(&key)?;
                        let rows = layouts.get(variant)?;
                        let row = rows.get(*i)?;
                        (row.0, row.1)
                    };
                    let fty = self.span_field_ty(
                        name,
                        cur,
                        if union { 0 } else { variant },
                        *i,
                    )?;
                    off = off.checked_add(usize::try_from(fo).ok()?)?;
                    size = Some(usize::try_from(fs).ok()?);
                    ty = Some(fty);
                    variant = 0;
                }
                RefProj::Downcast(v) => {
                    variant = *v as usize;
                }
                RefProj::Index(k) => {
                    let cur = ty.as_ref()?;
                    // An index step after a byte displacement
                    // over the birth, immediately followed by
                    // a view step: the formation displaced a
                    // byte-denominated pointer, cast it (the
                    // view step records the cast), and indexed
                    // in the cast type's elements -- a window
                    // pointer over a byte vector cast to a
                    // struct slice and indexed is the standing
                    // shape. The step denominates in the
                    // viewed type's size, not in the birth's
                    // element size the leading-step rule below
                    // would price (the displacement already
                    // moved the position in bytes, so the
                    // birth's denomination no longer governs
                    // it).
                    if displaced {
                        if let Some(RefProj::View(view_ty)) =
                            projection.get(n + 1)
                        {
                            let es = usize::try_from(
                                self.ty_size(view_ty)?,
                            )
                            .ok()?;
                            if es > 0 {
                                off = off
                                    .checked_add(k.checked_mul(es)?)?;
                                size = Some(es);
                                continue;
                            }
                        }
                    }
                    // A leading element step over an ADT
                    // birth: the pointer arithmetic that
                    // formed the target denominated its
                    // displacement in the root local's
                    // recorded element size (a `Vec` local's
                    // buffer element size above all), where
                    // the same arithmetic over a root with
                    // no such record spells a byte
                    // displacement. The step denotes the
                    // flat displacement it counts to across
                    // the birth's storage -- the steps after
                    // it (the recorded views) denominate the
                    // position's own type and span, as after
                    // a byte displacement -- so the walk
                    // moves the offset and keeps the
                    // denomination, exactly as the
                    // `ByteOffset` arm does. An ADT birth
                    // whose root records no element size
                    // declines, as before.
                    if !viewed
                        && !displaced
                        && ty == birth_ty
                        && matches!(cur, Ty::Adt(_))
                    {
                        // The root local's recorded element
                        // size, or -- for a `Vec` birth whose
                        // conversion recorded none -- the size
                        // the birth's recorded instance names
                        // for its element, under the same
                        // agreement discipline (see
                        // `sequence_birth_elem`).
                        let root_elem_size =
                            self.place_root_elem_size(frames, target)
                                .or_else(|| match cur {
                                    Ty::Adt(name) => self
                                        .sequence_birth_elem(
                                            frames, target, name,
                                        )
                                        .map(|(_, size)| size),
                                    _ => None,
                                });
                        if let Some(es) = root_elem_size
                        {
                            let es =
                                usize::try_from(es).ok()?;
                            off = off.checked_add(k.checked_mul(es)?)?;
                            continue;
                        }
                    }
                    match cur {
                        Ty::Array(elem, _) | Ty::Slice(elem) => {
                            let es =
                                usize::try_from(self.ty_size(elem)?).ok()?;
                            off = off.checked_add(k.checked_mul(es)?)?;
                            size = Some(es);
                            ty = Some((**elem).clone());
                            variant = 0;
                        }
                        Ty::Tuple(ts) => {
                            // An index step over a tuple prices
                            // as the field it denotes: the
                            // pointer arithmetic that formed the
                            // target denominated the tuple's
                            // fields as its elements (see
                            // `Interpreter::absorb_displacement`),
                            // whose spans the tuple's own
                            // layout records.
                            let (spans, _) = self.tuple_layout(ts)?;
                            let &(fo, fs) = spans.get(*k)?;
                            off =
                                off.checked_add(usize::try_from(fo).ok()?)?;
                            size = Some(usize::try_from(fs).ok()?);
                            ty = Some(ts.get(*k)?.clone());
                            variant = 0;
                        }
                        Ty::Adt(name) => {
                            // A word-index step over a struct
                            // value mid-projection: the pointer
                            // arithmetic that formed the target
                            // denominated its displacement in
                            // whole fields of the struct's
                            // storage (the swap bodies' chunk
                            // walk over a table header is the
                            // standing case), so the step
                            // denotes the field the recorded
                            // layout places at that word --
                            // which is not necessarily the
                            // field the declaration order
                            // names there (a niche-bearing
                            // field moves first in the
                            // recorded layout, ahead of the
                            // plain words it precedes in the
                            // source). The judgement only
                            // stands for a dense uniform row:
                            // every field the same size, the
                            // offsets exactly the word
                            // positions in some order, so the
                            // word index names one field
                            // whole. Anything else declines.
                            let key = self
                                .adt_instance_key(name)
                                .unwrap_or_else(|| name.clone());
                            let rows =
                                self.program().adt_field_layouts.get(&key)?;
                            let row = rows.get(variant)?;
                            let &(_, field_size) = row.first()?;
                            if field_size == 0 {
                                return None;
                            }
                            let mut by_word: Vec<Option<usize>> =
                                vec![None; row.len()];
                            for (f, &(fo, fs)) in row.iter().enumerate() {
                                if fs != field_size
                                    || fo % field_size != 0
                                {
                                    return None;
                                }
                                let word = usize::try_from(
                                    fo / field_size,
                                )
                                .ok()?;
                                if word >= row.len()
                                    || by_word[word].is_some()
                                {
                                    return None;
                                }
                                by_word[word] = Some(f);
                            }
                            if by_word.iter().any(|w| w.is_none()) {
                                return None;
                            }
                            let f = by_word.get(*k).copied().flatten()?;
                            let fty = self.span_field_ty(
                                name, cur, variant, f,
                            )?;
                            off = off.checked_add(
                                k.checked_mul(
                                    usize::try_from(field_size).ok()?,
                                )?,
                            )?;
                            size =
                                Some(usize::try_from(field_size).ok()?);
                            ty = Some(fty);
                            variant = 0;
                        }
                        _ => return None,
                    }
                }
                RefProj::Subslice { offset, len } => {
                    // A leading re-slice over a sequence
                    // birth (a `Vec` birth above all): the
                    // step cuts a window of the birth's
                    // buffer, whose denomination the walk
                    // has not taken yet -- the birth size
                    // above already prices the storage as
                    // the buffer's extent -- so the window
                    // prices through the sequence's element
                    // and the walk continues denominated as
                    // the buffer's slice, exactly as a
                    // re-slice of a denominated view does
                    // below. A birth the sequence reading
                    // does not prove keeps the decline.
                    if !viewed && !displaced && ty == birth_ty {
                        if let Ty::Adt(name) = ty.as_ref()? {
                            if self
                                .sequence_birth_layout(frames, target, &Ty::Adt(name.clone()))
                                .is_some()
                            {
                                let (elem_ty, elem_size) = self
                                    .sequence_birth_elem(frames, target, name)?;
                                let es =
                                    usize::try_from(elem_size).ok()?;
                                off = off.checked_add(
                                    offset.checked_mul(es)?,
                                )?;
                                size = Some(len.checked_mul(es)?);
                                ty = Some(Ty::Slice(Box::new(elem_ty)));
                                variant = 0;
                                continue;
                            }
                        }
                    }
                    // A re-slice of a denominated view: the
                    // step's denomination is the type the
                    // preceding steps (or the recorded view)
                    // denote, so the offset prices through
                    // its element, as the access-side walk
                    // prices its own.
                    let cur = ty.as_ref()?;
                    let elem = match cur {
                        Ty::Array(elem, _) | Ty::Slice(elem) => elem,
                        _ => return None,
                    };
                    let es = usize::try_from(self.ty_size(elem)?).ok()?;
                    off = off.checked_add(offset.checked_mul(es)?)?;
                    size = Some(len.checked_mul(es)?);
                    ty = Some(match cur {
                        Ty::Array(..) => Ty::Array(
                            elem.clone(),
                            u64::try_from(*len).ok()?,
                        ),
                        _ => Ty::Slice(elem.clone()),
                    });
                    variant = 0;
                }
                RefProj::ByteOffset(disp) => {
                    // A byte displacement on top of the
                    // denominated position: the pointer
                    // arithmetic that formed the target (an
                    // iterator step's advance over the view's
                    // elements above all) moved the pointer
                    // this many bytes from the position the
                    // preceding steps denote. The displaced
                    // pointer denotes a value of the same type
                    // at the displaced position -- a pointer
                    // to the view's element advanced by one
                    // element denotes the next element -- so
                    // the walk moves the offset and keeps the
                    // denomination and the span the preceding
                    // steps priced. A span the walk has not
                    // priced (a displaced whole slice) keeps
                    // the final size check declining, and a
                    // displacement that runs the position
                    // before the storage or the span past it
                    // declines there as well.
                    displaced = true;
                    if *disp >= 0 {
                        off = off.checked_add(usize::try_from(*disp).ok()?)?;
                    } else {
                        off = off.checked_sub(usize::try_from(disp.checked_neg()?).ok()?)?;
                    }
                }
                _ => return None,
            }
        }
        let size = size?;
        if size == 0 || off.checked_add(size)? > birth_size {
            return None;
        }
        Some((off, size, ty?))
    }

    /// Read a target whose projection carries a recorded
    /// denomination (see [`RefProj::View`]): the stored
    /// reference's own record of the view its formation
    /// took, for the consumers that meet the target without
    /// an accessing place (a format argument's target, a
    /// dereference of a stored reference). The span's bytes
    /// come out of the birth value's storage and the result
    /// is constructed as a value of the denoted type -- the
    /// stored-target form of [`Self::foreign_read`]. `None`
    /// when the view does not judge the target; a judged
    /// uninitialised byte in the span is the read's error,
    /// as on the foreign path.
    /// The byte layout of a view target's birth storage
    /// (see `view_read` / `view_write`): the birth type's own
    /// layout, with a bare ADT birth denominated by the one
    /// instance the target's evidence names. The IR's ADT
    /// types carry only the definition's name, and
    /// `byte_layout_of_ty` denominates the layout by the one
    /// instance the name denotes program-wide; a name several
    /// instances share (a program holding both a `Vec<i32>`
    /// and a `Vec<u8>`) keeps the bare name, whose field rows
    /// no table records, and the storage walk declines every
    /// byte of the header. The target's own evidence decides
    /// the instance, as `byte_view_place_base_ty` decides a
    /// base type: the root body's recorded instance name for
    /// the definition first, then the one instance spanning
    /// the root's recorded size. (The base-type resolution
    /// keeps `Vec` locals bare because its positions are
    /// denominated in the buffer and identity domains; a
    /// view span denominates the header's own storage, whose
    /// layout is the instance's.)
    /// The sequence form of a `Vec` birth (see
    /// [`Self::view_birth_layout`]): a vector local's
    /// positions are denominated in its buffer, not in the
    /// value's own layout (see `byte_view_place_base_ty`),
    /// and the value model holds the vector as its element
    /// list, so the storage a view over the birth prices is
    /// the element sequence itself -- its byte layout is
    /// the sequence layout of the recorded element, and its
    /// extent the element count times the element size.
    /// The element is the one the birth's recorded instance
    /// names (see `sequence_birth_elem`); the count is the
    /// root value's own element count. A vector in its real
    /// aggregate form (the bookkeeping fields materialised)
    /// is not its buffer's storage and keeps the ADT
    /// pricing, as does any evidence that disagrees.
    /// The element type and size a `Vec` birth's recorded
    /// instance names (see [`Self::sequence_birth_layout`]):
    /// the instance the root's evidence resolves to, its
    /// first generic argument read as a type, and that
    /// type's size. The root local's recorded element size,
    /// where conversion recorded one, must agree -- the two
    /// evidences denominate the same buffer, and a
    /// disagreement is a decline, as elsewhere in the view.
    fn sequence_birth_elem(
        &self,
        frames: &[Frame],
        target: &Resolved,
        name: &str,
    ) -> Option<(Ty, u64)> {
        let instance = self.view_root_instance(frames, target, name);
        if let Some(instance) = instance {
            let elem_tag = tag_sequence_elem(&instance)?;
            let elem_ty = ty_of_simple_tag(elem_tag)?;
            let elem_size = self.ty_size(&elem_ty)?;
            if elem_size == 0 {
                return None;
            }
            if let Some(recorded) =
                self.place_root_elem_size(frames, target)
            {
                if recorded != elem_size {
                    return None;
                }
            }
            return Some((elem_ty, elem_size));
        }
        self.sequence_birth_elem_from_value(frames, target)
    }

    /// The element evidence of last resort for a sequence
    /// birth whose instance no record names: the root
    /// value's own elements, under the root local's
    /// recorded element size. Only a one-byte element is
    /// unambiguous from the stored form alone -- an
    /// unsigned-integer element of recorded size one is a
    /// byte (a signed one a byte integer, a boolean element
    /// a boolean); wider elements share their stored kind
    /// across widths and stay unproven here, as does an
    /// element list that mixes kinds or is empty.
    fn sequence_birth_elem_from_value(
        &self,
        frames: &[Frame],
        target: &Resolved,
    ) -> Option<(Ty, u64)> {
        if self.place_root_elem_size(frames, target) != Some(1) {
            return None;
        }
        self.with_target_root_value(frames, target, |root| {
            // A dense byte vector root: its elements are
            // bytes, the one-byte evidence itself.
            if let Value::ByteVec { len, .. } = root {
                if *len == 0 {
                    return None;
                }
                return Some((Ty::Uint(UintTy::U8), 1));
            }
            let items: &[Value] = match root {
                Value::Enum { fields, .. } => fields,
                Value::Tuple(items) => items,
                Value::SparseVec { elems, .. } => elems,
                _ => return None,
            };
            if items.is_empty() {
                return None;
            }
            if items.iter().all(|v| matches!(v, Value::Uint(_))) {
                return Some((Ty::Uint(UintTy::U8), 1));
            }
            if items.iter().all(|v| matches!(v, Value::Int(_))) {
                return Some((Ty::Int(IntTy::I8), 1));
            }
            if items.iter().all(|v| matches!(v, Value::Bool(_))) {
                return Some((Ty::Bool, 1));
            }
            None
        })
    }

    fn sequence_birth_layout(
        &self,
        frames: &[Frame],
        target: &Resolved,
        birth: &Ty,
    ) -> Option<(ByteLayout, usize)> {
        let Ty::Adt(name) = birth else {
            return None;
        };
        // The birth a target records can spell the instance
        // (`std::vec::Vec<u8, std::alloc::Global>`), where
        // other consumers record the bare definition; the
        // sequence reading is the same.
        let bare = name.split('<').next().unwrap_or(name.as_str());
        if bare != "std::vec::Vec" && bare != "alloc::vec::Vec" {
            return None;
        }
        let count = self.with_target_root_value(frames, target, |root| {
            if crate::builtins::vec_real_aggregate_parts(root)
                .is_some()
            {
                return None;
            }
            usize::try_from(root.len()?).ok()
        })?;
        let (elem_ty, elem_size) =
            self.sequence_birth_elem(frames, target, name)?;
        let elem_size = usize::try_from(elem_size).ok()?;
        let elem_layout = self.byte_layout_of_ty(&elem_ty)?;
        let extent = count.checked_mul(elem_size)?;
        Some((
            ByteLayout::Seq(Box::new(elem_layout), elem_size, count),
            extent,
        ))
    }

    fn view_birth_layout(
        &self,
        frames: &[Frame],
        target: &Resolved,
        birth: &Ty,
    ) -> Option<ByteLayout> {
        // A `Vec` birth in its element form prices as its
        // buffer's sequence (see `sequence_birth_layout`).
        if let Some((layout, _)) = self.sequence_birth_layout(frames, target, birth)
        {
            return Some(layout);
        }
        let layout = self.byte_layout_of_ty(birth)?;
        let ByteLayout::Adt(name) = &layout else {
            return Some(layout);
        };
        if self
            .program()
            .adt_field_layouts
            .contains_key(name.as_str())
        {
            return Some(layout);
        }
        let instance = self.view_root_instance(frames, target, name)?;
        Some(ByteLayout::Adt(instance))
    }

    /// The recorded instance a view target's root evidence
    /// names for the bare ADT definition `name` (see
    /// `view_birth_layout`): the instance the root local's
    /// body recorded for the definition; among the instances
    /// spanning the root's recorded size, the one the root's
    /// recorded element size names by its first generic
    /// argument; or one of several still standing when they
    /// all price the storage's bytes identically. `None`
    /// when no evidence decides.
    fn view_root_instance(
        &self,
        frames: &[Frame],
        target: &Resolved,
        name: &str,
    ) -> Option<String> {
        let instance = self.view_root_instance_evidence(frames, target, name)?;
        // The evidence names the instance in the spelling
        // the recording body used; the layout tables can
        // record the same instance under the canonical
        // spelling (see `adt_canonical_key`). The
        // consumers price through the layout tables, so
        // the name they receive is the recorded key; a
        // name no canonical key matches keeps the
        // evidence's spelling, as before.
        match self.adt_canonical_key(&instance) {
            Some(key) => Some(key),
            None => Some(instance),
        }
    }

    fn view_root_instance_evidence(
        &self,
        frames: &[Frame],
        target: &Resolved,
        name: &str,
    ) -> Option<String> {
        if let Resolved::Place { frame_pos, .. } = target {
            if let Some(frame) = frames.get(*frame_pos) {
                if let Some(body) =
                    self.program().functions.get(&frame.func)
                {
                    if let Some(instance) =
                        body.adt_instance_names.get(name)
                    {
                        return Some(instance.clone());
                    }
                }
            }
        }
        let size = self
            .ty_size_full(&Ty::Adt(name.to_string()))
            .or_else(|| self.place_root_size(frames, target))?;
        // The instances of the definition spanning the
        // root's size. The body's record above withholds a
        // definition the body mentions under two
        // instantiations, and the size alone can leave
        // several standing (a `Vec<i32>` and a `Vec<u64>`
        // header both span 24 bytes), so the candidates
        // narrow by the root's own evidence before any is
        // named.
        let mut candidates: Vec<String> = self
            .program()
            .adt_layouts
            .iter()
            .filter(|(key, &(total, _))| {
                total == size
                    && key.split('<').next().unwrap_or(key.as_str())
                        == name
            })
            .map(|(key, _)| key.clone())
            .collect();
        if candidates.len() == 1 {
            return candidates.pop();
        }
        if candidates.is_empty() {
            return None;
        }
        // The root local's recorded element size names the
        // element type the positions over this root are
        // denominated in; an instance whose first generic
        // argument sizes to it is the root's own (a `Vec`
        // local's record is its buffer element's size).
        if let Some(elem) = self.place_root_elem_size(frames, target) {
            let narrowed: Vec<String> = candidates
                .iter()
                .filter(|key| {
                    self.instance_first_arg_size(key) == Some(elem)
                })
                .cloned()
                .collect();
            if narrowed.len() == 1 {
                return narrowed.into_iter().next();
            }
            if !narrowed.is_empty() {
                candidates = narrowed;
            }
        }
        // The root value's own form is evidence of the
        // instance as well: a candidate whose recorded
        // rows for the value's variant count fields the
        // value does not carry, or whose recorded field
        // type the value's field form cannot be, is not
        // the instance this root holds -- a guest's
        // `Option<String>` root among the several
        // same-size `Option` instances a program records
        // is the measured case. A filter that empties
        // the set contradicts the root's own evidence
        // and declines; one that leaves a single
        // candidate names it; several still standing
        // fall through to the byte-shape agreement.
        let fitting_opt: Option<Vec<String>> =
            self.with_target_root_value(frames, target, |root| {
                let Value::Enum { variant, fields } = root else {
                    return None;
                };
                Some(
                    candidates
                        .iter()
                        .filter(|key| {
                            let Some(rows) = self
                                .program()
                                .adt_field_layouts
                                .get(key.as_str())
                                .and_then(|layouts| {
                                    layouts.get(*variant as usize)
                                })
                            else {
                                return false;
                            };
                            if rows.len() != fields.len() {
                                return false;
                            }
                            fields.iter().enumerate().all(
                                |(i, field)| {
                                    match self.adt_field_tag(
                                        key,
                                        *variant as usize,
                                        i,
                                    ) {
                                        Some(tag) => self
                                            .value_plausible_for_tag(
                                                field, &tag, 0,
                                            ),
                                        None => true,
                                    }
                                },
                            )
                        })
                        .cloned()
                        .collect::<Vec<String>>(),
                )
            });
        if let Some(fitting) = fitting_opt {
            if fitting.len() == 1 {
                return fitting.into_iter().next();
            }
            if fitting.is_empty() {
                return None;
            }
            candidates = fitting;
        }
        // Several candidates still standing decide the
        // layout only if they price every byte of the
        // storage identically -- same field rows, and every
        // field's tag pricing the same byte shape -- in
        // which case the choice among them cannot change a
        // byte the walk reads or writes. Anything else
        // declines, as an ambiguous name did before.
        let first = candidates[0].clone();
        let key = self.instance_byte_shape_key(&first)?;
        if candidates[1..].iter().all(|other| {
            self.instance_byte_shape_key(other).as_deref()
                == Some(key.as_str())
        }) {
            return Some(first);
        }
        None
    }

    /// The size of an instance key's first generic
    /// argument (`std::vec::Vec<i32>` -> the size of
    /// `i32`), priced through the tag conversion.
    /// `None` when the key carries no argument or the
    /// argument does not price.
    fn instance_first_arg_size(&self, key: &str) -> Option<u64> {
        let args = key.split_once('<')?.1.strip_suffix('>')?;
        let mut depth = 0i32;
        let mut end = args.len();
        for (i, c) in args.char_indices() {
            match c {
                '<' => depth += 1,
                '>' => depth -= 1,
                ',' if depth == 0 => {
                    end = i;
                    break;
                }
                _ => {}
            }
        }
        let arg = args[..end].trim();
        let ty = crate::builtins::ty_from_tag(arg)?;
        self.ty_size_full(&ty)
    }

    /// A canonical key for the byte shape an ADT
    /// instance's storage prices at: its field rows
    /// (offsets and sizes per variant) with every
    /// field's tag priced to its byte layout's shape
    /// key (see `byte_layout_shape_key`). Two instances
    /// with the same key denominate the same bytes the
    /// same way. `None` when a field's tag prices no
    /// layout.
    fn instance_byte_shape_key(&self, name: &str) -> Option<String> {
        let rows = self.program().adt_field_layouts.get(name)?;
        let mut out = String::new();
        for (variant, row) in rows.iter().enumerate() {
            out.push('[');
            for (field, &(off, size)) in row.iter().enumerate() {
                let tag = self.adt_field_tag(name, variant, field)?;
                let layout = self.byte_layout_of_tag(&tag)?;
                out.push_str(&format!(
                    "{off}:{size}:{};",
                    self.byte_layout_shape_key(&layout, 0)?
                ));
            }
            out.push(']');
        }
        Some(out)
    }

    /// A canonical key for a byte layout's shape (see
    /// `instance_byte_shape_key`): scalars by their
    /// kind key, sequences and field lists recursively,
    /// an ADT leaf by its instance's own shape key
    /// (bounded, so recursive types terminate).
    fn byte_layout_shape_key(
        &self,
        layout: &ByteLayout,
        depth: usize,
    ) -> Option<String> {
        Some(match layout {
            ByteLayout::Scalar(kind) => {
                let (class, bits) = scalar_kind_key(*kind);
                format!("s{class}:{bits}")
            }
            ByteLayout::Seq(elem, size, count) => format!(
                "q[{};{size}x{count}]",
                self.byte_layout_shape_key(elem, depth)?
            ),
            ByteLayout::Fields(fields, total) => {
                let mut out = format!("f{total}[");
                for (off, size, field) in fields {
                    out.push_str(&format!(
                        "{off}:{size}:{};",
                        self.byte_layout_shape_key(field, depth)?
                    ));
                }
                out.push(']');
                out
            }
            ByteLayout::Adt(name) => {
                if depth >= 3 {
                    format!("a{name}")
                } else {
                    format!(
                        "a{{{}}}",
                        self.instance_byte_shape_key(name)?
                    )
                }
            }
        })
    }

    pub(crate) fn view_read(
        &self,
        frames: &[Frame],
        target: &Resolved,
    ) -> Option<InterpResult<Value>> {
        let (birth, _) = self.target_birth(frames, target)?;
        let (off, size, leaf) = self.view_span(frames, target)?;
        // The span a step sequence prices can be wider than
        // the denoted value (a field's layout span covers its
        // padding); the value is its own size's prefix, as on
        // the foreign path. A slice's span is its elements'.
        let value_size = match &leaf {
            Ty::Slice(elem) => {
                let elem_size =
                    usize::try_from(self.ty_size(elem)?).ok()?;
                if elem_size == 0 || size % elem_size != 0 {
                    return None;
                }
                size
            }
            _ => usize::try_from(self.ty_size(&leaf)?).ok()?,
        };
        if value_size > size {
            return None;
        }
        let size = value_size;
        let layout = self.view_birth_layout(frames, target, &birth)?;
        let mut bytes = Vec::with_capacity(size);
        let mut uninit = false;
        self.with_target_root_value(frames, target, |root| {
            for i in 0..size {
                match self.foreign_byte(root, &layout, off + i)? {
                    ForeignByte::Byte(b) => bytes.push(Some(b)),
                    ForeignByte::Padding => bytes.push(None),
                    ForeignByte::Uninit => {
                        uninit = true;
                        break;
                    }
                }
            }
            Some(())
        })?;
        if uninit {
            let (func, desc) = self.target_desc(frames, target);
            return Some(Err(InterpError::UninitializedRead {
                func,
                place: desc,
            }));
        }
        let built = match &leaf {
            Ty::Slice(elem) => {
                let elem_size =
                    usize::try_from(self.ty_size(elem)?).ok()?;
                let mut items = Vec::with_capacity(size / elem_size);
                for chunk in bytes.chunks(elem_size) {
                    items.push(self.construct_from_bytes(elem, chunk)?);
                }
                Some(Value::Tuple(items))
            }
            _ => self.construct_from_bytes(&leaf, &bytes),
        };
        built.map(Ok)
    }

    /// A sub-slice window read whose steps after the
    /// window carry a recorded denomination (a
    /// `RefProj::View` step: the spelling a pointer cast
    /// out of a sliced byte buffer leaves, `pod::from_bytes`
    /// over `&data[..size]` above all). The structural
    /// projector the window path falls back to keeps the
    /// flat byte reading, where a field step indexes the
    /// window's bytes, so an aggregate field read through
    /// the cast comes back as the span's first byte (and a
    /// following field step stops on that scalar). The
    /// denomination is honoured here instead: the steps
    /// before the view price the byte position in the
    /// window (an element entry or a byte displacement
    /// over the byte window), the viewed value is
    /// constructed from the window's bytes at that
    /// position (see `construct_from_bytes`), and the
    /// steps after the view project the constructed
    /// value. `None` when the suffix holds no view step,
    /// a second view follows it, the window is not a
    /// flat byte sequence, the steps before the view are
    /// not position steps over it, or the construction
    /// declines -- the window path's other readings keep
    /// those shapes.
    pub(crate) fn view_window_project(
        &self,
        window: &Value,
        suffix: &[RefProj],
    ) -> Option<InterpResult<Value>> {
        let view_at = suffix
            .iter()
            .position(|s| matches!(s, RefProj::View(_)))?;
        let RefProj::View(view_ty) = &suffix[view_at] else {
            unreachable!()
        };
        let rest = &suffix[view_at + 1..];
        if rest.iter().any(|s| matches!(s, RefProj::View(_))) {
            return None;
        }
        let mut pos: usize = 0;
        for step in &suffix[..view_at] {
            match step {
                RefProj::Index(k) => pos = pos.checked_add(*k)?,
                RefProj::ByteOffset(d) => {
                    pos = pos.checked_add(usize::try_from(*d).ok()?)?
                }
                _ => return None,
            }
        }
        // The window's bytes: an element tuple spells them
        // per element; the dense byte forms (a byte string, a
        // dense byte vector) hold them directly, with a dense
        // vector's unmaterialised tail indeterminate.
        let bytes: Vec<Option<u8>> = match window {
            Value::Tuple(items) => {
                let mut bytes = Vec::with_capacity(items.len());
                for item in items {
                    match item {
                        Value::Uint(b) if *b <= u128::from(u8::MAX) => {
                            bytes.push(Some(*b as u8))
                        }
                        Value::Int(b) if (-128..=127).contains(b) => {
                            bytes.push(Some(*b as i8 as u8))
                        }
                        Value::Uninit => bytes.push(None),
                        _ => return None,
                    }
                }
                bytes
            }
            Value::Bytes(b) => b.iter().map(|b| Some(*b)).collect(),
            Value::ByteVec {
                bytes: stored,
                len,
                ..
            } => {
                let total = usize::try_from(*len).ok()?;
                let mut bytes: Vec<Option<u8>> =
                    stored.iter().map(|b| Some(*b)).collect();
                bytes.resize(total, None);
                bytes
            }
            _ => return None,
        };
        let size = usize::try_from(self.ty_size(view_ty)?).ok()?;
        let span = bytes.get(pos..pos.checked_add(size)?)?;
        let value = self.construct_from_bytes(view_ty, span)?;
        if rest.is_empty() {
            return Some(Ok(value));
        }
        Some(project_value(
            value,
            rest,
            "subslice window view",
            "subslice window view",
        ))
    }

    /// The write side of [`Self::view_read`] (see
    /// [`Self::foreign_write`] for the place-shaped form):
    /// the value's bytes are spliced into the birth storage
    /// at the span the recorded denomination prices. A
    /// projection crossing a union field declines: the union
    /// crossing machinery composes such writes with the held
    /// field's bytes, as on the ordinary path.
    pub(crate) fn view_write(
        &self,
        frames: &mut Vec<Frame>,
        target: &Resolved,
        value: &Value,
    ) -> Option<InterpResult<()>> {
        let r = self.view_write_inner(frames, target, value);

        r
    }

    fn view_write_inner(
        &self,
        frames: &mut Vec<Frame>,
        target: &Resolved,
        value: &Value,
    ) -> Option<InterpResult<()>> {
        let _retention = RetentionGuard::arm();
        let (birth, projection) = self.target_birth(frames, target)?;
        if projection
            .iter()
            .any(|s| matches!(s, RefProj::UnionField { .. }))
        {
            return None;
        }
        let (off, size, leaf) = self.view_span(frames, target)?;
        let value_size = usize::try_from(self.ty_size(&leaf)?).ok()?;
        if value_size > size {
            return None;
        }
        let size = value_size;
        let bytes = self.written_value_bytes(value, &leaf, size);
        let bytes = bytes?;
        let root = self.target_root_value(frames, target);
        let root = root?;
        let layout = self.view_birth_layout(frames, target, &birth);
        let layout = layout?;
        let mut composed = root;
        // A write whose every byte is definite first
        // tries the whole-leaf replacement (see
        // `replace_storage_span`): a span that is exactly
        // one storage leaf's span is replaced from the
        // written bytes alone, where the per-byte splice
        // below would have to price the leaf's current
        // value and can decline it (an interior pointer's
        // address word). Any other span keeps the splice.
        let whole_leaf = bytes.iter().all(|b| b.is_some())
            && bytes.iter().all(|b| b.is_some())
            && {
            let flat: Vec<u8> =
                bytes.iter().map(|b| b.unwrap()).collect();
            let mut trial = composed.clone();
            match self.replace_storage_span(
                &mut trial, &layout, off, &flat,
            ) {
                Some(Ok(())) => {
                    composed = trial;
                    true
                }
                _ => false,
            }
        };
        if !whole_leaf {
        for (i, b) in bytes.iter().enumerate() {
            let Some(b) = b else { continue };
            let verdict = self.splice_storage_byte(
                &mut composed,
                &layout,
                off + i,
                *b,
            );
            match verdict {
                Some(Ok(())) => {}
                Some(Err(ByteVerdict::Padding(_))) => {}
                Some(Err(verdict)) => {
                    let (func, desc) =
                        self.target_desc(frames, target);
                    return Some(Err(self.byte_view_error(
                        verdict, &func, &desc, false,
                    )));
                }
                None => return None,
            }
        }
        }
        self.reform_enum_discriminant(&mut composed, &birth);
        self.store_target_root(frames, target, composed)
    }

    /// Read a place through a foreign view (see the section
    /// comment): the span's bytes come out of the birth
    /// value's storage and the result is constructed as a
    /// value of the place's own (accessing) type. `None` when
    /// the access is not foreign or the view cannot judge it;
    /// a judged uninitialised byte in the span is the read's
    /// error, as on the ordinary path.
    /// The elements of a regrouped fat pointer whose base
    /// denotes a position inside a byte vector's buffer
    /// (see `foreign_slice_elements`): the base's target
    /// ends in an element step or a sub-slice step over
    /// the vector header's place, the position the step
    /// denotes is the window's start in the buffer, and
    /// the window's bytes -- read through the header, as
    /// the plain element reading reads them -- compose
    /// `len` elements under `elem_ty`. The element width
    /// is priced through the full walk: the type names
    /// the bare definition (the IR types erase generic
    /// arguments), whose size only the instance-resolving
    /// walk prices. `None` when the base denotes no such
    /// position, the root is no byte vector's header, a
    /// window byte is not a byte value, or an element
    /// does not construct.
    fn regrouped_window_elements(
        &self,
        frames: &[Frame],
        target: &Resolved,
        elem_ty: &Ty,
        len: u128,
    ) -> Option<Vec<Value>> {
        let (resolved_ty, elem_size) =
            self.regroup_elem_layout(elem_ty)?;
        let elem_ty = &resolved_ty;
        if elem_size == 0 {
            return None;
        }
        let count = usize::try_from(len).ok()?;
        let byte_count = count.checked_mul(elem_size)?;
        // A trailing first-element entry step does not move
        // the position the composition reads from: a fat
        // pointer formed over a window carries its base as
        // the window target plus the entry step (the
        // spelling `read_slice` over a byte window leaves,
        // above all), and the composition below prices the
        // window the prefix denotes, so the step is
        // stripped before it runs. A nonzero entry keeps
        // the split below, whose offset reading prices it.
        let mut stripped: Option<Resolved> = None;
        let mut target = target;
        while let Some((prefix, 0)) =
            crate::interp::split_trailing_index(target)
        {
            stripped = Some(prefix);
            target = stripped.as_ref().expect("stripped set");
        }
        // A trailing byte displacement moves the position
        // by its bytes (the displaced-entry spelling: an
        // element entry step, then the displacement to the
        // window's start over the byte-denominated root) --
        // it is priced into the offset below and stripped
        // here, like the first-element entry step above.
        // The composition's root denominates in bytes (the
        // caller's element-size gate), so the displacement
        // and the offsets the splits below produce share
        // the unit.
        let mut disp_stripped: Option<Resolved> = None;
        let mut displacement = 0usize;
        loop {
            let projection: &[RefProj] = match target {
                Resolved::Place { projection, .. }
                | Resolved::Static { projection, .. }
                | Resolved::Alloc { projection, .. }
                | Resolved::Value(_, projection) => projection,
            };
            let Some(RefProj::ByteOffset(n)) = projection.last()
            else {
                break;
            };
            displacement += usize::try_from(*n).ok()?;
            disp_stripped = Some(truncate_trailing_step(target));
            target = disp_stripped.as_ref().expect("stripped set");
        }
        // After the displacement strip, a first-element
        // entry step may be exposed at the tail (the
        // spelling orders the entry before the
        // displacement); strip it as above.
        while let Some((prefix, 0)) =
            crate::interp::split_trailing_index(target)
        {
            stripped = Some(prefix);
            target = stripped.as_ref().expect("stripped set");
        }
        let (prefix, offset) =
            match crate::interp::split_trailing_index(target) {
                Some((prefix, idx)) => (prefix, idx),
                None => match crate::interp::composed_trailing_subslice(
                    target,
                ) {
                    Some((prefix, offset, _)) => (prefix, offset),
                    None => {
                        // The target itself, displaced: the
                        // composition reads from the
                        // displaced position over the root
                        // the target denotes.
                        if displacement > 0 {
                            (target.clone(), 0)
                        } else {
                            return None;
                        }
                    }
                },
            };
        let offset = offset + displacement;
        let root = self.read_resolved(frames, &prefix).ok()?;
        // The window's bytes: a modelled byte vector's own
        // fields are its elements, so the window is a run
        // of the root's fields; a real-form vector's bytes
        // live in the buffer its header names, read
        // through the header window. Any other root shape
        // is not this composition.
        let modelled: Option<Vec<Value>> = match &root {
            Value::Enum { fields, .. }
                if fields.len() >= offset.saturating_add(byte_count) =>
            {
                Some(
                    fields[offset..offset + byte_count].to_vec(),
                )
            }
            _ => None,
        };
        // A root in a flat byte form (a dense byte vector,
        // a byte string): the window is the run of its
        // bytes at the offset, in the same element form
        // the modelled case above produces. A span past
        // the stored prefix is not this composition (the
        // unstored tail is uninitialised, not bytes).
        let direct: Option<Vec<Value>> = match &root {
            Value::ByteVec { bytes, .. } => bytes
                .get(offset..offset + byte_count)
                .map(|run| {
                    run.iter()
                        .map(|b| Value::Uint(u128::from(*b)))
                        .collect()
                }),
            Value::Bytes(b) => b
                .get(offset..offset + byte_count)
                .map(|run| {
                    run.iter()
                        .map(|b| Value::Uint(u128::from(*b)))
                        .collect()
                }),
            _ => None,
        };
        let window = match modelled.or(direct) {
            Some(w) => w,
            None => self.header_buffer_window(
                frames,
                &root,
                offset,
                byte_count,
            )?.ok()?,
        };
        let mut bytes = Vec::with_capacity(byte_count);
        for value in &window {
            match value {
                Value::Uint(b) if *b <= u128::from(u8::MAX) => {
                    bytes.push(Some(*b as u8))
                }
                Value::Int(b) if (-128..=127).contains(b) => {
                    bytes.push(Some(*b as i8 as u8))
                }
                Value::Uninit => bytes.push(None),
                _ => return None,
            }
        }
        let mut items = Vec::with_capacity(count);
        for chunk in bytes.chunks(elem_size) {
            items.push(self.construct_from_bytes(elem_ty, chunk)?);
        }
        Some(items)
    }

    /// The elements of a fat pointer whose base denotes the
    /// root of a storage born as an array of a differently-
    /// shaped element: the pointer's formation regrouped the
    /// storage's bytes under `elem_ty` (the `[[u8; 3]; 2]`
    /// storage a `*const [[u8; 2]]` ranges over), so the
    /// elements are constructed from the storage's bytes
    /// under that type, `len` of them from the storage's
    /// start. The base may reach the root through a leading
    /// step that starts at the storage's first byte under
    /// any denomination (a whole-slice re-slice, a
    /// first-element pointer); a step starting further in
    /// is denominated by the view that formed it, which the
    /// target does not record, so the view declines it.
    /// `None` when the base does not denote such a storage
    /// root (a stored projection, a value target, an
    /// allocation element block), the storage's own element
    /// already is `elem_ty` (the ordinary element readings
    /// denominate it correctly), the regrouped extent runs
    /// past the storage, or a byte cannot be judged.
    pub(crate) fn foreign_slice_elements(
        &self,
        frames: &[Frame],
        value: &Value,
        elem_ty: &Ty,
    ) -> Option<Vec<Value>> {
        // The element type the consumer names may be the
        // bare definition (the IR types erase generic
        // arguments), while the layout tables the
        // composition consults are keyed by instance: walk
        // under the recorded instance when the bare name
        // resolves to one.
        let resolved_elem;
        let elem_ty = match elem_ty {
            Ty::Adt(name) => match self.adt_instance_key(name) {
                Some(key) if key != *name => {
                    resolved_elem = Ty::Adt(key);
                    &resolved_elem
                }
                _ => elem_ty,
            },
            _ => elem_ty,
        };
        let Value::FatRef { base, len } = value else {
            return None;
        };
        let target = match self.deref_value(frames, base) {
            Ok(t) => t,
            Err(e) => {
                return None;
            }
        };
        let (birth, projection) = match self.target_birth(frames, &target) {
            Some(pair) => pair,
            None => {
                // No birth is recorded for the target (a
                // buffer materialised in an allocation, a
                // self-contained value target): the
                // composition needs no birth when the
                // target's own storage is flat bytes. The
                // position is the window the target denotes
                // -- a trailing first-element entry step
                // does not move it, and a trailing sub-slice
                // run cuts it -- over the root value's bytes,
                // which must be a flat byte form (anything
                // else is denominated by the ordinary
                // readings, not by this composition).
                let mut current = target.clone();
                while let Some((prefix, 0)) =
                    crate::interp::split_trailing_index(&current)
                {
                    current = prefix;
                }
                // A trailing byte displacement over the
                // root (a pointer advanced into the
                // storage) moves the window's start by its
                // bytes: the root denominates in bytes
                // here (the flat forms below are byte
                // storages), so the displacement is the
                // window's offset.
                let mut disp_off = 0usize;
                loop {
                    let projection: &[RefProj] = match &current {
                        Resolved::Place { projection, .. }
                        | Resolved::Static { projection, .. }
                        | Resolved::Alloc { projection, .. }
                        | Resolved::Value(_, projection) => {
                            projection
                        }
                    };
                    let Some(RefProj::ByteOffset(n)) =
                        projection.last()
                    else {
                        break;
                    };
                    disp_off += usize::try_from(*n).ok()?;
                    current = truncate_trailing_step(&current);
                    while let Some((prefix, 0)) =
                        crate::interp::split_trailing_index(
                            &current,
                        )
                    {
                        current = prefix;
                    }
                }
                let (root_target, win_off, win_len) =
                    match crate::interp::composed_trailing_subslice(
                        &current,
                    ) {
                        Some((prefix, off, wlen)) => {
                            (prefix, off + disp_off, Some(wlen))
                        }
                        None => {
                            if disp_off == 0 {
                                (current, 0, None)
                            } else {
                                (current, disp_off, None)
                            }
                        }
                    };
                let root_value = match &root_target {
                    Resolved::Value(v, projection)
                        if projection.is_empty() =>
                    {
                        v.clone()
                    }
                    _ => self
                        .read_resolved(frames, &root_target)
                        .ok()?,
                };
                let bytes = flat_value_bytes(&root_value)?;
                let window: &[u8] = match win_len {
                    Some(wlen) => {
                        bytes.get(win_off..win_off + wlen)?
                    }
                    None => bytes.get(win_off..)?,
                };
                let (resolved_ty, elem_size) =
                    self.regroup_elem_layout(elem_ty)?;
                let elem_ty = &resolved_ty;
                if elem_size == 0 {
                    return None;
                }
                let count = usize::try_from(*len).ok()?;
                let mut out = Vec::with_capacity(count);
                for i in 0..count {
                    let chunk: Vec<Option<u8>> = window
                        .get(i * elem_size..(i + 1) * elem_size)?
                        .iter()
                        .map(|b| Some(*b))
                        .collect();
                    let value =
                        self.construct_from_bytes(elem_ty, &chunk)?;
                    out.push(value);
                }
                return Some(out);
            }
        };
        // A storage born as a byte vector's aggregate: the
        // buffer lives behind the header's pointer, not in
        // the root value, so the array composition below
        // cannot reach its bytes. The window the header
        // names is the composition's storage instead (see
        // `regrouped_window_elements`). The composition
        // denominates the storage as bytes, so it is the
        // byte vector case only: the root's recorded
        // element size (see `place_root_elem_size`) must
        // say the storage's own elements are bytes. A
        // wider storage -- an ordinary typed vector's
        // buffer above all -- is denominated correctly by
        // the ordinary element readings, and composing its
        // elements as bytes would collapse each to its
        // first byte; no record, no composition.
        if !matches!(birth, Ty::Array(..)) {
            if self.place_root_elem_size(frames, &target)
                != Some(1)
            {
                return None;
            }
            return self.regrouped_window_elements(
                frames, &target, elem_ty, *len,
            );
        }
        // The base must denote the storage root. A leading
        // step that starts at the storage's first byte (a
        // whole-slice re-slice, a first-element pointer)
        // leaves it there, and so does a denomination the
        // base's dereference recorded (see `RefProj::View`),
        // which does not move the position: the base still
        // denotes the storage root, under the recorded view.
        // The composition below denominates by `elem_ty`, so
        // a recorded sequence view must denominate by the
        // same element; any other step, or a view of another
        // shape, is not this composition.
        let root_position = match projection {
            []
            | [RefProj::Subslice { offset: 0, .. }]
            | [RefProj::Index(0)] => true,
            _ => projection.iter().all(|step| {
                matches!(
                    step,
                    RefProj::View(Ty::Slice(e) | Ty::Array(e, _)) if **e == *elem_ty
                )
            }),
        };
        if !root_position {
            return None;
        }
        let Ty::Array(birth_elem, _) = &birth else {
            return None;
        };
        if **birth_elem == *elem_ty {
            return None;
        }
        let elem_size = usize::try_from(self.ty_size(elem_ty)?).ok()?;
        if elem_size == 0 {
            return None;
        }
        let count = usize::try_from(*len).ok()?;
        let extent = count.checked_mul(elem_size)?;
        if extent > usize::try_from(self.ty_size(&birth)?).ok()? {
            return None;
        }
        let layout = self.byte_layout_of_ty(&birth)?;
        let mut bytes = Vec::with_capacity(extent);
        self.with_target_root_value(frames, &target, |root| {
            for i in 0..extent {
                match self.foreign_byte(root, &layout, i)? {
                    ForeignByte::Byte(b) => bytes.push(Some(b)),
                    ForeignByte::Padding => bytes.push(None),
                    ForeignByte::Uninit => return None,
                }
            }
            Some(())
        })?;
        let mut items = Vec::with_capacity(count);
        for chunk in bytes.chunks(elem_size) {
            items.push(self.construct_from_bytes(elem_ty, chunk)?);
        }
        Some(items)
    }

    /// Whether the target's root already holds the accessed
    /// place's value in typed form, for a union birth: the
    /// ordinary structural projection of the root value
    /// through the target's stored projection reaches a value
    /// of the place's type. A union's fields all denote the
    /// same storage, so when the union currently holds the
    /// very type being accessed, the access is the union's own
    /// typed access — the ordinary path's judgement, which is
    /// exact — not a view over the storage's bytes: the byte
    /// walk cannot judge the positions the held value's own
    /// variant leaves undetermined (the tail past a narrower
    /// payload reads as uninitialised storage there). The
    /// view serves the union accesses whose held form does
    /// not already denote the value: byte storage, and the
    /// scalar forms a byte-denominated write left in the
    /// field. Non-union births keep the view's judgement
    /// unchanged: a reinterpretation between two denominations
    /// of one storage is the view's own case.
    /// Whether the resolved target's own projection descends
    /// into a union (carries a union-field step).
    fn target_descends_into_union(&self, target: &Resolved) -> bool {
        let projection = match target {
            Resolved::Place { projection, .. }
            | Resolved::Static { projection, .. }
            | Resolved::Alloc { projection, .. } => projection,
            _ => return false,
        };
        projection
            .iter()
            .any(|step| matches!(step, RefProj::UnionField { .. }))
    }

    /// Whether the birth type is a union, under its instance
    /// name or its definition's name (the shape tables are
    /// keyed by definition, the foreign types by instance).
    fn foreign_birth_is_union(&self, birth: &Ty) -> bool {
        let Ty::Adt(name) = birth else {
            return false;
        };
        self.adt_is_union(name)
            || self.adt_is_union(name.split('<').next().unwrap_or(name))
    }

    /// Whether the birth type is a struct, under its instance
    /// name or its definition's name (as
    /// `foreign_birth_is_union`).
    fn foreign_birth_is_struct(&self, birth: &Ty) -> bool {
        let Ty::Adt(name) = birth else {
            return false;
        };
        self.adt_is_struct(name)
            || self.adt_is_struct(name.split('<').next().unwrap_or(name))
    }

    /// Whether the access's target root already holds, at
    /// the target's own projection, a value of the accessed
    /// place's type in typed form: the access is then the
    /// ordinary path's own, however the root is denominated
    /// -- the storage at the position is a value of exactly
    /// the type being read or written, so a whole-value
    /// read or store there needs no byte composition, and
    /// composing one can only lose what the form carries
    /// (a niche-encoded enum's written tag byte lands in
    /// the value's retained image instead of re-forming
    /// its variant, so a `mem::replace` of an enum field
    /// through a mutable reference into its containing
    /// struct silently kept the old variant -- the
    /// corruption a destructuring method's trailing drop
    /// then acted on).
    ///
    /// The decline is scoped to union and struct births --
    /// the births whose own projection the projection
    /// evidence can judge. A union's projection reaches its
    /// held field (the case the guard was written for), and
    /// a struct's field steps always denote a stored field,
    /// so a value of the accessed type found there is
    /// genuinely held at the position. An enum birth's
    /// projection is a storage-layout projection instead:
    /// its field steps name storage positions (the tag
    /// position above all), not fields of the variant the
    /// root currently holds, so the walk can return the
    /// root itself for a position that holds no field of
    /// the accessed type at all -- a fieldless variant's
    /// field 0 projects to the whole enum value, which then
    /// "fits" a parallel tag enum by variant numbering
    /// alone, and declining on that evidence routed a tag
    /// store through a transmuted repr view to the ordinary
    /// path, which left the variant unchanged (the
    /// cross-field repr-view regression). Other births keep
    /// the view's judgement, as they did before the guard
    /// was generalised.
    fn foreign_root_holds_typed(
        &self,
        frames: &[Frame],
        target: &Resolved,
        root: &Value,
        birth: &Ty,
        place_ty: &Ty,
    ) -> bool {
        if !self.foreign_birth_is_union(birth)
            && !self.foreign_birth_is_struct(birth)
        {
            return false;
        }
        let Some((_, projection)) = self.target_birth(frames, target) else {
            return false;
        };
        match self.project_value_t(
            root.clone(),
            &projection,
            "",
            "",
            Some(birth.clone()),
        ) {
            Ok(value) => value_fits_ty(&value, place_ty),
            Err(_) => false,
        }
    }

    /// The type that denominates a foreign access's root
    /// storage — the type the access's span is priced
    /// against and the byte layout its root value is walked
    /// by: the birth type, except where the root value is a
    /// modelled collection's element list. A `Vec` value's
    /// storage is its element list, a span its declared ADT
    /// type does not denominate in bytes (the ADT's own size
    /// is the header's, not the buffer's), so such a root
    /// prices as the array of its stored elements — the
    /// judgement the byte view keeps for the same places
    /// (see `vec_place_array_ty`). A root the array pricing
    /// does not judge keeps the birth type.
    fn foreign_storage_ty(
        &self,
        frames: &[Frame],
        target: &Resolved,
        birth: &Ty,
    ) -> Ty {
        if let Resolved::Place {
            frame_pos, local, ..
        } = target
        {
            if let Some(frame) = frames.get(*frame_pos) {
                if let Some(home) =
                    self.program().functions.get(&frame.func)
                {
                    let elem_size = home
                        .local_elem_sizes
                        .get(*local)
                        .copied()
                        .flatten();
                    if let Some(array_ty) = self
                        .with_target_root_value(
                            frames,
                            target,
                            |root| {
                                self.vec_place_array_ty(
                                    elem_size, root, birth,
                                )
                            },
                        )
                    {
                        return array_ty;
                    }
                }
            }
        }
        birth.clone()
    }

    pub(crate) fn foreign_read(
        &self,
        frames: &[Frame],
        body: &Body,
        place: &Place,
        target: &Resolved,
    ) -> Option<InterpResult<Value>> {
        let access_root = self.foreign_access_root(body, place)?;
        let birth = self.foreign_birth_ty(frames, target, &access_root)?;
        let storage_ty = self.foreign_storage_ty(frames, target, &birth);
        let (off, size) =
            self.foreign_span(frames, body, target, &access_root, &storage_ty, place)?;
        if size == 0 {
            return None;
        }
        let place_ty = self.foreign_place_ty(body, place)?;
        // As on the write path, the span can carry the slot's
        // tail padding past the value's own extent; the value
        // read back is the value's extent. A slice value's
        // extent is its span: the fat length times the element
        // size, which the span priced as the whole access.
        let value_size = match &place_ty {
            Ty::Slice(elem) => {
                let elem_size = usize::try_from(self.ty_size(elem)?).ok()?;
                if elem_size == 0 || size % elem_size != 0 {
                    return None;
                }
                size
            }
            Ty::Tuple(_) => {
                usize::try_from(self.ty_size_full(&place_ty)?).ok()?
            }
            _ => usize::try_from(self.ty_size(&place_ty)?).ok()?,
        };
        if value_size > size {
            return None;
        }
        let size = value_size;
        // A value-carried fat reference's root value is
        // its base: the pointee the reference denotes is
        // the value itself (see `foreign_target_birth`).
        // Any other target's root comes from its storage.
        let root = match target {
            Resolved::Value(value, _)
                if matches!(value, Value::FatRef { .. }) =>
            {
                let Value::FatRef { base, .. } = value else {
                    unreachable!()
                };
                (**base).clone()
            }
            _ => self.target_root_value(frames, target)?,
        };
        if self.foreign_root_holds_typed(frames, target, &root, &birth, &place_ty) {
            return None;
        }
        let layout = self.byte_layout_of_ty(&storage_ty)?;
        // A root in byte form (`Value::UnionBytes`) holds its
        // storage as bytes a write determined or left unwritten:
        // an unwritten byte there is indeterminate storage the
        // construction judges like padding (a byte-form write of
        // a typed value leaves the positions the value does not
        // determine — the tail past a narrower variant's
        // payload — unwritten), not an uninitialised field of a
        // typed value. A typed root's undetermined byte keeps
        // the uninitialised-read verdict below.
        let byte_form_root = matches!(root, Value::UnionBytes { .. });
        let mut bytes = Vec::with_capacity(size);
        for i in 0..size {
            match self.foreign_byte(&root, &layout, off + i)? {
                ForeignByte::Byte(b) => bytes.push(Some(b)),
                ForeignByte::Padding => bytes.push(None),
                ForeignByte::Uninit if byte_form_root => bytes.push(None),
                ForeignByte::Uninit => {
                    let (func, desc) = self.target_desc(frames, target);
                    return Some(Err(InterpError::UninitializedRead {
                        func,
                        place: desc,
                    }));
                }
            }
        }
        let built = match &place_ty {
            Ty::Slice(elem) => {
                // A slice value is its element tuple: each
                // element is constructed from its own byte
                // chunk of the span.
                let elem_size =
                    usize::try_from(self.ty_size(elem)?).ok()?;
                let mut items = Vec::with_capacity(size / elem_size);
                for chunk in bytes.chunks(elem_size) {
                    items.push(self.construct_from_bytes(elem, chunk)?);
                }
                Some(Value::Tuple(items))
            }
            _ => self.construct_from_bytes(&place_ty, &bytes),
        };
        match built {
            Some(value) => Some(Ok(value)),
            None => self
                .foreign_invalid_tag_error(&place_ty, &bytes)
                .map(Err),
        }
    }

    /// The validity error a foreign read reports when its
    /// construction declined because the bytes' tag names no
    /// variant of the enum being read: the value model holds
    /// no enum value for a discriminant no variant has (see
    /// `splice_tag_byte`), and the transmute path reports the
    /// same materialisation the same way (see
    /// `construct_scalar`'s fieldless-enum arm), so the read
    /// fails as the validity failure it is instead of leaving
    /// the ordinary path to misdescribe it as a representation
    /// mismatch in the assignment that consumes it. `None`
    /// when the tag names a variant (the decline had another
    /// cause), the type records no direct tag, or the tag's
    /// bytes are not all definite.
    fn foreign_invalid_tag_error(
        &self,
        place_ty: &Ty,
        bytes: &[Option<u8>],
    ) -> Option<InterpError> {
        let Ty::Adt(name) = place_ty else {
            return None;
        };
        let tag = self.program().adt_tag_layouts.get(name)?;
        let off = usize::try_from(tag.offset).ok()?;
        let size = usize::try_from(tag.size).ok()?;
        if size == 0 || size > 16 {
            return None;
        }
        let mut bits: u128 = 0;
        for i in 0..size {
            bits |= u128::from(*bytes.get(off + i)?.as_ref()?) << (8 * i);
        }
        if tag.discriminants.iter().any(|d| *d & ((1u128 << (8 * size)) - 1) == bits) {
            return None;
        }
        Some(InterpError::type_mismatch(
            format!("byte-form read of {name}"),
            "a discriminant value of the target enum",
            format!("bit pattern {bits:#x}"),
        ))
    }

    /// Set an enum place's discriminant through a foreign
    /// view: the discriminant's own bytes are spliced into
    /// the birth storage at the tag position the place's
    /// span denotes, re-forming the birth value at the named
    /// variant (the field writes that follow land in the new
    /// variant's fields). A direct-tag enum's bytes are its
    /// recorded tag's; a niche-encoded enum's are the niche
    /// scalar's pattern for a niche variant. Setting the
    /// untagged variant of a niche-encoded enum declines:
    /// its niche scalar is the variant's own field value,
    /// which the field write that follows a whole-value
    /// assignment provides, and a bare discriminant set has
    /// no byte of its own to write.
    pub(crate) fn foreign_set_discriminant(
        &self,
        frames: &mut Vec<Frame>,
        body: &Body,
        place: &Place,
        target: &Resolved,
        variant: u32,
    ) -> Option<InterpResult<()>> {
        let access_root = self.foreign_access_root(body, place)?;
        let birth = self.foreign_birth_ty(frames, target, &access_root)?;
        // A union birth's discriminant is the union's own
        // machinery's judgement, as for a write (see
        // `foreign_write`).
        if self.foreign_birth_is_union(&birth) {
            return None;
        }
        let (off, _size) =
            self.foreign_span(frames, body, target, &access_root, &birth, place)?;
        let place_ty = self.foreign_place_ty(body, place)?;
        let Ty::Adt(name) = &place_ty else {
            return None;
        };
        let (base, bytes): (usize, Vec<u8>) =
            if let Some(tag) = self.program().adt_tag_layouts.get(name) {
                let discr = *tag.discriminants.get(variant as usize)?;
                (
                    off + tag.offset as usize,
                    (0..tag.size as usize)
                        .map(|i| (discr >> (8 * i)) as u8)
                        .collect(),
                )
            } else if let Some(niche) = self.program().adt_niches.get(name) {
                if variant == niche.untagged_variant
                    || !(niche.niche_variants.0..=niche.niche_variants.1)
                        .contains(&variant)
                {
                    return None;
                }
                let scalar = niche.niche_start
                    + u128::from(variant - niche.niche_variants.0);
                let width = usize::try_from(niche.tag_bits / 8).ok()?;
                (
                    off + niche.niche_offset as usize,
                    (0..width)
                        .map(|i| (scalar >> (8 * i)) as u8)
                        .collect(),
                )
            } else {
                return None;
            };
        let root = self.target_root_value(frames, target)?;
        // A wholly uninitialised root is the ordinary
        // write's: it stores the value whole, where a splice
        // of the value's definite bytes would leave the
        // positions the value does not determine (its
        // padding) uninitialised in the composed storage,
        // and a later full-extent read of that storage could
        // not judge them.
        if root == Value::Uninit {
            return None;
        }
        if self.foreign_root_holds_typed(frames, target, &root, &birth, &place_ty) {
            return None;
        }
        let layout = self.byte_layout_of_ty(&birth)?;
        let mut composed = root;
        for (i, byte) in bytes.iter().enumerate() {
            match self.splice_storage_byte(&mut composed, &layout, base + i, *byte) {
                Some(Ok(())) => {}
                Some(Err(ByteVerdict::Padding(_))) => {}
                Some(Err(verdict)) => {
                    let (func, desc) = self.target_desc(frames, target);
                    return Some(Err(self.byte_view_error(
                        verdict, &func, &desc, false,
                    )));
                }
                None => return None,
            }
        }
        self.store_target_root(frames, target, composed)
    }

    /// Write `value` to a place through a foreign view (see
    /// the section comment): the value's byte image is
    /// spliced into the birth value's storage at the span the
    /// accessing projection denotes, and the composed birth
    /// value is stored back — so a later birth-typed read
    /// sees exactly the value the written bytes form. The
    /// splice runs on a clone of the stored value: a view
    /// that declines midway leaves the storage untouched and
    /// the ordinary path runs instead.
    pub(crate) fn foreign_write(
        &self,
        frames: &mut Vec<Frame>,
        body: &Body,
        place: &Place,
        target: &Resolved,
        value: &Value,
    ) -> Option<InterpResult<()>> {
        let access_root = self.foreign_access_root(body, place)?;
        let birth = self.foreign_birth_ty(frames, target, &access_root)?;
        // A union birth's storage is the union's own: writing
        // the accessed type's value into it is the union write
        // machinery's judgement, and composing the write as a
        // byte splice would convert the root to byte form,
        // which the structural projections that share the root
        // cannot read back. A write whose accessed type is
        // itself a union and whose target projection does not
        // descend into the union is a whole-value store of the
        // union's own value, the same judgement from the other
        // side; a write that does descend (a cross-field union
        // write) is this view's own case and stays.
        if self.foreign_birth_is_union(&birth)
            || (self.foreign_birth_is_union(&access_root)
                && !self.target_descends_into_union(target))
        {
            return None;
        }
        let storage_ty = self.foreign_storage_ty(frames, target, &birth);
        let (off, size) = self.foreign_span(
            frames,
            body,
            target,
            &access_root,
            &storage_ty,
            place,
        )?;
        if size == 0 {
            return None;
        }
        let place_ty = self.foreign_place_ty(body, place)?;
        // The span prices the place's slot in the accessing
        // type, whose recorded extent can carry the slot's
        // tail padding (a field whose recorded size rounds up
        // to the containing struct's alignment); the value's
        // own extent is what a write of the value determines.
        // A span smaller than the value cannot hold it.
        let value_size = usize::try_from(self.ty_size(&place_ty)?).ok()?;
        if value_size > size {
            return None;
        }
        let size = value_size;
        let bytes = self.written_value_bytes(value, &place_ty, size)?;
        let root = self.target_root_value(frames, target)?;
        // A wholly uninitialised root is the ordinary
        // write's, as in `foreign_set_discriminant`: it
        // stores the value whole, where a splice of the
        // value's definite bytes would leave the positions
        // the value does not determine (its padding)
        // uninitialised in the composed storage.
        if root == Value::Uninit {
            return None;
        }
        if self.foreign_root_holds_typed(frames, target, &root, &birth, &place_ty) {
            return None;
        }
        let layout = self.byte_layout_of_ty(&storage_ty)?;
        let mut composed = root;
        for (i, b) in bytes.iter().enumerate() {
            let Some(b) = b else {
                continue;
            };
            match self.splice_storage_byte(&mut composed, &layout, off + i, *b) {
                Some(Ok(())) => {}
                Some(Err(ByteVerdict::Padding(_))) => {}
                Some(Err(verdict)) => {
                    let (func, desc) = self.target_desc(frames, target);
                    return Some(Err(self.byte_view_error(
                        verdict, &func, &desc, false,
                    )));
                }
                None => {
                    return None;
                }
            }
        }
        // No discriminant re-formation here (see
        // `reform_enum_discriminant`): the foreign
        // composition above already re-forms the value at
        // the written tag with exactly the written payload
        // (the cross-field view machinery), and a second
        // judgement from the byte image rebuilds through
        // `construct_from_bytes`, whose layout walk does
        // not reproduce every composed field (a repr(C)
        // struct-variant's padded fields read back
        // uninitialised). The swap-path stores hook the
        // re-formation instead: their compositions carry
        // no re-formation of their own.
        self.store_target_root(frames, target, composed)
    }
}

/// The scalar shape a declared type names, when it names a
/// scalar at all: the `Ty` form of [`scalar_shape_of_tag`].
pub(crate) fn scalar_shape_of_ty(ty: &Ty) -> Option<ScalarShape> {
    Some(match ty {
        Ty::Bool => ScalarShape::Bool,
        Ty::Int(t) => ScalarShape::Int {
            bits: t.bits(),
            signed: true,
        },
        Ty::Uint(t) => ScalarShape::Int {
            bits: t.bits(),
            signed: false,
        },
        Ty::Float(t) => ScalarShape::Float { bits: t.bits() },
        _ => return None,
    })
}

/// The scalar shape a rendered type tag names (a format
/// argument's type tag, a builtin's element tag), with any
/// reference or pointer wrappers stripped: `&u32`, `*const f32`
/// and `u32` all name the same shape. `None` when the tag names
/// no scalar type.
/// The `Ty` a rendered field tag names, for the forms the
/// byte view's type walk prices directly: a scalar tag, or
/// an array tag `[elem; N]` whose element tag is itself one
/// of these forms (an ADT instance tag is the caller's own
/// recovery, keyed by the program's shape tables). `None`
/// for every other tag.
fn ty_of_simple_tag(tag: &str) -> Option<Ty> {
    let tag = tag.trim();
    if let Some(shape) = scalar_shape_of_tag(tag) {
        return scalar_shape_to_ty(&shape);
    }
    if tag.starts_with('[') && tag.ends_with(']') {
        let inner = &tag[1..tag.len() - 1];
        let (elem, count) = inner.rsplit_once(';')?;
        let count: u64 = count.trim().parse().ok()?;
        return Some(Ty::Array(Box::new(ty_of_simple_tag(elem)?), count));
    }
    None
}

pub(crate) fn scalar_shape_of_tag(tag: &str) -> Option<ScalarShape> {
    let mut tag = tag;
    loop {
        tag = tag.trim_start();
        if let Some(rest) = tag.strip_prefix("&mut ") {
            tag = rest;
        } else if let Some(rest) = tag.strip_prefix('&') {
            tag = rest;
        } else if let Some(rest) = tag.strip_prefix("*const ") {
            tag = rest;
        } else if let Some(rest) = tag.strip_prefix("*mut ") {
            tag = rest;
        } else {
            break;
        }
    }
    match tag.trim() {
        "bool" => Some(ScalarShape::Bool),
        "char" => Some(ScalarShape::Char),
        "i8" => Some(ScalarShape::Int { bits: 8, signed: true }),
        "i16" => Some(ScalarShape::Int { bits: 16, signed: true }),
        "i32" => Some(ScalarShape::Int { bits: 32, signed: true }),
        "i64" => Some(ScalarShape::Int { bits: 64, signed: true }),
        "i128" => Some(ScalarShape::Int { bits: 128, signed: true }),
        "isize" => Some(ScalarShape::Int { bits: 64, signed: true }),
        "u8" => Some(ScalarShape::Int { bits: 8, signed: false }),
        "u16" => Some(ScalarShape::Int { bits: 16, signed: false }),
        "u32" => Some(ScalarShape::Int { bits: 32, signed: false }),
        "u64" => Some(ScalarShape::Int { bits: 64, signed: false }),
        "u128" => Some(ScalarShape::Int { bits: 128, signed: false }),
        "usize" => Some(ScalarShape::Int { bits: 64, signed: false }),
        "f16" => Some(ScalarShape::Float { bits: 16 }),
        "f32" => Some(ScalarShape::Float { bits: 32 }),
        "f64" => Some(ScalarShape::Float { bits: 64 }),
        "f128" => Some(ScalarShape::Float { bits: 128 }),
        _ => None,
    }
}

/// A displaced projection spelled as a leading element
/// step followed only by view steps, respelled as the byte
/// displacement it denotes under the root's recorded
/// element size (see the `Place` arm of
/// `Interpreter::with_byte_view_base`). `None` when the
/// projection is not of that form, already carries a byte
/// displacement, or no element size denominates the step.
fn displaced_index_projection(
    projection: &[RefProj],
    elem_size: Option<u64>,
) -> Option<Vec<RefProj>> {
    if projection
        .iter()
        .any(|s| matches!(s, RefProj::ByteOffset(_)))
    {
        return None;
    }
    let (RefProj::Index(k), rest) = projection.split_first()? else {
        return None;
    };
    if rest.is_empty()
        || !rest.iter().all(|s| matches!(s, RefProj::View(_)))
    {
        return None;
    }
    let width = elem_size.filter(|w| *w > 0)?;
    let disp = i128::try_from(*k).ok()?.checked_mul(i128::from(width))?;
    let mut out = Vec::with_capacity(rest.len() + 1);
    out.push(RefProj::ByteOffset(disp));
    out.extend_from_slice(rest);
    Some(out)
}

/// Whether the pointer `value` (under any one-field
/// wrappers) denotes a position inside its root's
/// storage rather than the root's base: its target
/// carries a non-empty projection.
fn pointer_projection_nonempty(value: &Value) -> bool {
    fn walk(value: &Value, depth: usize) -> bool {
        if depth > 16 {
            return false;
        }
        match value {
            Value::Ref(target) => match target {
                RefTarget::Place { projection, .. }
                | RefTarget::Static { projection, .. }
                | RefTarget::Alloc { projection, .. }
                | RefTarget::Value(_, projection) => !projection.is_empty(),
                _ => false,
            },
            Value::FatRef { base, .. } | Value::DynRef { base, .. } => {
                walk(base, depth + 1)
            }
            Value::Enum { fields, .. } if fields.len() == 1 => {
                walk(&fields[0], depth + 1)
            }
            Value::Tuple(items) if items.len() == 1 => {
                walk(&items[0], depth + 1)
            }
            _ => false,
        }
    }
    walk(value, 0)
}

/// Whether a pointer value's root target is a place: the
/// value itself, the base of a fat or dynamic reference, or
/// the field of a one-field wrapper, recursively
/// (see `pointer_scalar_bits`).
fn pointer_root_is_place(value: &Value) -> bool {
    fn walk(value: &Value, depth: usize) -> bool {
        if depth > 16 {
            return false;
        }
        match value {
            Value::Ref(target) => {
                matches!(target, RefTarget::Place { .. })
            }
            Value::FatRef { base, .. } | Value::DynRef { base, .. } => {
                walk(base, depth + 1)
            }
            Value::Enum { fields, .. } if fields.len() == 1 => {
                walk(&fields[0], depth + 1)
            }
            Value::Tuple(items) if items.len() == 1 => {
                walk(&items[0], depth + 1)
            }
            _ => false,
        }
    }
    walk(value, 0)
}

/// The (kind class, bit width) a byte-view scalar kind is
/// compared by: two scalar readings of one storage agree
/// exactly when their keys do.
fn scalar_kind_key(kind: ByteScalar) -> (u8, u32) {
    match kind {
        ByteScalar::Int(t) => (1, t.bits()),
        ByteScalar::Uint(t) => (2, t.bits()),
        ByteScalar::Float(t) => (3, t.bits()),
        ByteScalar::Bool => (4, 8),
        ByteScalar::Char => (5, 32),
        ByteScalar::Ptr => (6, 64),
    }
}

/// Whether `value` is already a value of `shape`'s own
/// kind: a signed shape over a signed value, an unsigned
/// shape over an unsigned one, a float shape over a float
/// value, a boolean over a boolean, a char over its code
/// point. A value that merely flattens under the shape (an
/// unsigned integer under a signed shape of the same width)
/// is a different reading of the same bits, not the shape's
/// value.
pub(crate) fn scalar_agrees_with_shape(
    value: &Value,
    shape: &ScalarShape,
) -> bool {
    matches!(
        (shape, value),
        (ScalarShape::Int { signed: true, .. }, Value::Int(_))
            | (ScalarShape::Int { signed: false, .. }, Value::Uint(_))
            | (ScalarShape::Float { bits: 128 }, Value::Float128(_))
            | (ScalarShape::Float { .. }, Value::Float(_))
            | (ScalarShape::Bool, Value::Bool(_))
            | (ScalarShape::Char, Value::Uint(_))
    )
}

/// The key of [`scalar_kind_key`] for a scalar shape; a
/// non-scalar shape's key matches no scalar kind's.
fn scalar_shape_key(shape: &ScalarShape) -> (u8, u32) {
    match shape {
        ScalarShape::Int { bits, signed } => {
            if *signed {
                (1, *bits)
            } else {
                (2, *bits)
            }
        }
        ScalarShape::Float { bits } => (3, *bits),
        ScalarShape::Bool => (4, 8),
        ScalarShape::Char => (5, 32),
        _ => (0, 0),
    }
}

/// A scalar shape for the byte view of a value's storage (see
/// `Interpreter::storage_byte`): the scalar's bytes are its own
/// declared width's, extracted from the stored value's kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ByteScalar {
    Int(IntTy),
    Uint(UintTy),
    Float(FloatTy),
    Bool,
    /// A `char` field's storage: its code point's four bytes.
    /// (`char` locals ride as `u32` in the IR type model; the
    /// shape arises from ADT field tags.)
    Char,
    /// A pointer leaf's storage: its address word. The kind
    /// is distinct from the unsigned word of the same width
    /// because the two leaves' values are built differently
    /// from bytes: a byte-spliced integer is the integer,
    /// but a byte-spliced pointer is the raw-address
    /// reference the address model resolves (see
    /// `Interpreter::pointer_scalar_bits`).
    Ptr,
}

impl ByteScalar {
    /// The scalar's storage width in bytes.
    fn width(self) -> usize {
        match self {
            ByteScalar::Int(t) => (t.bits() / 8) as usize,
            ByteScalar::Uint(t) => (t.bits() / 8) as usize,
            ByteScalar::Float(t) => (t.bits() / 8) as usize,
            ByteScalar::Bool => 1,
            ByteScalar::Char => 4,
            ByteScalar::Ptr => 8,
        }
    }
}

/// One byte of a value's storage as the foreign view judges
/// it (see `Interpreter::foreign_byte`).
enum ForeignByte {
    /// A definite byte of the storage.
    Byte(u8),
    /// A byte of padding: inside the storage, covered by no
    /// field and no tag, with no definite value.
    Padding,
    /// A byte of storage that was never written.
    Uninit,
}

/// The layout the byte view of a value's storage descends by
/// (see `Interpreter::storage_byte`).
#[derive(Clone, Debug)]
pub(crate) enum ByteLayout {
    Scalar(ByteScalar),
    /// Elements of one layout repeated: (element layout,
    /// element size in bytes, element count).
    Seq(Box<ByteLayout>, usize, usize),
    /// An ADT instance by its rendered name, resolved through
    /// the recorded field layouts and debug shapes.
    Adt(String),
    /// A tuple's fields: (byte offset, field size, field
    /// layout) per field, and the tuple's total size. The
    /// positions no field covers are the tuple's padding.
    Fields(Vec<(usize, usize, ByteLayout)>, usize),
}

/// The verdict a judged byte-view position meets (see
/// `Interpreter::storage_byte`).
#[derive(Clone, Copy, Debug)]
enum ByteVerdict {
    /// The byte's storage was never written.
    Uninit,
    /// The position is outside the value's storage.
    Outside(usize),
    /// A write position falls in the padding between an
    /// ADT's fields: it has no storage to splice into. (A
    /// read of a padding position is not a verdict: it
    /// answers the indeterminate byte, see [`StorageByte`].)
    Padding(usize),
    /// A byte write into a `char` field assembled a value that
    /// is not a `char`.
    InvalidChar(u32),
}

/// What a judged byte-view position holds (see
/// `Interpreter::storage_byte`).
#[derive(Clone, Copy, Debug)]
enum StorageByte {
    /// A definite byte of the value's storage: a scalar's own
    /// byte, a field's byte, or an enum tag's byte.
    Byte(u8),
    /// A byte of an ADT's padding: the position is inside the
    /// value's storage but covered by no field and no tag, so
    /// it has no definite value. A read of it yields the value
    /// model's indeterminate value rather than an error or a
    /// fabricated byte.
    Padding,
}

/// The failure a value projector or place resolution reports
/// when an index step names a position past the end of the value
/// it ranges over. A projection only names a position; it is not
/// a checked operation. Checked accesses panic at their own site
/// -- the MIR `Assert` terminator for a source-level index, the
/// modelled `Index` operation for a library index -- before any
/// projection is evaluated, so a position past the stored value
/// was reached through an unchecked route (raw-pointer
/// arithmetic, `get_unchecked`, a bulk-memory intrinsic) and the
/// model holds no storage there. That is an explicit error in the
/// model's terms, never a fabricated guest panic: the guest
/// indexed nothing.
/// Whether an error is a projection bounds failure naming a
/// position past the stored value — the failure `index_oob`
/// reports. Position-judging consumers (the append point a tail
/// write targets in `seq_element_target`, an allocation's
/// unwritten prefix slot in `read_resolved`) discriminate on
/// this failure: the position still denotes its slot, whatever
/// form the failure takes. The explicit projection error is the
/// current form; the guest-panic form predates it, and the
/// modelled index operations still raise that form directly.
/// Whether an error is the missing-allocation failure
/// `missing_alloc` reports (a dereference naming an
/// allocation the store no longer holds). The same failure
/// also fires for a *live* raw block that simply has no
/// whole value at the read position (a partially written
/// allocation buffer with no recorded type has no whole
/// value to answer with); position-judging consumers
/// discriminate on the block's liveness, which the error
/// itself does not carry.
pub(crate) fn is_missing_alloc_error(e: &InterpError) -> bool {
    match e {
        InterpError::TypeMismatch {
            context,
            expected,
            found,
        } => {
            context == "dereference"
                && expected == "reference into a live allocation"
                && found.starts_with("reference into freed allocation #")
        }
        _ => false,
    }
}

pub(crate) fn is_index_oob_error(e: &InterpError) -> bool {
    match e {
        InterpError::Panic { message, .. } => {
            message.starts_with("index out of bounds: the len is ")
        }
        InterpError::UnsupportedProjection { kind } => {
            kind.contains("past the end of the stored value")
        }
        _ => false,
    }
}

pub(crate) fn index_oob(len: usize, index: usize) -> InterpError {
    InterpError::UnsupportedProjection {
        kind: format!(
            "index {index} past the end of the stored value (length {len})"
        ),
    }
}

/// Byte `index` of an integer value's little-endian
/// representation (see `Interpreter::seq_scalar`). The model's
/// word is 128 bits; a byte past it is outside every integer
/// type the model holds, so it is an explicit error rather
/// than a fabricated byte.
/// The scalar leaves of a structured scalar value (a vector
/// value's tree of integer/float/bool leaves inside its
/// aggregate wrappers), in storage order; `None` when any part
/// of the tree is not a scalar leaf or a plain aggregate over
/// them. Byte-granular bulk operations (the byte copy an
/// unaligned vector load lowers to) address such a value's
/// bytes, which the indexed access cannot express: the leaves'
/// widths are not recorded in the values themselves.
fn scalar_tree_leaves(value: &Value) -> Option<Vec<&Value>> {
    fn walk<'v>(value: &'v Value, out: &mut Vec<&'v Value>) -> Option<()> {
        match value {
            Value::Int(_) | Value::Uint(_) | Value::Float(_) | Value::Bool(_) => {
                out.push(value);
            }
            Value::Tuple(items) => {
                for item in items {
                    walk(item, out)?;
                }
            }
            Value::Enum { fields, .. } => {
                for field in fields {
                    walk(field, out)?;
                }
            }
            _ => return None,
        }
        Some(())
    }
    let mut out = Vec::new();
    walk(value, &mut out)?;
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Whether `value` is a structured scalar tree (an aggregate
/// over scalar leaves) rather than a plain scalar or a
/// sequence value the indexed access already handles.
pub(crate) fn is_scalar_tree(value: &Value) -> bool {
    matches!(value, Value::Tuple(_) | Value::Enum { .. })
        && scalar_tree_leaves(value).is_some()
}

/// The leaf width a byte view of a scalar tree uses: every
/// leaf must share one kind, and the total bit count must
/// divide evenly into a width the model can store. Vector
/// values — the trees this serves — are uniform by
/// construction (a `Simd<T, N>` storage array, a wrapper over
/// one scalar); a mixed tree has no honest byte view here and
/// keeps the plain access's outcome.
fn scalar_tree_leaf_width(leaves: &[&Value], total_bits: u32) -> Option<u32> {
    let count = leaves.len() as u32;
    if count == 0 || total_bits % count != 0 {
        return None;
    }
    let width = total_bits / count;
    let kind = leaves[0];
    if !leaves.iter().all(|leaf| {
        matches!(
            (kind, leaf),
            (Value::Int(_), Value::Int(_))
                | (Value::Uint(_), Value::Uint(_))
                | (Value::Float(_), Value::Float(_))
                | (Value::Bool(_), Value::Bool(_))
        )
    }) {
        return None;
    }
    match kind {
        Value::Int(_) | Value::Uint(_) if matches!(width, 8 | 16 | 32 | 64 | 128) => Some(width),
        Value::Float(_) if matches!(width, 32 | 64) => Some(width),
        Value::Bool(_) if width == 8 => Some(width),
        _ => None,
    }
}

/// Rebuild a scalar tree with its leaf bits taken from
/// `bytes` (little-endian, in storage order), preserving the
/// tree's shape and leaf kinds. `None` when the tree has no
/// uniform byte view (see [`scalar_tree_leaf_width`]).
pub(crate) fn byte_patch_tree(current: &Value, bytes: &[u8]) -> Option<Value> {
    let leaves = scalar_tree_leaves(current)?;
    let width = scalar_tree_leaf_width(&leaves, (bytes.len() as u32).checked_mul(8)?)?;
    let mut pos = 0usize;
    fn build(template: &Value, bytes: &[u8], width: u32, pos: &mut usize) -> Option<Value> {
        let nbytes = (width / 8) as usize;
        let take = |pos: &mut usize| -> Option<u128> {
            let mut bits = 0u128;
            for i in 0..nbytes {
                bits |= u128::from(*bytes.get(*pos + i)?) << (8 * i);
            }
            *pos += nbytes;
            Some(bits)
        };
        match template {
            Value::Int(_) => {
                let bits = take(pos)?;
                Some(Value::Int(wrap_signed(bits as i128, width)))
            }
            Value::Uint(_) => {
                let bits = take(pos)?;
                Some(Value::Uint(wrap_unsigned(bits, width)))
            }
            Value::Float(_) => {
                let bits = take(pos)?;
                Some(Value::Float(match width {
                    32 => crate::f128::f32_bits_to_f64_exact(bits as u32),
                    _ => f64::from_bits(bits as u64),
                }))
            }
            Value::Bool(_) => {
                let bits = take(pos)?;
                Some(Value::Bool(bits != 0))
            }
            Value::Tuple(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(build(item, bytes, width, pos)?);
                }
                Some(Value::Tuple(out))
            }
            Value::Enum { variant, fields } => {
                let mut out = Vec::with_capacity(fields.len());
                for field in fields {
                    out.push(build(field, bytes, width, pos)?);
                }
                Some(Value::Enum {
                    variant: *variant,
                    fields: out,
                })
            }
            _ => None,
        }
    }
    build(current, bytes, width, &mut pos)
}

/// Serialize a scalar tree to its little-endian bytes when it
/// has a uniform byte view of exactly `total` bytes (the
/// mirror of [`byte_patch_tree`], for a vector store's source).
pub(crate) fn tree_to_bytes(value: &Value, total: usize) -> Option<Vec<u8>> {
    let leaves = scalar_tree_leaves(value)?;
    let width = scalar_tree_leaf_width(&leaves, (total as u32).checked_mul(8)?)?;
    let nbytes = (width / 8) as usize;
    let mut out = Vec::with_capacity(total);
    for leaf in leaves {
        let bits: u128 = match leaf {
            Value::Int(i) => (*i as u128) & bit_mask(width),
            Value::Uint(u) => *u & bit_mask(width),
            Value::Float(f) => match width {
                32 => u128::from(crate::f128::f64_to_f32_bits_exact(*f)),
                _ => u128::from(f.to_bits()),
            },
            Value::Bool(b) => u128::from(*b),
            _ => return None,
        };
        for i in 0..nbytes {
            out.push((bits >> (8 * i)) as u8);
        }
    }
    if out.len() == total {
        Some(out)
    } else {
        None
    }
}

pub(crate) fn scalar_byte(value: &Value, index: usize) -> InterpResult<u8> {
    if index >= 16 {
        return Err(InterpError::UnsupportedProjection {
            kind: format!(
                "byte {index} of a scalar value is outside the model's word"
            ),
        });
    }
    let bits = match value {
        Value::Int(v) => *v as u128,
        Value::Uint(v) => *v,
        other => {
            return Err(InterpError::type_mismatch(
                "scalar byte access",
                "integer value",
                other.kind_name(),
            ));
        }
    };
    Ok((bits >> (index * 8)) as u8)
}

/// The integer value with byte `index` of its little-endian
/// representation replaced by `byte` (see
/// [`scalar_byte`]). The signed form keeps its two's-complement
/// word: patching a byte of a negative value patches the
/// representation the native write would touch.
pub(crate) fn scalar_with_byte(value: &Value, index: usize, byte: u8) -> InterpResult<Value> {
    if index >= 16 {
        return Err(InterpError::UnsupportedProjection {
            kind: format!(
                "byte {index} of a scalar value is outside the model's word"
            ),
        });
    }
    let shift = index * 8;
    let mask = !(0xFFu128 << shift);
    Ok(match value {
        Value::Int(v) => {
            Value::Int(((*v as u128 & mask) | ((byte as u128) << shift)) as i128)
        }
        Value::Uint(v) => Value::Uint((*v & mask) | ((byte as u128) << shift)),
        other => {
            return Err(InterpError::type_mismatch(
                "scalar byte access",
                "integer value",
                other.kind_name(),
            ));
        }
    })
}

/// Apply constant projection steps to a value (read direction).
/// The canonical value of a type that is zero-sized by its IR
/// shape alone (see `Interpreter::zst_local_value`): unit, tuples
/// of zero-sized types, arrays of zero-sized elements and empty
/// arrays, zero-capture closures, function items. ADT values need
/// the driver's shape tables and are only synthesized at
/// conversion time.
pub(crate) fn zst_value_of_ty(interp: &Interpreter, ty: &Ty) -> Option<Value> {
    match ty {
        Ty::Unit => Some(Value::Unit),
        Ty::Tuple(ts) => {
            let mut vals = Vec::with_capacity(ts.len());
            for t in ts {
                vals.push(zst_value_of_ty(interp, t)?);
            }
            Some(Value::Tuple(vals))
        }
        Ty::Array(_, 0) => Some(Value::Tuple(Vec::new())),
        Ty::Array(elem, n) if *n <= 4096 => {
            let v = zst_value_of_ty(interp, elem)?;
            Some(Value::Tuple(vec![v; *n as usize]))
        }
        Ty::Closure(def, 0) => Some(Value::Closure {
            def: def.clone(),
            env: Vec::new(),
        }),
        Ty::FnDef(name) => Some(Value::FnPtr(interp.fn_address(name))),
        _ => None,
    }
}

/// The bits of a scalar value's storage under a declared
/// scalar kind: the value serialized at its own declared
/// width — an `f32`'s bits are its `f32` pattern, not the
/// widened `f64` model's, and an `f16`'s its `f16` pattern.
/// `None` when the value does not hold a scalar of the kind.
/// The byte view's scalar arm (`Interpreter::storage_byte`)
/// and the projectors' declared-width byte arms (see
/// [`scalar_storage_byte_as`]) share this extraction.
/// The pointee spelling of a pointer tag (`*const T`,
/// `*mut T`, `&T`, `&mut T`, with an optional lifetime
/// after the `&`), when the tag names a pointer at all.
fn pointer_tag_pointee(tag: &str) -> Option<&str> {
    let mut rest = tag
        .strip_prefix("*const ")
        .or_else(|| tag.strip_prefix("*mut "))
        .or_else(|| tag.strip_prefix('&'))?;
    if let Some(after) = rest.strip_prefix('\'') {
        rest = after.split_once(' ')?.1;
    }
    let rest = rest.strip_prefix("mut ").unwrap_or(rest);
    Some(rest.trim())
}

/// Whether a pointer tag's pointee makes the pointer fat:
/// a slice, a `str`, or a trait object.
fn pointer_tag_fat(pointee: &str) -> bool {
    pointee.starts_with('[') || pointee == "str" || pointee.starts_with("dyn ")
}

fn scalar_bits_of_kind(value: &Value, kind: ByteScalar) -> Option<u128> {
    Some(match (kind, value) {
        (ByteScalar::Int(_), Value::Int(i)) => *i as u128,
        (ByteScalar::Uint(_), Value::Uint(u)) => *u,
        (ByteScalar::Char, Value::Uint(u)) => *u,
        (ByteScalar::Bool, Value::Bool(b)) => u128::from(*b),
        (ByteScalar::Float(FloatTy::F16), Value::Float(f)) => {
            u128::from(crate::f128::f64_to_f16_bits(*f))
        }
        (ByteScalar::Float(FloatTy::F32), Value::Float(f)) => {
            u128::from((*f as f32).to_bits())
        }
        (ByteScalar::Float(FloatTy::F64), Value::Float(f)) => u128::from(f.to_bits()),
        (ByteScalar::Float(FloatTy::F128), Value::Float128(bits)) => *bits,
        _ => return None,
    })
}

/// The declared scalar kind a position's type evidence
/// names, when it names a scalar at all: the scalar arms of
/// the byte view's layout resolution
/// (`Interpreter::byte_layout_of_ty`), in the form the
/// projectors' evidence takes — a `Ty`, not a resolved
/// layout.
pub(crate) fn byte_scalar_of_ty(ty: Option<&Ty>) -> Option<ByteScalar> {
    Some(match ty? {
        Ty::Bool => ByteScalar::Bool,
        Ty::Int(t) => ByteScalar::Int(*t),
        Ty::Uint(t) => ByteScalar::Uint(*t),
        Ty::Float(t) => ByteScalar::Float(*t),
        _ => return None,
    })
}

/// Whether a declared scalar kind is a float narrower than
/// the model's `f64` storage: the kinds whose declared bytes
/// the evidence-free scalar storage forms
/// ([`scalar_storage_byte`], [`scalar_storage_len`],
/// [`splice_scalar_storage_byte`]) do not describe, because
/// they serialize the widened `f64` bits. Every other kind's
/// evidence-free answers are already its declared ones (an
/// integer's low bytes, a boolean's byte, an `f128`'s raw
/// bits), so only these kinds make type evidence change a
/// byte arm's answer.
fn narrowed_float_kind(kind: ByteScalar) -> bool {
    matches!(
        kind,
        ByteScalar::Float(FloatTy::F16) | ByteScalar::Float(FloatTy::F32)
    )
}

/// [`scalar_storage_len`] under declared-kind evidence (see
/// [`byte_scalar_of_ty`]): a float storage narrower than the
/// model form is exactly its declared width long; every
/// other scalar keeps the evidence-free length.
pub(crate) fn scalar_storage_len_as(value: &Value, kind: Option<ByteScalar>) -> Option<usize> {
    match (kind, value) {
        (Some(kind), Value::Float(_)) if narrowed_float_kind(kind) => Some(kind.width()),
        _ => scalar_storage_len(value),
    }
}

/// [`scalar_storage_byte`] under declared-kind evidence (see
/// [`byte_scalar_of_ty`]): a float storage narrower than the
/// model form yields its own width's bytes, and no byte past
/// them; every other scalar keeps the evidence-free byte,
/// which is already its declared one.
pub(crate) fn scalar_storage_byte_as(value: &Value, kind: Option<ByteScalar>, idx: usize) -> Option<u8> {
    match (kind, value) {
        (Some(kind), Value::Float(_)) if narrowed_float_kind(kind) => {
            if idx >= kind.width() {
                return None;
            }
            let bits = scalar_bits_of_kind(value, kind)?;
            Some((bits >> (8 * idx)) as u8)
        }
        _ => scalar_storage_byte(value, idx),
    }
}

/// The number of bytes in a scalar value's storage, for the
/// byte-level view of that storage a raw byte pointer has (see
/// [`scalar_storage_byte`]). Integers ride in a 128-bit slot, so
/// their storage is the full 16 bytes; the guest only ever
/// addresses the bytes of the value's own declared width, which
/// are the low ones.
pub(crate) fn scalar_storage_len(value: &Value) -> Option<usize> {
    match value {
        Value::Bool(_) => Some(1),
        Value::Float(_) => Some(8),
        Value::Int(_) | Value::Uint(_) | Value::Float128(_) => Some(16),
        _ => None,
    }
}

/// Byte `idx` of a scalar value's storage, little-endian: the
/// byte a `*const u8` cast of the value's address reads at that
/// offset. Bulk byte copies move data in and out of scalar
/// buffers this way (SipHash's `Hasher::write` assembles its
/// next word in a `u64` local), so an index step applied to a
/// scalar value denotes this byte, the only element a scalar's
/// storage has. `None` for a non-scalar value or an index past
/// the storage.
pub(crate) fn scalar_storage_byte(value: &Value, idx: usize) -> Option<u8> {
    let len = scalar_storage_len(value)?;
    if idx >= len {
        return None;
    }
    let bits: u128 = match value {
        Value::Bool(b) => u128::from(*b),
        Value::Int(i) => *i as u128,
        Value::Uint(u) => *u,
        Value::Float(f) => u128::from(f.to_bits()),
        Value::Float128(bits) => *bits,
        _ => return None,
    };
    Some((bits >> (8 * idx)) as u8)
}

/// The byte a written value carries when it is a byte value: a
/// `u8` (or an `i8`, or a `bool`) written through a byte pointer.
pub(crate) fn value_as_storage_byte(value: &Value) -> Option<u8> {
    match value {
        Value::Uint(u) if *u <= 0xff => Some(*u as u8),
        Value::Int(i) if (-128..=127).contains(i) => Some(*i as u8),
        Value::Bool(b) => Some(*b as u8),
        _ => None,
    }
}

/// Splice `byte` into byte `idx` of a scalar value's storage
/// (see [`scalar_storage_byte`]), in place. An unwritten slot is
/// zero storage for this purpose: a buffer being filled byte by
/// byte is written whole before it is read, so the bytes the
/// fill has not reached yet are never observed. Returns whether
/// the splice applied (the slot held a scalar, or no value, and
/// the index is inside the storage).
fn splice_scalar_storage_byte(slot: &mut Value, idx: usize, byte: u8) -> bool {
    let len = match &*slot {
        Value::Uninit => 16,
        other => match scalar_storage_len(other) {
            Some(len) => len,
            None => return false,
        },
    };
    if idx >= len {
        return false;
    }
    let bits: u128 = match &*slot {
        Value::Bool(b) => u128::from(*b),
        Value::Int(i) => *i as u128,
        Value::Uint(u) => *u,
        Value::Float(f) => u128::from(f.to_bits()),
        Value::Float128(bits) => *bits,
        _ => 0,
    };
    let bits = (bits & !(0xffu128 << (8 * idx))) | (u128::from(byte) << (8 * idx));
    *slot = match &*slot {
        Value::Bool(_) => Value::Bool(bits != 0),
        Value::Int(_) => Value::Int(bits as i128),
        Value::Float(_) => Value::Float(f64::from_bits(bits as u64)),
        Value::Float128(_) => Value::Float128(bits),
        _ => Value::Uint(bits),
    };
    true
}

/// [`splice_scalar_storage_byte`] under declared-kind
/// evidence (see [`byte_scalar_of_ty`]): a byte written into
/// a float storage narrower than the model form splices into
/// the storage's own width's bits — the write side of
/// [`scalar_storage_byte_as`], with the same bit conventions
/// as the byte view's write arm
/// (`Interpreter::splice_storage_byte`). A byte position
/// past the declared width does not apply. Every other
/// scalar keeps the evidence-free splice, whose widening
/// assumption is already its declared behaviour there.
pub(crate) fn splice_scalar_storage_byte_as(
    slot: &mut Value,
    kind: Option<ByteScalar>,
    idx: usize,
    byte: u8,
) -> bool {
    // A byte position at or past the declared width is not a
    // byte of this scalar's storage: splicing there would
    // widen the stored value past its type (the model's word
    // is wider than every declared integer width), corrupting
    // the value the storage holds. The evidence-free splice
    // below keeps the widened-word convention for callers
    // without declared-kind evidence.
    if let Some(kind) = kind {
        if idx >= kind.width() {
            return false;
        }
    }
    match (kind, &*slot) {
        (Some(kind), Value::Float(f)) if narrowed_float_kind(kind) => {
            if idx >= kind.width() {
                return false;
            }
            let shift = 8 * idx;
            let splice = |bits: u128| -> u128 {
                (bits & !(0xffu128 << shift)) | (u128::from(byte) << shift)
            };
            *slot = match kind {
                ByteScalar::Float(FloatTy::F16) => {
                    let bits = splice(u128::from(crate::f128::f64_to_f16_bits(*f)));
                    Value::Float(crate::f128::f16_bits_to_f64(bits as u16))
                }
                ByteScalar::Float(FloatTy::F32) => {
                    let bits = splice(u128::from(crate::f128::f64_to_f32_bits_exact(*f)));
                    Value::Float(crate::f128::f32_bits_to_f64_exact(bits as u32))
                }
                _ => unreachable!("narrowed float kind checked"),
            };
            true
        }
        _ => splice_scalar_storage_byte(slot, idx, byte),
    }
}

/// The field values of a `Ref` / `RefMut` guard value: field 0
/// is the reference to the cell's value, field 1 the reference
/// to the borrow-flag `Cell`. Both guard shapes in circulation
/// are accepted — the modelled two-field aggregate the borrow
/// builtins build (`refcell_guard`), and core's real layout,
/// whose `RefMut` form carries a trailing `PhantomData` marker
/// field past the two reference fields. The marker holds no
/// borrow state, so fields past the first two are ignored.
pub(crate) fn refcell_guard_fields(guard: &Value) -> Option<&[Value]> {
    match guard {
        Value::Enum { fields, .. } if fields.len() >= 2 => Some(fields),
        _ => None,
    }
}

/// The reference a `Ref` / `RefMut` guard field holds, peeling
/// the single-field wrapper aggregates core's real layout stores
/// it under: the guard the borrow builtins build holds each
/// reference bare, but a guard a converted guest body built from
/// core's own definitions wraps the value reference in
/// `NonNull<T>` and the borrow-flag reference in
/// `BorrowRef` / `BorrowRefMut`, each a one-field struct in this
/// value model. (The fmt engine applies the same descent to a
/// guard's first field.)
pub(crate) fn refcell_guard_ref(field: &Value) -> Option<&RefTarget> {
    let mut cur = field;
    loop {
        match cur {
            Value::Ref(target) => return Some(target),
            Value::Enum { fields, .. } if fields.len() == 1 => cur = &fields[0],
            _ => return None,
        }
    }
}

/// The reference a guard's value field (field 0) denotes, in
/// the spelling the guard's consumers are written against.
/// The modelled guard stores the reference to the cell's value
/// through the `UnsafeCell` wrapper (the cell target extended
/// by `[Field(1), Field(0)]`); a guard core's own borrow bodies
/// built stores the `NonNull` that `UnsafeCell::get` produced --
/// the same place with the cast's spelling, the `UnsafeCell`
/// field itself (`[Field(1)]`), one projection step shallower.
/// The two spellings denote the same storage, but the value
/// machinery below the guard deref reads and writes through the
/// reference with the value's own type, where the shallower
/// spelling lands on the wrapper aggregate instead. When the
/// guard's flag reference (field 1) shows the value reference
/// is exactly its sibling shallower spelling -- the flag target
/// is the cell target extended by `[Field(0)]`, the value
/// target the same cell target extended by `[Field(1)]` --
/// extend the value target through the wrapper so both guard
/// shapes reach consumers identically. Any other shape (a
/// `Ref::map` component reference, a dyn-based guard, a value
/// target with no projection root in common with the flag
/// target) is returned as peeled.
pub(crate) fn refcell_guard_value_target(fields: &[Value]) -> Option<RefTarget> {
    let value = refcell_guard_ref(&fields[0])?;
    let deep = fields
        .get(1)
        .and_then(refcell_guard_ref)
        .and_then(|flag| {
            let (vroot, vproj) = target_root_projection(value)?;
            let (froot, fproj) = target_root_projection(flag)?;
            if vroot != froot || fproj.len() != vproj.len() {
                return None;
            }
            let (fcell, fstep) = fproj.split_at(fproj.len() - 1);
            let (vcell, vstep) = vproj.split_at(vproj.len() - 1);
            if fcell == vcell
                && fstep == [RefProj::Field(0)]
                && vstep == [RefProj::Field(1)]
            {
                value.projected(RefProj::Field(0))
            } else {
                None
            }
        });
    Some(deep.unwrap_or_else(|| value.clone()))
}

/// The root identity and projection of a projection-carrying
/// reference target, for the sibling-spelling comparison in
/// [`refcell_guard_value_target`]: two targets share a root
/// when they name the same frame place, static, or allocation.
/// A constant-aggregate target's root is its stored value,
/// which carries no identity two references can share, so it
/// reports no root.
fn target_root_projection(target: &RefTarget) -> Option<(String, &[RefProj])> {
    match target {
        RefTarget::Place {
            frame,
            local,
            projection,
        } => Some((format!("place:{frame}:{local}"), projection)),
        RefTarget::Static { name, projection } => {
            Some((format!("static:{name}"), projection))
        }
        RefTarget::Alloc { id, projection } => {
            Some((format!("alloc:{id}"), projection))
        }
        _ => None,
    }
}

/// Extend a `RefCell` place target with a field path inside the
/// cell. Only place targets can be extended; guard construction
/// starts from `Interpreter::refcell_place`, which has already
/// rejected the rest.
pub(crate) fn refcell_sub_target(cell: &RefTarget, path: &[RefProj]) -> RefTarget {
    match cell {
        RefTarget::Place {
            frame,
            local,
            projection,
        } => {
            let mut projection = projection.clone();
            projection.extend_from_slice(path);
            RefTarget::Place {
                frame: *frame,
                local: *local,
                projection,
            }
        }
        RefTarget::Static { name, projection } => {
            let mut projection = projection.clone();
            projection.extend_from_slice(path);
            RefTarget::Static {
                name: name.clone(),
                projection,
            }
        }
        RefTarget::Alloc { id, projection } => {
            let mut projection = projection.clone();
            projection.extend_from_slice(path);
            RefTarget::Alloc {
                id: *id,
                projection,
            }
        }
        // Unreachable through `refcell_place`; keep the target as-is
        // rather than panicking in the model.
        other => other.clone(),
    }
}

/// The element type tag a recorded `Vec` instance tag names
/// (`std::vec::Vec<u32, std::alloc::Global>` names `u32`):
/// the first generic argument, split at the first comma the
/// argument list's own nesting does not contain. `None` for
/// a tag that is not a Vec instance spelling.
fn vec_elem_tag(tag: &str) -> Option<String> {
    let tag = tag.trim();
    let rest = tag
        .strip_prefix("std::vec::Vec<")
        .or_else(|| tag.strip_prefix("alloc::vec::Vec<"))?;
    if !rest.ends_with('>') {
        return None;
    }
    let mut depth = 0i32;
    for (i, c) in rest.char_indices() {
        match c {
            '<' => depth += 1,
            '>' => depth -= 1,
            ',' if depth == 0 => {
                let elem = rest[..i].trim();
                if elem.is_empty() {
                    return None;
                }
                return Some(elem.to_string());
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::UintTy;

    /// The two-ADT fixture the byte-construction tests run
    /// on: `Look`, a fieldless enum under a four-byte direct
    /// tag whose discriminants are 1 / 2 / 256, and `Kind`,
    /// a niche-encoded enum whose untagged variant carries
    /// a word at offset 0 and whose one niche variant
    /// carries a `Look` at offset 8 (the shape of
    /// `regex_syntax::hir::HirKind` reduced to the fields
    /// that matter here).
    fn program() -> Program {
        let mut p = Program::default();
        p.adt_layouts.insert("Look".to_string(), (4, 4));
        p.adt_field_layouts.insert(
            "Look".to_string(),
            vec![vec![], vec![], vec![]],
        );
        p.adt_tag_layouts.insert(
            "Look".to_string(),
            sparagmos_mir::EnumTag {
                offset: 0,
                size: 4,
                discriminants: vec![1, 2, 256],
            },
        );
        p.adt_field_tys.insert(
            "Look".to_string(),
            vec![vec![], vec![], vec![]],
        );
        p.adt_layouts.insert("Kind".to_string(), (16, 8));
        p.adt_field_layouts.insert(
            "Kind".to_string(),
            vec![vec![(0, 8)], vec![(8, 4)]],
        );
        p.adt_niches.insert(
            "Kind".to_string(),
            sparagmos_mir::EnumNiche {
                untagged_variant: 0,
                niche_variants: (1, 1),
                niche_start: 3,
                tag_field: 0,
                tag_bits: 64,
                niche_offset: 0,
            },
        );
        p.adt_field_tys.insert(
            "Kind".to_string(),
            vec![
                vec![Some(Ty::Uint(UintTy::U64))],
                vec![Some(Ty::Adt("Look".to_string()))],
            ],
        );
        p
    }

    /// A fieldless enum's value is its tag: constructing it
    /// from a byte image whose tag names the third variant
    /// (discriminant 256, bytes 0,1,0,0) must produce that
    /// variant. The byte-at-a-time splice alone cannot get
    /// there -- the first byte it lays over the skeleton's
    /// discriminant 1 passes through 0, which names no
    /// variant -- so the construction judges the tag as a
    /// whole first.
    #[test]
    fn construct_fieldless_enum_from_multi_byte_tag() {
        let program = program();
        let interp = Interpreter::new(&program);
        let bytes: Vec<Option<u8>> =
            vec![Some(0), Some(1), Some(0), Some(0)];
        assert_eq!(
            interp.construct_from_bytes(&Ty::Adt("Look".to_string()), &bytes),
            Some(Value::Enum {
                variant: 2,
                fields: Vec::new(),
            }),
        );
    }

    /// A niche variant's payload lives in the byte image
    /// at its field spans: constructing the niche-encoded
    /// `Kind` from an image holding the niche word (3) and
    /// the `Look` tag (256) at offset 8 must produce the
    /// variant with its field constructed, not the
    /// uninitialised marker the niche arm used to return
    /// for every field.
    #[test]
    fn construct_niche_variant_fields_from_spans() {
        let program = program();
        let interp = Interpreter::new(&program);
        let mut bytes: Vec<Option<u8>> = vec![None; 16];
        for (i, b) in 3u64.to_le_bytes().iter().enumerate() {
            bytes[i] = Some(*b);
        }
        bytes[8] = Some(0);
        bytes[9] = Some(1);
        bytes[10] = Some(0);
        bytes[11] = Some(0);
        assert_eq!(
            interp.construct_from_bytes(&Ty::Adt("Kind".to_string()), &bytes),
            Some(Value::Enum {
                variant: 1,
                fields: vec![Value::Enum {
                    variant: 2,
                    fields: Vec::new(),
                }],
            }),
        );
    }

    /// The write side of the same round trip: the byte
    /// image of a niche variant carrying a payload must
    /// never be the bare niche word alone -- an image
    /// with only the word determined leaves every later
    /// construction of the value with uninitialised
    /// fields. The walk may decline the image (the
    /// access then falls to the ordinary path), but an
    /// image it does produce holds the payload's bytes
    /// at their spans alongside the niche word.
    #[test]
    fn written_image_of_niche_variant_keeps_payload() {
        let program = program();
        let interp = Interpreter::new(&program);
        let value = Value::Enum {
            variant: 1,
            fields: vec![Value::Enum {
                variant: 2,
                fields: Vec::new(),
            }],
        };
        if let Some(image) =
            interp.written_value_bytes(&value, &Ty::Adt("Kind".to_string()), 16)
        {
            let word: Vec<Option<u8>> =
                3u64.to_le_bytes().iter().map(|b| Some(*b)).collect();
            assert_eq!(&image[0..8], word.as_slice());
            assert_eq!(
                &image[8..12],
                [Some(0), Some(1), Some(0), Some(0)].as_slice()
            );
        }
    }

    /// The fixture for the typed-store test: `Wrap`, a
    /// struct holding a `Kind` and a counter, where `Kind`
    /// is a niche-encoded enum in `HirKind`'s shape -- the
    /// untagged variant (index 1) carries a word at offset
    /// 0, and the niche variants are 0 (no fields) and 2
    /// (a `Look` at offset 8), encoded in that word as
    /// `niche_start + (variant - niche_variants.0)`.
    fn wrap_program() -> Program {
        let mut p = program();
        p.adt_layouts.insert("Kind".to_string(), (40, 8));
        p.adt_field_layouts.insert(
            "Kind".to_string(),
            vec![vec![], vec![(0, 8)], vec![(8, 4)]],
        );
        p.adt_niches.insert(
            "Kind".to_string(),
            sparagmos_mir::EnumNiche {
                untagged_variant: 1,
                niche_variants: (0, 2),
                niche_start: 3,
                tag_field: 0,
                tag_bits: 64,
                niche_offset: 0,
            },
        );
        p.adt_field_tys.insert(
            "Kind".to_string(),
            vec![
                vec![],
                vec![Some(Ty::Uint(UintTy::U64))],
                vec![Some(Ty::Adt("Look".to_string()))],
            ],
        );
        // The field type tags the byte view's layout walk
        // reads (`adt_field_tag` consults the debug
        // shapes): without them the walk cannot price the
        // `Kind` field's layout and declines the access
        // before the mechanism under test.
        let field = |ty: &str| sparagmos_mir::AdtDebugField {
            name: None,
            ty: ty.to_string(),
        };
        let variant = |name: &str, fields: Vec<sparagmos_mir::AdtDebugField>| {
            sparagmos_mir::AdtDebugVariant {
                name: name.to_string(),
                fields,
            }
        };
        p.adt_debug_shapes.insert(
            "Look".to_string(),
            sparagmos_mir::AdtDebugShape {
                kind: sparagmos_mir::AdtShapeKind::Enum,
                variants: vec![
                    variant("A", vec![]),
                    variant("B", vec![]),
                    variant("C", vec![]),
                ],
            },
        );
        p.adt_debug_shapes.insert(
            "Kind".to_string(),
            sparagmos_mir::AdtDebugShape {
                kind: sparagmos_mir::AdtShapeKind::Enum,
                variants: vec![
                    variant("Empty", vec![]),
                    variant("Class", vec![field("u64")]),
                    variant("Cap", vec![field("Look")]),
                ],
            },
        );
        p.adt_debug_shapes.insert(
            "Wrap".to_string(),
            sparagmos_mir::AdtDebugShape {
                kind: sparagmos_mir::AdtShapeKind::Struct,
                variants: vec![variant(
                    "Wrap",
                    vec![field("Kind"), field("u32")],
                )],
            },
        );
        p.adt_layouts.insert("Wrap".to_string(), (48, 8));
        p.adt_field_layouts.insert(
            "Wrap".to_string(),
            vec![vec![(0, 40), (40, 4)]],
        );
        p.adt_field_tys.insert(
            "Wrap".to_string(),
            vec![vec![
                Some(Ty::Adt("Kind".to_string())),
                Some(Ty::Uint(UintTy::U32)),
            ]],
        );
        p
    }

    /// A whole-value store of one variant of a
    /// niche-encoded enum into a field of its containing
    /// struct, through a mutable reference (the
    /// `mem::replace(&mut self.kind, Kind::Empty)` inside
    /// a by-value destructuring method): the storage at
    /// the target position already holds a value of the
    /// written type in typed form, so the store is the
    /// ordinary path's. The byte view used to claim it
    /// (the access's root type is the enum, the target's
    /// birth is the struct) and splice the written tag
    /// word into the value: the word covers no field of
    /// the current variant, so it landed in the value's
    /// retained image and the variant never changed --
    /// the store silently kept the old variant, and the
    /// method's trailing drop of the consumed `self` then
    /// acted on the stale tree (the corruption that
    /// emptied capture pointees in `regex-syntax`'s
    /// `Hir::into_parts` rebuild).
    #[test]
    fn niche_enum_field_store_through_ref_replaces_the_variant() {
        let mut program = wrap_program();
        let body = Body::new(
            "guest::into_kind",
            0,
            vec![
                Ty::Unit,
                Ty::Adt("Wrap".to_string()),
                Ty::Ref(Box::new(Ty::Adt("Kind".to_string()))),
            ],
            vec![],
        );
        program.add_function(body.clone());
        let interp = Interpreter::new(&program);
        let frame = Frame {
            id: 7,
            func: "guest::into_kind".to_string(),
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
        let mut frames = vec![frame];
        let cap = Value::Enum {
            variant: 2,
            fields: vec![Value::Enum {
                variant: 2,
                fields: Vec::new(),
            }],
        };
        let wrap = Value::Enum {
            variant: 0,
            fields: vec![cap, Value::Uint(0)],
        };
        interp
            .store_local(&frames, &frames[0], 1, wrap)
            .expect("store the Wrap local");
        let reference = Value::Ref(crate::value::RefTarget::Place {
            frame: 7,
            local: 1,
            projection: vec![crate::value::RefProj::Field(0)],
        });
        interp
            .store_local(&frames, &frames[0], 2, reference)
            .expect("store the reference local");
        let place = Place {
            local: Local(2),
            projection: vec![ProjectionElem::Deref],
        };
        let empty = Value::Enum {
            variant: 0,
            fields: Vec::new(),
        };
        let target = Resolved::Place {
            frame_pos: 0,
            local: 1,
            projection: vec![crate::value::RefProj::Field(0)],
        };
        interp
            .write_place(&mut frames, &body, &place, empty.clone())
            .expect("the store through the reference succeeds");
        let stored = interp
            .load_local(&frames[0], 1)
            .expect("read the Wrap local back");
        let Value::Enum { fields, .. } = &stored else {
            panic!("the Wrap local must stay an aggregate: {stored:?}");
        };
        assert_eq!(
            fields[0], empty,
            "the field store must replace the variant, not retain the old one"
        );
    }
}


/// The bytes a self-contained flat byte value holds, in
/// element form: a byte string's bytes, a dense byte
/// vector's stored prefix (its length, not its capacity --
/// the unstored tail is uninitialised, not bytes), a byte
/// string value's bytes, or a tuple of byte elements.
/// Anything else (a value holding non-byte items, above
/// all) is not a flat byte storage.
/// The target without its trailing projection step.
fn truncate_trailing_step(target: &Resolved) -> Resolved {
    match target {
        Resolved::Place {
            frame_pos,
            local,
            projection,
        } => Resolved::Place {
            frame_pos: *frame_pos,
            local: *local,
            projection: projection[..projection.len() - 1].to_vec(),
        },
        Resolved::Static { name, projection } => {
            Resolved::Static {
                name: name.clone(),
                projection: projection[..projection.len() - 1]
                    .to_vec(),
            }
        }
        Resolved::Alloc { id, projection } => Resolved::Alloc {
            id: *id,
            projection: projection[..projection.len() - 1].to_vec(),
        },
        Resolved::Value(base, projection) => Resolved::Value(
            base.clone(),
            projection[..projection.len() - 1].to_vec(),
        ),
    }
}

impl Interpreter<'_> {
    /// The layout a regrouped composition denominates by:
    /// the element type resolved to a recorded instance
    /// and its size. A bare ADT name (the IR types drop
    /// generic arguments) with several recorded instances
    /// resolves when every instance shares the size -- the
    /// composition denominates bytes, and the instances of
    /// a byte-wrapper family (the endian wrappers above
    /// all) differ only in the phantom parameter, so the
    /// shared size is the layout's. Instances that
    /// disagree, or no instance at all, decline.
    pub(crate) fn regroup_elem_layout(
        &self,
        elem_ty: &Ty,
    ) -> Option<(Ty, usize)> {
        if let Some(size) = self.ty_size_full(elem_ty) {
            let resolved = match elem_ty {
                Ty::Adt(name) => self
                    .adt_instance_key(name)
                    .map(Ty::Adt)
                    .unwrap_or_else(|| elem_ty.clone()),
                _ => elem_ty.clone(),
            };
            return Some((
                resolved,
                usize::try_from(size).ok()?,
            ));
        }
        let Ty::Adt(name) = elem_ty else {
            return None;
        };
        let program = self.program();
        let mut representative: Option<String> = None;
        let mut size: Option<u64> = None;
        for (key, &(candidate_size, _)) in
            program.adt_layouts.iter()
        {
            if key.split('<').next().unwrap_or(key.as_str())
                != name.as_str()
            {
                continue;
            }
            match size {
                None => {
                    size = Some(candidate_size);
                    representative = Some(key.clone());
                }
                Some(agreed) if agreed == candidate_size => {}
                Some(_) => return None,
            }
        }
        let size = usize::try_from(size?).ok()?;
        Some((Ty::Adt(representative?), size))
    }
}

pub(crate) fn flat_value_bytes(value: &Value) -> Option<Vec<u8>> {
    match value {
        Value::Bytes(b) => Some(b.clone()),
        Value::Str(text) => Some(text.as_bytes().to_vec()),
        Value::ByteVec { bytes, len, .. } => {
            let stored = usize::try_from(*len).ok()?;
            if stored > bytes.len() {
                return None;
            }
            Some(bytes[..stored].to_vec())
        }
        Value::Tuple(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    Value::Uint(v) if *v <= 255 => {
                        out.push(*v as u8)
                    }
                    _ => return None,
                }
            }
            Some(out)
        }
        _ => None,
    }
}
