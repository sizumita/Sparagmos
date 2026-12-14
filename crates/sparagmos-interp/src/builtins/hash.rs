//! HashMap/HashSet storage walks shared by the collection builtins.



use super::*;
use crate::interp::Interpreter;
use crate::value::{RefProj, RefTarget, Value};

impl<'a> Interpreter<'a> {
    /// The `(key, value)` entries of a hash collection value (a
    /// `HashMap`, or a `HashSet` through its inner map), in bucket
    /// order. The walk reads the raw table the way hashbrown lays
    /// it out in this model: one allocation holds the buckets and
    /// the control bytes; the control pointer's projection names
    /// the slot where the control bytes begin, and the buckets sit
    /// in the slots before it, addressed from the control pointer
    /// the way the table's own pointer arithmetic addresses them:
    /// bucket `i`'s pair ends one bucket width further from the
    /// control bytes than bucket `i + 1`'s. The region is padded
    /// before its first bucket up to the control region's
    /// alignment, so the control offset only bounds the bucket
    /// width: the width is the region's even split when there is
    /// no padding, and otherwise one of the narrower widths whose
    /// padded region ends at the same offset. A candidate width is
    /// accepted only when every pair-shaped slot in the region
    /// sits at one of its bucket starts, so a deleted bucket's
    /// stale pair cannot be read as a live entry at a wider
    /// candidate's offset. A bucket is live when its slot holds a
    /// pair and its control byte is a hash byte (below the
    /// empty/deleted sentinels). `None` when the value does not
    /// read as a hash collection in this model, so the caller
    /// keeps its existing behaviour. (The debugger's pretty
    /// printers in `debug::printers` read through this same
    /// walk, so every reader of a table sees one entry set.)
    pub(crate) fn hash_map_entries(
        &self,
        value: &Value,
        is_set: bool,
    ) -> Option<Vec<(Value, Value)>> {
        let base = hash_agg_fields(value)?.first()?;
        let map = if is_set {
            hash_agg_fields(base)?.first()?
        } else {
            base
        };
        let table = hash_agg_fields(map)?.get(1)?;
        let inner = hash_agg_fields(table)?.first()?;
        let inner_fields = hash_agg_fields(inner)?;
        if inner_fields.len() != 4 {
            return None;
        }
        let mask = hash_agg_uint(inner_fields.first()?)?;
        let size = hash_agg_uint(inner_fields.get(3)?)?;
        if size == 0 {
            return Some(Vec::new());
        }
        // A handle-held table in the entry-tuple form: the
        // fiction holds the table as the tuple of its
        // pairs, with no control region at all (the form a
        // modelled growth out of the empty singleton
        // leaves). Its pairs are the entries when their
        // count is the table's own item count. This reading
        // stands before the control-position resolution
        // below: a handle-held block has no control position
        // to resolve -- its control pointer can travel in
        // the byte-offset spelling the resolution refuses
        // for handle-held blocks (their slots are tuple
        // items, not byte positions), and whether the
        // block still sits in the handle table at all
        // depends on whether the insert execution promoted
        // it into memory, which the entry's hash selects.
        // The stored pairs are the entries either way, so
        // the walk reads them here, ahead of the position
        // work only a memory-resident (or slot-tuple) table
        // needs.
        if let Some((held_id, _)) =
            hash_wrapped_alloc_ref(inner_fields.get(1)?)
        {
            if self.alloc_is_handle_held(held_id) {
                if let Ok(stored) = self.alloc_base(held_id) {
                    if let Value::Tuple(items) = &stored {
                        if items.len() as u128 == size
                            && items.iter().all(|item| {
                                matches!(
                                    item,
                                    Value::Tuple(pair)
                                        if pair.len() == 2
                                )
                            })
                        {
                            return Some(
                                items
                                    .iter()
                                    .map(|item| {
                                        let Value::Tuple(pair) =
                                            item
                                        else {
                                            unreachable!()
                                        };
                                        (
                                            pair[0].clone(),
                                            pair[1].clone(),
                                        )
                                    })
                                    .collect(),
                            );
                        }
                    }
                }
            }
        }
        // The control position, in whichever form the
        // control pointer travels: the allocation form
        // (an allocation reference whose projection's
        // last index step names the control slot), the
        // allocation form's byte spelling (a byte-offset
        // step over position-zero steps names the control
        // region's byte position outright -- the spelling
        // byte arithmetic over the table's base keeps when
        // the block carries no denomination of its own; it
        // denominates a memory-resident block's slots,
        // whose positions are byte offsets, while a
        // handle-held block's slots are its tuple items,
        // which only the index spelling denominates), or
        // the address form -- the bare guest address the
        // pointer field holds when the collection
        // aggregate was loaded out of memory bytes (a
        // frame slot's codec load, which can only spell
        // a pointer by its address), resolved to the
        // allocation it lands in and its byte offset
        // there (see `hash_ctrl_address`).
        let (id, ctrl_index) = match hash_wrapped_alloc_ref(
            inner_fields.get(1)?,
        )
        .and_then(|(id, projection)| {
            projection
                .iter()
                .rev()
                .find_map(|step| match step {
                    RefProj::Index(i) => Some(*i as usize),
                    _ => None,
                })
                .map(|index| (id, index))
                .or_else(|| {
                    if self.alloc_is_handle_held(id) {
                        return None;
                    }
                    let (last, head) = projection.split_last()?;
                    let RefProj::ByteOffset(d) = last else {
                        return None;
                    };
                    let zero = |step: &RefProj| match step {
                        RefProj::Index(0) => true,
                        RefProj::ByteOffset(0) => true,
                        _ => false,
                    };
                    if head.iter().all(zero) {
                        usize::try_from(*d)
                            .ok()
                            .map(|index| (id, index))
                    } else {
                        None
                    }
                })
        }) {
            Some(pair) => pair,
            None => self.hash_ctrl_address(inner_fields.get(1)?)?,
        };
        let num_buckets = usize::try_from(mask + 1).ok()?;
        if num_buckets == 0 {
            return None;
        }
        // The block's slot sequence: the handle-held form
        // holds it as a tuple; a memory-resident raw table
        // block's slots are read back from its bytes (the
        // element values at their byte positions, the
        // control region as raw bytes), the same sequence
        // over the block's real contents.
        // (The handle-held entry-tuple form was served
        // above, before the control position was resolved;
        // a handle-held block that reaches here holds the
        // slot sequence as a tuple.)
        let memory_slots;
        let stored;
        let slots: &[Value] = if self.alloc_is_handle_held(id) {
            stored = self.alloc_base(id).ok()?;
            match &stored {
                Value::Tuple(items) => items,
                _ => return None,
            }
        } else {
            memory_slots = self.elem_block_slot_values(id, ctrl_index)?;
            &memory_slots
        };
        // One walk at a candidate bucket width: the entries in
        // bucket order, when every live control byte's bucket
        // holds a pair and the live count is the item count.
        let walk = |width: usize| -> Option<Vec<(Value, Value)>> {
            let mut entries = Vec::new();
            for i in 0..num_buckets {
                let ctrl = slots.get(ctrl_index + i)?;
                let ctrl_byte = match hash_unwrap_element(ctrl) {
                    Value::Uint(b) => b,
                    _ => return None,
                };
                if ctrl_byte >= 0x80 {
                    continue;
                }
                let pos = ctrl_index.checked_sub((i + 1) * width)?;
                let pair = match slots.get(pos)? {
                    Value::Tuple(items) if items.len() == 2 => items,
                    _ => return None,
                };
                entries.push((pair[0].clone(), pair[1].clone()));
            }
            if entries.len() as u128 != size {
                return None;
            }
            // The width must also account for every pair-shaped
            // slot in the region: a pair this partition does not
            // place at a bucket start belongs to another width's
            // buckets — a deleted bucket's stale pair sits at its
            // own bucket start, and a wider candidate reads it as
            // a nearer bucket's entry, passing the shape and
            // count checks above with a removed entry in place of
            // a live one. Only the true width places every pair
            // in the region at one of its bucket starts.
            let region_start = ctrl_index - num_buckets * width;
            for j in region_start..ctrl_index {
                let is_pair = matches!(
                    slots.get(j),
                    Some(Value::Tuple(items)) if items.len() == 2
                );
                if is_pair && (ctrl_index - j) % width != 0 {
                    return None;
                }
            }
            Some(entries)
        };
        // The even split first (exact for unpadded tables), then
        // the remaining widths whose region — padded before its
        // first bucket by less than the control alignment, at
        // most 64 slots — ends at the same control offset,
        // widest first.
        let mut widths: Vec<usize> = Vec::new();
        if ctrl_index % num_buckets == 0 && ctrl_index / num_buckets > 0 {
            widths.push(ctrl_index / num_buckets);
        }
        let widest = ctrl_index / num_buckets;
        let narrowest = if ctrl_index >= 64 {
            (ctrl_index - 64) / num_buckets + 1
        } else {
            1
        };
        for w in (narrowest..=widest).rev() {
            if !widths.contains(&w) {
                widths.push(w);
            }
        }
        for width in widths {
            if let Some(entries) = walk(width) {
                return Some(entries);
            }
        }
        None
    }
}

impl<'a> Interpreter<'a> {
    /// The raw table's control position when the control
    /// pointer travels as a raw guest address: the
    /// allocation the address lands in and the control
    /// bytes' offset within it. The block must be
    /// memory-resident -- a handle-held block's control
    /// pointer travels in the allocation form the walk
    /// resolves directly, never as a bare address, and
    /// its slot positions are not byte offsets.
    fn hash_ctrl_address(&self, value: &Value) -> Option<(u64, usize)> {
        let mut cur = value;
        let addr = loop {
            match cur {
                Value::Ref(RefTarget::Address(addr)) => break *addr,
                Value::Enum { fields, .. } if fields.len() == 1 => {
                    cur = &fields[0];
                }
                _ => return None,
            }
        };
        let (id, offset) = self.alloc_at_heap_address(addr)?;
        if self.alloc_is_handle_held(id) {
            return None;
        }
        Some((id, usize::try_from(offset).ok()?))
    }
}

/// The fields of an aggregate value (an ADT value in this
/// model), when it is one.
fn hash_agg_fields(value: &Value) -> Option<&Vec<Value>> {
    match value {
        Value::Enum { fields, .. } => Some(fields),
        _ => None,
    }
}

/// The integer an aggregate field holds, when it is one.
fn hash_agg_uint(value: &Value) -> Option<u128> {
    match value {
        Value::Uint(n) => Some(*n),
        Value::Int(n) => Some(*n as u128),
        _ => None,
    }
}

/// The value under one single-field aggregate layer (the
/// `MaybeUninit` shell a collection element is stored in);
/// any other value stands as it is.
fn hash_unwrap_element(value: &Value) -> Value {
    match value {
        Value::Enum { fields, .. } if fields.len() == 1 => fields[0].clone(),
        _ => value.clone(),
    }
}

/// The allocation a pointer-shaped aggregate denotes: the
/// chain of single-field wrappers (`NonNull`, `Unique`, a
/// box shell) unwrapped down to the reference they hold.
/// Returns the allocation id and the reference's projection.
fn hash_wrapped_alloc_ref(value: &Value) -> Option<(u64, Vec<RefProj>)> {
    let mut cur = value;
    loop {
        match cur {
            Value::Ref(RefTarget::Alloc { id, projection }) => {
                return Some((*id, projection.clone()));
            }
            Value::Enum { fields, .. } if fields.len() == 1 => {
                cur = &fields[0];
            }
            _ => return None,
        }
    }
}

/// Registration fragment of the builtin name registry: the hash-map random keys.
///
/// One contiguous slice of the table that [`lookup`] chains in
/// registry order; the fragment lives with the family that serves
/// these builtins, so a new name is registered here, in the
/// family's own module, and nowhere else.
///
/// [`lookup`]: super::lookup
pub(crate) fn hash_lookup(canonical: &str) -> Option<Builtin> {
    Some(match canonical {
        "std::sys::random::linux::hashmap_random_keys" => Builtin::HashmapRandomKeys,
        _ => return None,
    })
}
