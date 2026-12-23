//! BTreeMap/BTreeSet storage walks shared by the collection builtins.



use crate::error::{InterpError, InterpResult};
use crate::interp::{
    Frame, Interpreter, Resolved,
};
use crate::value::{RefProj, RefTarget, Value};

use super::*;

impl<'a> Interpreter<'a> {
    /// The elements a slice-like value denotes, with its length: a
    /// fat reference contributes its base's elements truncated to the
    /// carried length; any other value contributes its own elements.
    /// The elements a borrowed `BTreeSet` iteration yields, in
    /// iteration order, read from the set value behind a reference.
    pub(super) fn btree_set_elements_of_ref(
        &self,
        frames: &[Frame],
        value: &Value,
    ) -> InterpResult<Vec<Value>> {
        let target = self.deref_value(frames, value)?;
        let set = self.read_resolved(frames, &target)?;
        self.btree_set_elements(frames, &set)
    }

    /// The elements a borrowed `BTreeMap` iteration yields — one
    /// `(key, value)` tuple per entry — read from the map value
    /// behind a reference.
    pub(super) fn btree_map_pair_elements_of_ref(
        &self,
        frames: &[Frame],
        value: &Value,
    ) -> InterpResult<Vec<Value>> {
        let pairs = self.btree_map_pairs_of_ref(frames, value)?;
        Ok(pairs
            .into_iter()
            .map(|(key, value)| Value::Tuple(vec![key, value]))
            .collect())
    }

    /// The `(key, value)` pairs of the `BTreeMap` behind a
    /// reference, in iteration order.
    pub(super) fn btree_map_pairs_of_ref(
        &self,
        frames: &[Frame],
        value: &Value,
    ) -> InterpResult<Vec<(Value, Value)>> {
        let target = self.deref_value(frames, value)?;
        let map = self.read_resolved(frames, &target)?;
        self.btree_map_pairs(frames, &map)
    }

    /// The elements of an owned `BTreeSet` value: its keys, in
    /// iteration order (the set's values are the `SetValZST`
    /// marker and carry no data).
    pub(super) fn btree_set_elements(
        &self,
        frames: &[Frame],
        set: &Value,
    ) -> InterpResult<Vec<Value>> {
        let fields = match set {
            Value::Enum { fields, .. } if fields.len() == 1 => fields,
            other => {
                return Err(InterpError::type_mismatch(
                    "BTreeSet value",
                    "a one-field aggregate holding its BTreeMap",
                    other.kind_name(),
                ))
            }
        };
        Ok(self
            .btree_map_pairs(frames, &fields[0])?
            .into_iter()
            .map(|(key, _)| key)
            .collect())
    }

    /// The `(key, value)` tuple elements of an owned `BTreeMap`
    /// value, in iteration order.
    pub(super) fn btree_map_pair_elements(
        &self,
        frames: &[Frame],
        map: &Value,
    ) -> InterpResult<Vec<Value>> {
        Ok(self
            .btree_map_pairs(frames, map)?
            .into_iter()
            .map(|(key, value)| Value::Tuple(vec![key, value]))
            .collect())
    }

    /// The `(key, value)` pairs of a `BTreeMap` value in iteration
    /// order, walked from the tree's node storage. The walk is
    /// strict: every shape it relies on — the map's
    /// `[root, length, ..]` fields, the `NodeRef` layout, the leaf
    /// and internal node layouts, the declared length — is
    /// checked, and anything unexpected is an explicit unsupported
    /// error rather than a guessed element. A node pointer that
    /// does not name an allocation is such an error: the elements
    /// behind it are unreachable in this model, never fabricated.
    pub(super) fn btree_map_pairs(
        &self,
        frames: &[Frame],
        map: &Value,
    ) -> InterpResult<Vec<(Value, Value)>> {
        let fields = match map {
            Value::Enum { fields, .. } if fields.len() >= 2 => fields,
            other => {
                return Err(InterpError::type_mismatch(
                    "BTreeMap value",
                    "an aggregate of [root, length, ..] fields",
                    other.kind_name(),
                ))
            }
        };
        let declared = btree_count(&fields[1], "BTreeMap length")?;
        let root_fields: &[Value] = match &fields[0] {
            Value::Enum { fields, .. } => fields,
            _ => &[],
        };
        let mut out = Vec::new();
        match root_fields.len() {
            // `Option::None`: no payload fields.
            0 => {}
            // `Option::Some(root)`: the NodeRef is the payload.
            1 => self.btree_walk_noderef(frames, &root_fields[0], &mut out, 0)?,
            // A niche-packed `Option<Root>` reads as the NodeRef
            // itself; a null node pointer there is the empty tree.
            _ => {
                let (_, ptr) = btree_noderef_parts(&fields[0])?;
                if ptr.is_some() {
                    self.btree_walk_noderef(frames, &fields[0], &mut out, 0)?;
                }
            }
        }
        if out.len() != declared {
            return Err(unsupported(format!(
                "BTreeMap node walk found {} entries but the map declares {declared}",
                out.len()
            )));
        }
        Ok(out)
    }

    /// Append the pairs under one `NodeRef` (the root reference or
    /// an internal node's edge) to `out`, in iteration order.
    fn btree_walk_noderef(
        &self,
        frames: &[Frame],
        noderef: &Value,
        out: &mut Vec<(Value, Value)>,
        depth: usize,
    ) -> InterpResult<()> {
        if depth > 64 {
            return Err(unsupported(
                "BTreeMap node walk exceeded 64 levels".to_string(),
            ));
        }
        let (height, ptr) = btree_noderef_parts(noderef)?;
        let ptr = btree_internal_target(ptr, height > 0);
        let node = self.btree_node_value(frames, ptr, "BTree node reference")?;
        self.btree_walk_node(frames, &node, height, out, depth)
    }

    /// The node value a tree pointer names. Only an allocation
    /// pointer reaches storage; anything else (an address-only or
    /// null pointer) leaves the elements unreachable, which is an
    /// explicit unsupported error.
    fn btree_node_value(
        &self,
        frames: &[Frame],
        ptr: Option<RefTarget>,
        what: &str,
    ) -> InterpResult<Value> {
        match ptr {
            Some(RefTarget::Alloc { id, projection }) => {
                self.read_resolved(frames, &Resolved::Alloc { id, projection })
            }
            _ => Err(unsupported(format!(
                "{what}: the node pointer does not name an allocation in this model, so the tree's elements are unreachable"
            ))),
        }
    }

    /// Append the pairs stored in one node value to `out`. A leaf
    /// (height 0) holds its pairs directly; an internal node
    /// interleaves its edge subtrees with its own pairs.
    fn btree_walk_node(
        &self,
        frames: &[Frame],
        node: &Value,
        height: usize,
        out: &mut Vec<(Value, Value)>,
        depth: usize,
    ) -> InterpResult<()> {
        let fields = match node {
            Value::Enum { fields, .. } => fields,
            other => {
                return Err(InterpError::type_mismatch(
                    "BTree node value",
                    "a node aggregate",
                    other.kind_name(),
                ))
            }
        };
        if height == 0 {
            if fields.len() != 5 {
                return Err(InterpError::type_mismatch(
                    "BTree leaf node value",
                    "[parent, parent index, length, keys, values]",
                    format!("{} field(s)", fields.len()),
                ));
            }
            let (len, keys, values) = btree_leaf_parts(fields)?;
            for i in 0..len {
                out.push((btree_maybe_uninit(&keys[i])?, btree_maybe_uninit(&values[i])?));
            }
            return Ok(());
        }
        if fields.len() != 2 {
            return Err(InterpError::type_mismatch(
                "BTree internal node value",
                "[leaf data, edges]",
                format!("{} field(s)", fields.len()),
            ));
        }
        let data_fields = match &fields[0] {
            Value::Enum { fields, .. } => fields,
            other => {
                return Err(InterpError::type_mismatch(
                    "BTree internal node data",
                    "a leaf node aggregate",
                    other.kind_name(),
                ))
            }
        };
        if data_fields.len() != 5 {
            return Err(InterpError::type_mismatch(
                "BTree internal node data",
                "[parent, parent index, length, keys, values]",
                format!("{} field(s)", data_fields.len()),
            ));
        }
        let (len, keys, values) = btree_leaf_parts(data_fields)?;
        let edges = match &fields[1] {
            Value::Tuple(items) => items,
            other => {
                return Err(InterpError::type_mismatch(
                    "BTree internal node edges",
                    "an array of child node pointers",
                    other.kind_name(),
                ))
            }
        };
        if edges.len() < len + 1 {
            return Err(InterpError::type_mismatch(
                "BTree internal node edges",
                "at least length + 1 edges",
                format!("{} edge(s) for length {len}", edges.len()),
            ));
        }
        for i in 0..=len {
            let edge = btree_maybe_uninit(&edges[i])?;
            let ptr = btree_ptr_of(&edge)?;
            let ptr = btree_internal_target(ptr, height > 1);
            let child = self.btree_node_value(frames, ptr, "BTree internal edge")?;
            self.btree_walk_node(frames, &child, height - 1, out, depth + 1)?;
            if i < len {
                out.push((btree_maybe_uninit(&keys[i])?, btree_maybe_uninit(&values[i])?));
            }
        }
        Ok(())
    }

    /// The `(key, value)` storage targets of the `BTreeMap`
    /// behind a reference, in iteration order: the position of
    /// each entry's key slot and value slot in the tree's node
    /// allocations. Borrowed iteration builds its yielded
    /// references from these targets, so a write through a
    /// yielded reference (an interior-mutable key or value --
    /// the only write a shared reference admits) lands in the
    /// tree's own storage instead of in a snapshot copy.
    ///
    /// `None` when some entry's position cannot be denoted: a
    /// node array shorter than the declared length (the elided
    /// zero-sized slots the value walk fills in) has no storage
    /// position for the missing entries, and a node pointer
    /// that does not name an allocation names no storage at
    /// all. The caller then keeps the snapshot iteration the
    /// value walk serves, errors included: every shape this
    /// walk declines is re-judged by that walk on the way out.
    pub(super) fn btree_map_pair_targets_of_ref(
        &self,
        frames: &[Frame],
        value: &Value,
    ) -> Option<Vec<(RefTarget, RefTarget)>> {
        let target = self.deref_value(frames, value).ok()?;
        let map = self.read_resolved(frames, &target).ok()?;
        self.btree_map_pair_targets(frames, &map)
    }

    /// The key storage targets of the `BTreeSet` behind a
    /// reference, in iteration order (see
    /// `btree_map_pair_targets_of_ref`).
    pub(super) fn btree_set_key_targets_of_ref(
        &self,
        frames: &[Frame],
        value: &Value,
    ) -> Option<Vec<RefTarget>> {
        let target = self.deref_value(frames, value).ok()?;
        let set = self.read_resolved(frames, &target).ok()?;
        let fields = match &set {
            Value::Enum { fields, .. } if fields.len() == 1 => fields,
            _ => return None,
        };
        let pairs = self.btree_map_pair_targets(frames, &fields[0])?;
        Some(pairs.into_iter().map(|(key, _)| key).collect())
    }

    /// The `btree_map::Iter` state over the map behind a
    /// reference: the slice-Iter state (see `slice_iter_value`)
    /// whose snapshot holds the yielded items themselves --
    /// the `(key, value)` reference pair per entry, denoting
    /// the tree's node storage -- when every entry's slot
    /// position can be denoted, so a write through a yielded
    /// reference lands in the tree; the element snapshot
    /// otherwise.
    pub(super) fn btree_map_iter_value(
        &self,
        frames: &[Frame],
        value: &Value,
    ) -> InterpResult<Value> {
        match self.btree_map_pair_targets_of_ref(frames, value) {
            Some(pairs) => Ok(slice_iter_value(
                pairs
                    .into_iter()
                    .map(|(key, value)| {
                        Value::Tuple(vec![Value::Ref(key), Value::Ref(value)])
                    })
                    .collect(),
            )),
            None => Ok(slice_iter_value(
                self.btree_map_pair_elements_of_ref(frames, value)?,
            )),
        }
    }

    /// The `btree_set::Iter` state over the set behind a
    /// reference (see `btree_map_iter_value`): the snapshot
    /// holds each element's key reference when every position
    /// can be denoted.
    pub(super) fn btree_set_iter_value(
        &self,
        frames: &[Frame],
        value: &Value,
    ) -> InterpResult<Value> {
        match self.btree_set_key_targets_of_ref(frames, value) {
            Some(targets) => Ok(slice_iter_value(
                targets.into_iter().map(Value::Ref).collect(),
            )),
            None => Ok(slice_iter_value(
                self.btree_set_elements_of_ref(frames, value)?,
            )),
        }
    }

    /// The `btree_map::Keys` state over the map behind a
    /// reference (see `btree_map_iter_value`).
    pub(super) fn btree_keys_value(
        &self,
        frames: &[Frame],
        value: &Value,
    ) -> InterpResult<Value> {
        match self.btree_map_pair_targets_of_ref(frames, value) {
            Some(pairs) => Ok(slice_iter_value(
                pairs
                    .into_iter()
                    .map(|(key, _)| Value::Ref(key))
                    .collect(),
            )),
            None => {
                let pairs = self.btree_map_pairs_of_ref(frames, value)?;
                Ok(slice_iter_value(
                    pairs.into_iter().map(|(key, _)| key).collect(),
                ))
            }
        }
    }

    /// The `btree_map::Values` state over the map behind a
    /// reference (see `btree_map_iter_value`).
    pub(super) fn btree_values_value(
        &self,
        frames: &[Frame],
        value: &Value,
    ) -> InterpResult<Value> {
        match self.btree_map_pair_targets_of_ref(frames, value) {
            Some(pairs) => Ok(slice_iter_value(
                pairs
                    .into_iter()
                    .map(|(_, value)| Value::Ref(value))
                    .collect(),
            )),
            None => {
                let pairs = self.btree_map_pairs_of_ref(frames, value)?;
                Ok(slice_iter_value(
                    pairs.into_iter().map(|(_, value)| value).collect(),
                ))
            }
        }
    }

    /// The pair targets of a `BTreeMap` value, walked from the
    /// tree's node storage in the same order and under the
    /// same shape checks as `btree_map_pairs`.
    fn btree_map_pair_targets(
        &self,
        frames: &[Frame],
        map: &Value,
    ) -> Option<Vec<(RefTarget, RefTarget)>> {
        let fields = match map {
            Value::Enum { fields, .. } if fields.len() >= 2 => fields,
            _ => return None,
        };
        let declared = btree_count(&fields[1], "BTreeMap length").ok()?;
        let root_fields: &[Value] = match &fields[0] {
            Value::Enum { fields, .. } => fields,
            _ => &[],
        };
        let mut out = Vec::new();
        match root_fields.len() {
            // `Option::None`: no payload fields.
            0 => {}
            // `Option::Some(root)`: the NodeRef is the payload.
            1 => self.btree_walk_noderef_targets(frames, &root_fields[0], &mut out, 0)?,
            // A niche-packed `Option<Root>` reads as the NodeRef
            // itself; a null node pointer there is the empty tree.
            _ => {
                let (_, ptr) = btree_noderef_parts(&fields[0]).ok()?;
                if ptr.is_some() {
                    self.btree_walk_noderef_targets(frames, &fields[0], &mut out, 0)?;
                }
            }
        }
        if out.len() != declared {
            return None;
        }
        Some(out)
    }

    /// Append the pair targets under one `NodeRef` to `out`,
    /// in iteration order (see `btree_walk_noderef`).
    fn btree_walk_noderef_targets(
        &self,
        frames: &[Frame],
        noderef: &Value,
        out: &mut Vec<(RefTarget, RefTarget)>,
        depth: usize,
    ) -> Option<()> {
        if depth > 64 {
            return None;
        }
        let (height, ptr) = btree_noderef_parts(noderef).ok()?;
        let ptr = btree_internal_target(ptr, height > 0)?;
        let node_target = match ptr {
            RefTarget::Alloc { .. } => ptr,
            _ => return None,
        };
        let node = self
            .btree_node_value(frames, Some(node_target.clone()), "BTree node reference")
            .ok()?;
        self.btree_walk_node_targets(frames, &node_target, &node, height, out, depth)
    }

    /// Append the pair targets stored in one node value to
    /// `out`. `node_target` names the node value itself in its
    /// allocation. A leaf (height 0) holds its pairs directly;
    /// an internal node interleaves its edge subtrees with its
    /// own pairs, which sit in the leaf data at field 0.
    fn btree_walk_node_targets(
        &self,
        frames: &[Frame],
        node_target: &RefTarget,
        node: &Value,
        height: usize,
        out: &mut Vec<(RefTarget, RefTarget)>,
        depth: usize,
    ) -> Option<()> {
        let fields = match node {
            Value::Enum { fields, .. } => fields,
            _ => return None,
        };
        if height == 0 {
            if fields.len() != 5 {
                return None;
            }
            return self.btree_push_leaf_targets(node_target, &[], fields, out);
        }
        if fields.len() != 2 {
            return None;
        }
        let data_fields = match &fields[0] {
            Value::Enum { fields, .. } => fields,
            _ => return None,
        };
        if data_fields.len() != 5 {
            return None;
        }
        let len = btree_count(&data_fields[2], "BTree leaf length").ok()?;
        let edges = match &fields[1] {
            Value::Tuple(items) => items,
            _ => return None,
        };
        if edges.len() < len + 1 {
            return None;
        }
        let mut own = Vec::new();
        self.btree_push_leaf_targets(
            node_target,
            &[RefProj::Field(0)],
            data_fields,
            &mut own,
        )?;
        if own.len() != len {
            return None;
        }
        for i in 0..=len {
            let edge = btree_maybe_uninit(&edges[i]).ok()?;
            let ptr = btree_ptr_of(&edge).ok()?;
            let ptr = btree_internal_target(ptr, height > 1)?;
            let child_target = match ptr {
                RefTarget::Alloc { .. } => ptr,
                _ => return None,
            };
            let child = self
                .btree_node_value(frames, Some(child_target.clone()), "BTree internal edge")
                .ok()?;
            self.btree_walk_node_targets(
                frames,
                &child_target,
                &child,
                height - 1,
                out,
                depth + 1,
            )?;
            if i < len {
                out.push(own[i].clone());
            }
        }
        Some(())
    }

    /// Append the pair targets of one leaf-shaped field group
    /// (`[parent, parent index, length, keys, values]`) sitting
    /// at `prefix` within the node value `node_target` names.
    fn btree_push_leaf_targets(
        &self,
        node_target: &RefTarget,
        prefix: &[RefProj],
        fields: &[Value],
        out: &mut Vec<(RefTarget, RefTarget)>,
    ) -> Option<()> {
        let len = btree_count(&fields[2], "BTree leaf length").ok()?;
        let raw_keys = match &fields[3] {
            Value::Tuple(items) => items,
            _ => return None,
        };
        let raw_values = match &fields[4] {
            Value::Tuple(items) => items,
            _ => return None,
        };
        // An array shorter than the declared length holds
        // elided zero-sized slots: the missing entries were
        // never stored and have no position to denote.
        if raw_keys.len() < len || raw_values.len() < len {
            return None;
        }
        for i in 0..len {
            let key = btree_slot_target(node_target, prefix, 3, i, &raw_keys[i])?;
            let value = btree_slot_target(node_target, prefix, 4, i, &raw_values[i])?;
            out.push((key, value));
        }
        Some(())
    }
}

/// The storage target of one B-tree leaf slot: the slot sits
/// in the node's key (field 3) or value (field 4) array at
/// `index`, under `prefix` within the node value the target
/// names. A slot stored in the `MaybeUninit` field-0 payload
/// form denotes its payload; any other stored form denotes
/// the slot itself. An uninitialized slot within the declared
/// length denotes nothing.
fn btree_slot_target(
    node_target: &RefTarget,
    prefix: &[RefProj],
    array_field: usize,
    index: usize,
    slot: &Value,
) -> Option<RefTarget> {
    if matches!(slot, Value::Uninit) {
        return None;
    }
    let mut target = node_target.clone();
    let projection = match &mut target {
        RefTarget::Place { projection, .. }
        | RefTarget::Static { projection, .. }
        | RefTarget::Alloc { projection, .. }
        | RefTarget::Value(_, projection) => projection,
        RefTarget::Address(_) | RefTarget::Null => return None,
    };
    projection.extend_from_slice(prefix);
    projection.push(RefProj::Field(array_field));
    projection.push(RefProj::Index(index));
    if matches!(slot, Value::Enum { variant: 0, fields } if fields.len() == 1) {
        projection.push(RefProj::Field(0));
    }
    Some(target)
}

/// The `slice::Iter` value over an element snapshot, in the
/// struct's real field layout: `ptr` and `end_or_len` are element
/// pointers into the snapshot — value targets carrying an
/// `Index` projection — and the third field is the
/// `PhantomData` marker. The layout matters beyond the builtins:
/// core's converted bodies for the iterator's other methods
/// (`fold`, `count`, `nth`, `size_hint`, ...) project these very
/// fields, so a fabricated (snapshot, cursor) pair in their place
/// reads back as a bogus pointer pair and the run dies on the
/// first field copy.
/// A non-negative integer field of a B-tree value (a length, a
/// node height), unwrapping one-field aggregates.
fn btree_count(value: &Value, what: &str) -> InterpResult<usize> {
    match value {
        Value::Uint(v) => usize::try_from(*v).map_err(|_| {
            InterpError::type_mismatch(what, "a count that fits in usize", format!("{v}"))
        }),
        Value::Int(v) if *v >= 0 => usize::try_from(*v).map_err(|_| {
            InterpError::type_mismatch(what, "a count that fits in usize", format!("{v}"))
        }),
        Value::Enum { fields, .. } if fields.len() == 1 => btree_count(&fields[0], what),
        other => Err(InterpError::type_mismatch(
            what,
            "an unsigned integer",
            other.kind_name(),
        )),
    }
}

/// The node value target for a node known to be internal
/// (`height > 0` at the reference that names it). A pointer to
/// an internal node denotes the node's leaf data -- the first
/// field of the internal node value, which is what the
/// pointer's cast into the leaf type names -- while the walk
/// needs the internal node value itself, edges included: step
/// one field-0 step up to the enclosing value. A pointer that
/// does not end in that step, and every leaf node's pointer,
/// names the node value directly.
fn btree_internal_target(
    ptr: Option<RefTarget>,
    internal: bool,
) -> Option<RefTarget> {
    if !internal {
        return ptr;
    }
    match ptr {
        Some(RefTarget::Alloc { id, mut projection })
            if matches!(projection.last(), Some(RefProj::Field(0))) =>
        {
            projection.pop();
            Some(RefTarget::Alloc { id, projection })
        }
        other => other,
    }
}

/// The `(height, node pointer)` of a `NodeRef` value:
/// `[height, node, marker]`. The pointer is `None` when the node
/// slot holds the null pointer.
fn btree_noderef_parts(noderef: &Value) -> InterpResult<(usize, Option<RefTarget>)> {
    let fields = match noderef {
        Value::Enum { fields, .. } if fields.len() == 3 => fields,
        other => {
            return Err(InterpError::type_mismatch(
                "BTree NodeRef value",
                "[height, node, marker]",
                other.kind_name(),
            ))
        }
    };
    let height = btree_count(&fields[0], "NodeRef height")?;
    let ptr = btree_ptr_of(&fields[1])?;
    Ok((height, ptr))
}

/// The pointer inside a `NonNull`-shaped value, unwrapping
/// one-field aggregates. `None` for the null pointer.
fn btree_ptr_of(value: &Value) -> InterpResult<Option<RefTarget>> {
    match value {
        Value::Ref(RefTarget::Null) => Ok(None),
        Value::Ref(target) => Ok(Some(target.clone())),
        Value::Enum { fields, .. } if fields.len() == 1 => btree_ptr_of(&fields[0]),
        other => Err(InterpError::type_mismatch(
            "BTree node pointer",
            "a NonNull-shaped aggregate holding a pointer",
            other.kind_name(),
        )),
    }
}

/// The `(length, keys, values)` of a leaf node's fields:
/// `[parent, parent index, length, keys, values]`, where the keys
/// and values are the node's fixed-capacity arrays.
fn btree_leaf_parts(fields: &[Value]) -> InterpResult<(usize, Vec<Value>, Vec<Value>)> {
    let len = btree_count(&fields[2], "BTree leaf length")?;
    let keys = match &fields[3] {
        Value::Tuple(items) => items.clone(),
        other => {
            return Err(InterpError::type_mismatch(
                "BTree leaf keys",
                "an array of key slots",
                other.kind_name(),
            ))
        }
    };
    let values = match &fields[4] {
        Value::Tuple(items) => items.clone(),
        other => {
            return Err(InterpError::type_mismatch(
                "BTree leaf values",
                "an array of value slots",
                other.kind_name(),
            ))
        }
    };
    let keys = btree_fill_elided(keys, len)?;
    let values = btree_fill_elided(values, len)?;
    Ok((len, keys, values))
}

/// Whether a stored slot's value is zero-sized in form: a unit,
/// an empty aggregate, or a wrapper over one. A zero-sized
/// element type has exactly one value, and every stored slot
/// of it has this shape.
fn btree_zst_shaped(value: &Value) -> bool {
    match value {
        Value::Unit => true,
        Value::Tuple(items) => items.iter().all(btree_zst_shaped),
        Value::Enum { fields, .. } => fields.iter().all(btree_zst_shaped),
        _ => false,
    }
}

/// Fill a B-tree node's key/value array out to the declared
/// length. A slot within the length that was never stored is
/// an elided zero-sized element: the write machinery stores
/// nothing for a value with no leaves, so a zero-sized element
/// type (a set's marker value, a unit key) leaves the array
/// shorter than the length, and every present slot holds the
/// type's sole value in the same form the missing slots hold.
/// A short array whose present slots are not all zero-sized
/// is a genuine hole in the node and stays an error.
fn btree_fill_elided(mut slots: Vec<Value>, len: usize) -> InterpResult<Vec<Value>> {
    if slots.len() >= len {
        return Ok(slots);
    }
    let sole = slots.first().cloned();
    match sole {
        Some(first) if slots.iter().all(btree_zst_shaped) => {
            slots.resize(len, first);
            Ok(slots)
        }
        _ => Err(InterpError::type_mismatch(
            "BTree leaf node",
            "key and value arrays covering the declared length",
            format!(
                "length {len}, {} slot(s) present",
                slots.len()
            ),
        )),
    }
}

/// The payload of a `MaybeUninit` slot in a B-tree node: the
/// value model stores it in the field-0 payload form; a slot
/// within the declared length that is still uninitialized is an
/// explicit unsupported error.
fn btree_maybe_uninit(value: &Value) -> InterpResult<Value> {
    match value {
        Value::Uninit => Err(unsupported(
            "a BTree node slot within the declared length is uninitialized".to_string(),
        )),
        Value::Enum {
            variant: 0,
            fields,
        } if fields.len() == 1 => Ok(fields[0].clone()),
        other => Ok(other.clone()),
    }
}

/// The item of a `btree_map::Iter` step: the snapshot element
/// is the stored (key, value) pair, and the iterator's item is
/// the pair of references to the pair's two fields, not a
/// reference to the pair itself. Every other iterator sharing
/// the slice-state step (a plain slice iterator over elements,
/// the key-only and value-only btree iterators, whose snapshots
/// hold the yielded elements directly) hands out the element
/// reference as it stands.
pub(super) fn btree_pair_item(self_ty: &str, item: Value) -> Value {
    if !self_ty.starts_with("std::collections::btree_map::Iter<") {
        return item;
    }
    let with_field = |target: &RefTarget, idx: u32| -> Value {
        let mut target = target.clone();
        match &mut target {
            RefTarget::Place { projection, .. }
            | RefTarget::Static { projection, .. }
            | RefTarget::Alloc { projection, .. }
            | RefTarget::Value(_, projection) => {
                projection.push(RefProj::Field(idx as usize));
            }
            RefTarget::Address(_) | RefTarget::Null => {}
        }
        Value::Ref(target)
    };
    match &item {
        Value::Ref(target) => {
            Value::Tuple(vec![with_field(target, 0), with_field(target, 1)])
        }
        _ => item,
    }
}

/// Whether the type tag names one of the borrowed B-tree
/// iterators (the tags that share the slice-state step).
fn is_btree_iter_ty(self_ty: &str) -> bool {
    self_ty.starts_with("std::collections::btree_set::Iter<")
        || self_ty.starts_with("std::collections::btree_map::Iter<")
        || self_ty.starts_with("std::collections::btree_map::Keys<")
        || self_ty.starts_with("std::collections::btree_map::Values<")
}

/// The item a btree iterator step hands out. The states the
/// btree iteration builtins build hold the yielded items
/// themselves in the snapshot (references into the tree's
/// node storage), so the item is the snapshot element the
/// step's pointer denotes, not the pointer. A pointer that
/// denotes no snapshot element (a state built another way)
/// keeps the pair-splitting reading of `btree_pair_item`.
pub(super) fn btree_step_item(self_ty: &str, ptr: Value) -> Value {
    if is_btree_iter_ty(self_ty) {
        if let Value::Ref(RefTarget::Value(snapshot, projection)) = &ptr {
            if let Some(item) = value_at_projection(snapshot, projection) {
                return item;
            }
        }
    }
    btree_pair_item(self_ty, ptr)
}

/// The value a `(value, projection)` pair denotes, navigating
/// field and index steps over aggregates. `None` when a step
/// names no part of the value.
fn value_at_projection(value: &Value, projection: &[RefProj]) -> Option<Value> {
    let mut current = value;
    for step in projection {
        current = match (current, step) {
            (Value::Tuple(items), RefProj::Index(i)) => items.get(*i)?,
            (Value::Tuple(items), RefProj::Field(i)) => items.get(*i)?,
            (Value::Enum { fields, .. }, RefProj::Field(i)) => fields.get(*i)?,
            (Value::Enum { fields, .. }, RefProj::Index(i)) => fields.get(*i)?,
            _ => return None,
        };
    }
    Some(current.clone())
}
/// One end of a `LazyLeafRange` in std's real layout: the
/// `None` end of an exhausted range, a root handle (the
/// range still covers the tree from that side), or a leaf
/// edge handle (the leaf node's reference plus the edge
/// index the end sits on).
enum BtreeRangeEnd {
    Empty,
    Root(Value),
    Edge(Value, usize),
}

impl BtreeRangeEnd {
    fn decode(value: &Value) -> Option<Self> {
        let (variant, fields) = match value {
            Value::Enum { variant, fields } => (*variant, fields),
            _ => return None,
        };
        match (variant, fields.len()) {
            (0, 0) => Some(BtreeRangeEnd::Empty),
            (1, 1) => {
                let (hvariant, hfields) = match &fields[0] {
                    Value::Enum { variant, fields } => (*variant, fields),
                    _ => return None,
                };
                match (hvariant, hfields.len()) {
                    (0, 1) => Some(BtreeRangeEnd::Root(hfields[0].clone())),
                    (1, 1) => {
                        let handle = match &hfields[0] {
                            Value::Enum { fields, .. } => fields,
                            Value::Tuple(items) => items,
                            _ => return None,
                        };
                        if handle.len() < 2 {
                            return None;
                        }
                        let idx =
                            btree_count(&handle[1], "BTree leaf handle index").ok()?;
                        Some(BtreeRangeEnd::Edge(handle[0].clone(), idx))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// The position of this end in the tree's full entry
    /// sequence (see `btree_walk_node_entries`): the number
    /// of entries before the end. A root handle sits at the
    /// sequence's start (front) or end (back); a leaf edge
    /// handle sits at its edge index within its leaf.
    fn position(
        &self,
        entries: &[(RefTarget, RefTarget, RefTarget)],
        at_front: bool,
    ) -> Option<usize> {
        match self {
            BtreeRangeEnd::Empty => None,
            BtreeRangeEnd::Root(_) => {
                Some(if at_front { 0 } else { entries.len() })
            }
            BtreeRangeEnd::Edge(noderef, idx) => {
                let (height, ptr) = btree_noderef_parts(noderef).ok()?;
                if height != 0 {
                    return None;
                }
                let target = ptr?;
                let base = entries.iter().position(|entry| entry.0 == target)?;
                let leaf_len = entries[base..]
                    .iter()
                    .take_while(|entry| entry.0 == target)
                    .count();
                if *idx > leaf_len {
                    return None;
                }
                Some(base + idx)
            }
        }
    }
}

/// The elements a modelled slice-iterator snapshot state
/// still covers: the element tuple the state's front and
/// end pointers denote spans of, sliced to the denoted
/// span. `None` when the pointers denote anything else
/// (a state built another way).
fn btree_snapshot_elements(state: &Value) -> Option<Vec<Value>> {
    let fields = match state {
        Value::Enum { fields, .. } if fields.len() == 3 => fields,
        Value::Tuple(items) if items.len() == 3 => items,
        _ => return None,
    };
    let front_ptr = btree_single_field(&fields[0]).unwrap_or_else(|| fields[0].clone());
    let (snapshot, start) = match &front_ptr {
        Value::Ref(RefTarget::Value(snapshot, projection)) => {
            match projection.as_slice() {
                [RefProj::Index(i)] => (snapshot, *i),
                _ => return None,
            }
        }
        _ => return None,
    };
    let end_ptr = btree_single_field(&fields[1]).unwrap_or_else(|| fields[1].clone());
    let end = match &end_ptr {
        Value::Ref(RefTarget::Value(other, projection)) => {
            if other != snapshot {
                return None;
            }
            match projection.as_slice() {
                [RefProj::Index(i)] => *i,
                _ => return None,
            }
        }
        _ => return None,
    };
    let items = match &**snapshot {
        Value::Tuple(items) => items,
        _ => return None,
    };
    if end < start || end > items.len() {
        return None;
    }
    Some(items[start..end].to_vec())
}

/// The single field of a one-field aggregate (a forwarding
/// wrapper's inner state), or `None` for any other shape.
fn btree_single_field(value: &Value) -> Option<Value> {
    let fields = match value {
        Value::Enum { fields, .. } => fields,
        Value::Tuple(items) => items,
        _ => return None,
    };
    if fields.len() != 1 {
        return None;
    }
    Some(fields[0].clone())
}

impl Interpreter<'_> {
    /// The modelled snapshot state for a borrowed B-tree
    /// iterator whose stored state is the type's real layout:
    /// a `LazyLeafRange` over the tree's node storage plus
    /// the remaining length (and, for the set iterator and
    /// `Keys` / `Values`, the forwarding wrappers around
    /// it). That is the shape std's own bodies hold: the
    /// iterator constructors and the set -> keys -> map
    /// forwarding are inlined inside std's generic bodies,
    /// so a collected body such as `BTreeSet::is_subset`
    /// builds the iterator in the real layout and calls the
    /// step on it directly, while a call from guest code is
    /// served by the modelled constructor, whose state is
    /// the element snapshot. The modelled step serves the
    /// snapshot layout only, so the two producers disagreed
    /// on the state's representation. Converting the real
    /// layout to the snapshot over the range's remaining
    /// sequence -- the elements as references into the
    /// tree's node storage, the same denotation the modelled
    /// constructor's target form uses -- lets the step serve
    /// it; the converted state replaces the stored one, so
    /// later steps take the snapshot path directly. `None`
    /// when the state is not the real layout (the modelled
    /// snapshot included) or the range cannot be read.
    pub(super) fn btree_iter_snapshot_state(
        &self,
        frames: &[Frame],
        state: &Value,
        self_ty: &str,
    ) -> Option<Value> {
        // Unwrap the forwarding wrappers down to the map
        // iterator's own state. The forwarding and the
        // innermost construction are inlined and served
        // independently, so a wrapper can hold either the
        // real layout or the modelled snapshot.
        let wrapped = !self_ty.starts_with("std::collections::btree_map::Iter<");
        let map_state = if self_ty.starts_with("std::collections::btree_map::Iter<") {
            state.clone()
        } else if self_ty.starts_with("std::collections::btree_map::Keys<")
            || self_ty.starts_with("std::collections::btree_map::Values<")
        {
            btree_single_field(state)?
        } else if self_ty.starts_with("std::collections::btree_set::Iter<") {
            btree_single_field(&btree_single_field(state)?)?
        } else {
            return None;
        };
        let fields = match &map_state {
            Value::Enum { fields, .. } => fields,
            Value::Tuple(items) => items,
            _ => return None,
        };
        if fields.len() == 3 {
            // The innermost construction was the modelled
            // one, and its snapshot holds the map iterator's
            // pair elements: the state the step serves is
            // the projection of those pairs to the key (or,
            // for `Values`, the value) -- the element form
            // the modelled constructors for these types
            // build directly. (For the map iterator the
            // state already is that snapshot and there is
            // nothing to do.)
            if !wrapped {
                return None;
            }
            let pairs = btree_snapshot_elements(&map_state)?;
            let projected = pairs
                .iter()
                .map(|pair| match pair {
                    Value::Tuple(items) if items.len() == 2 => Some(
                        if self_ty
                            .starts_with("std::collections::btree_map::Values<")
                        {
                            items[1].clone()
                        } else {
                            items[0].clone()
                        },
                    ),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()?;
            return Some(slice_iter_value(projected));
        }
        if fields.len() != 2 {
            return None;
        }
        let range = fields[0].clone();
        let length = match &fields[1] {
            Value::Uint(v) => *v,
            _ => return None,
        };
        let range_fields = match &range {
            Value::Enum { fields, .. } if fields.len() == 2 => fields,
            _ => return None,
        };
        let front = BtreeRangeEnd::decode(&range_fields[0])?;
        let back = BtreeRangeEnd::decode(&range_fields[1])?;
        if matches!(front, BtreeRangeEnd::Empty)
            || matches!(back, BtreeRangeEnd::Empty)
        {
            // An exhausted end: the range holds nothing
            // exactly when the recorded length agrees.
            return (length == 0).then(|| slice_iter_value(Vec::new()));
        }
        let (root_height, root_target) = self.btree_range_root(frames, &front, &back)?;
        let node = self
            .btree_node_value(frames, Some(root_target.clone()), "BTree iterator range")
            .ok()?;
        let mut entries = Vec::new();
        self.btree_walk_node_entries(
            frames,
            &root_target,
            &node,
            root_height,
            &mut entries,
            0,
        )?;
        let front_pos = front.position(&entries, true)?;
        let back_pos = back.position(&entries, false)?;
        if front_pos > back_pos {
            return None;
        }
        let remaining = &entries[front_pos..back_pos];
        if remaining.len() as u128 != length {
            return None;
        }
        let elems = remaining
            .iter()
            .map(|entry| {
                if self_ty.starts_with("std::collections::btree_map::Iter<") {
                    Value::Tuple(vec![
                        Value::Ref(entry.1.clone()),
                        Value::Ref(entry.2.clone()),
                    ])
                } else if self_ty.starts_with("std::collections::btree_map::Values<") {
                    Value::Ref(entry.2.clone())
                } else {
                    Value::Ref(entry.1.clone())
                }
            })
            .collect();
        Some(slice_iter_value(elems))
    }

    /// The `(height, node target)` of the root of the tree a
    /// range ranges over: a root handle names it directly; a
    /// leaf edge handle reaches it by ascending the leaf
    /// nodes' parent pointers.
    fn btree_range_root(
        &self,
        frames: &[Frame],
        front: &BtreeRangeEnd,
        back: &BtreeRangeEnd,
    ) -> Option<(usize, RefTarget)> {
        for end in [front, back] {
            if let BtreeRangeEnd::Root(noderef) = end {
                let (height, ptr) = btree_noderef_parts(noderef).ok()?;
                let target = btree_internal_target(ptr, height > 0)?;
                return match target {
                    RefTarget::Alloc { .. } => Some((height, target)),
                    _ => None,
                };
            }
        }
        for end in [front, back] {
            if let BtreeRangeEnd::Edge(noderef, _) = end {
                return self.btree_root_from_leaf(frames, noderef);
            }
        }
        None
    }

    /// Ascend from a leaf node's reference to the tree's
    /// root, following the parent pointer each node value
    /// stores in its leaf data: the `(height, node target)`
    /// of the root.
    fn btree_root_from_leaf(
        &self,
        frames: &[Frame],
        leaf_noderef: &Value,
    ) -> Option<(usize, RefTarget)> {
        let (height, ptr) = btree_noderef_parts(leaf_noderef).ok()?;
        if height != 0 {
            return None;
        }
        let mut target = ptr?;
        if !matches!(target, RefTarget::Alloc { .. }) {
            return None;
        }
        let mut height = 0usize;
        loop {
            let node = self
                .btree_node_value(frames, Some(target.clone()), "BTree iterator range")
                .ok()?;
            let fields = match &node {
                Value::Enum { fields, .. } => fields,
                _ => return None,
            };
            let data = if fields.len() == 5 {
                fields
            } else if fields.len() == 2 {
                match &fields[0] {
                    Value::Enum { fields, .. } => fields,
                    _ => return None,
                }
            } else {
                return None;
            };
            if data.len() != 5 {
                return None;
            }
            match btree_ptr_of(&data[0]).ok()? {
                None => return Some((height, target)),
                Some(parent) => {
                    target = btree_internal_target(Some(parent), true)?;
                    if !matches!(target, RefTarget::Alloc { .. }) {
                        return None;
                    }
                    height += 1;
                    if height > 64 {
                        return None;
                    }
                }
            }
        }
    }

    /// Append the entries stored in one node value to `out`
    /// as `(leaf base target, key target, value target)`
    /// triples in iteration order, mirroring
    /// `btree_walk_node_targets`: a leaf (height 0) holds its
    /// entries directly; an internal node interleaves its
    /// edge subtrees with its own entries, which sit in the
    /// leaf data at field 0. The base target names the leaf
    /// storage the entries sit in (the node target plus the
    /// prefix), which is what a leaf edge handle's position
    /// is measured against.
    fn btree_walk_node_entries(
        &self,
        frames: &[Frame],
        node_target: &RefTarget,
        node: &Value,
        height: usize,
        out: &mut Vec<(RefTarget, RefTarget, RefTarget)>,
        depth: usize,
    ) -> Option<()> {
        if depth > 64 {
            return None;
        }
        let fields = match node {
            Value::Enum { fields, .. } => fields,
            _ => return None,
        };
        if height == 0 {
            if fields.len() != 5 {
                return None;
            }
            return self.btree_push_leaf_entries(node_target, &[], fields, out);
        }
        if fields.len() != 2 {
            return None;
        }
        let data_fields = match &fields[0] {
            Value::Enum { fields, .. } => fields,
            _ => return None,
        };
        if data_fields.len() != 5 {
            return None;
        }
        let len = btree_count(&data_fields[2], "BTree leaf length").ok()?;
        let edges = match &fields[1] {
            Value::Tuple(items) => items,
            _ => return None,
        };
        if edges.len() < len + 1 {
            return None;
        }
        let mut own = Vec::new();
        self.btree_push_leaf_entries(
            node_target,
            &[RefProj::Field(0)],
            data_fields,
            &mut own,
        )?;
        if own.len() != len {
            return None;
        }
        for i in 0..=len {
            let edge = btree_maybe_uninit(&edges[i]).ok()?;
            let ptr = btree_ptr_of(&edge).ok()?;
            let ptr = btree_internal_target(ptr, height > 1)?;
            let child_target = match ptr {
                RefTarget::Alloc { .. } => ptr,
                _ => return None,
            };
            let child = self
                .btree_node_value(frames, Some(child_target.clone()), "BTree internal edge")
                .ok()?;
            self.btree_walk_node_entries(
                frames,
                &child_target,
                &child,
                height - 1,
                out,
                depth + 1,
            )?;
            if i < len {
                out.push(own[i].clone());
            }
        }
        Some(())
    }

    /// Append the entries of one leaf-shaped field group
    /// (`[parent, parent index, length, keys, values]`)
    /// sitting at `prefix` within the node value
    /// `node_target` names, as `(leaf base target, key
    /// target, value target)` triples.
    fn btree_push_leaf_entries(
        &self,
        node_target: &RefTarget,
        prefix: &[RefProj],
        fields: &[Value],
        out: &mut Vec<(RefTarget, RefTarget, RefTarget)>,
    ) -> Option<()> {
        let len = btree_count(&fields[2], "BTree leaf length").ok()?;
        let raw_keys = match &fields[3] {
            Value::Tuple(items) => items,
            _ => return None,
        };
        let raw_values = match &fields[4] {
            Value::Tuple(items) => items,
            _ => return None,
        };
        if raw_keys.len() < len || raw_values.len() < len {
            return None;
        }
        let mut base = node_target.clone();
        match &mut base {
            RefTarget::Place { projection, .. }
            | RefTarget::Static { projection, .. }
            | RefTarget::Alloc { projection, .. }
            | RefTarget::Value(_, projection) => {
                projection.extend_from_slice(prefix)
            }
            RefTarget::Address(_) | RefTarget::Null => return None,
        }
        for i in 0..len {
            let key = btree_slot_target(node_target, prefix, 3, i, &raw_keys[i])?;
            let value = btree_slot_target(node_target, prefix, 4, i, &raw_values[i])?;
            out.push((base.clone(), key, value));
        }
        Some(())
    }
}
