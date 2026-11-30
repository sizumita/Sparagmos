//! Allocation and statics bookkeeping.

use super::*;
use crate::error::{InterpError, InterpResult};

use crate::value::{RefProj, RefTarget, Value};

impl<'a> Interpreter<'a> {
    /// Run the guest deallocator for the buffer of a string
    /// whose drop glue just finished, when the string was
    /// created by `String::with_capacity` under a guest
    /// allocator. The string's buffer is its first word: the
    /// value takes the real aggregate form over the guest
    /// buffer (see `Builtin::StringWithCapacity`), so the
    /// (pointer, capacity) pair is read back out of the value
    /// itself — no side registry names it. The free runs
    /// only when the buffer's allocation is still live: the
    /// drop glue's own walk over the real form usually frees
    /// it first, and this note is the backstop for the shapes
    /// whose glue does not reach the buffer.
    pub(crate) fn note_string_buffer_free(&mut self, frames: &mut Vec<Frame>, root: &RefTarget) {
        self.note_string_buffer_free_inner(frames, root, false);
    }

    /// `note_string_buffer_free`, optionally with the
    /// single-candidate fallback for strings whose place was
    /// lost through an untracked move. The fallback is only
    /// sound at a `mem::drop` site, where the dropped value
    /// is consumed by the call itself.
    pub(crate) fn note_string_buffer_free_inner(
        &mut self,
        frames: &mut Vec<Frame>,
        root: &RefTarget,
        allow_fallback: bool,
    ) {
        let candidate = self.string_root_buffer(frames, root).or_else(|| {
            if !allow_fallback {
                return None;
            }
            // The string reached this place through a move
            // the value walk did not track (for example
            // straight into a call argument): when the frame
            // holds exactly one live guest string buffer, it
            // can only be this string's.
            self.single_live_string_buffer(frames, root)
        });
        let Some((ptr, cap)) = candidate else {
            return;
        };
        // The buffer may already be freed (the glue's own
        // walk, above): only a live allocation is this
        // note's to free.
        let Value::Ref(RefTarget::Alloc { id, projection }) = &ptr else {
            return;
        };
        if !projection.is_empty() || !self.alloc_addrs.borrow().contains_key(id) {
            return;
        }
        let Some(shim) = self.program().alloc_shims.get("__rust_dealloc") else {
            return;
        };
        let shim = shim.clone();
        let _ = self.call_callable_to_completion(
            frames,
            &Value::FnPtr(shim),
            vec![ptr, Value::Uint(cap), alignment_value(1)],
        );
    }

    /// The (buffer pointer, capacity) of the string value at
    /// a place root, when the value is in the real aggregate
    /// form (see `note_string_buffer_free`).
    fn string_root_buffer(
        &self,
        frames: &[Frame],
        root: &RefTarget,
    ) -> Option<(Value, u128)> {
        let RefTarget::Place {
            frame,
            local,
            projection,
        } = root
        else {
            return None;
        };
        if !projection.is_empty() {
            return None;
        }
        let frame = frames.iter().find(|f| f.id == *frame)?;
        let value = self.load_local(frame, *local).ok()?;
        Self::string_real_buffer(&value)
    }

    /// The one live guest string buffer held in the frame
    /// `root` belongs to, when exactly one local of that
    /// frame holds a real-form string whose buffer
    /// allocation is still live (see
    /// `note_string_buffer_free_inner`).
    fn single_live_string_buffer(
        &self,
        frames: &[Frame],
        root: &RefTarget,
    ) -> Option<(Value, u128)> {
        let RefTarget::Place { frame, .. } = root else {
            return None;
        };
        let frame = frames.iter().find(|f| f.id == *frame)?;
        let body = self.program().functions.get(&frame.func)?;
        let mut found: Option<(Value, u128)> = None;
        for local in 0..body.local_tys.len() {
            let Ok(value) = self.load_local(frame, local) else {
                continue;
            };
            let Some((ptr, cap)) = Self::string_real_buffer(&value)
            else {
                continue;
            };
            let Value::Ref(RefTarget::Alloc { id, projection }) = &ptr else {
                continue;
            };
            if !projection.is_empty()
                || !self.alloc_addrs.borrow().contains_key(id)
            {
                continue;
            }
            if found.is_some() {
                return None;
            }
            found = Some((ptr, cap));
        }
        found
    }

    /// Run the guest deallocator for a dropped box, when the
    /// program defines one: natively the box's storage is freed
    /// by `__rust_dealloc` with the pointee's layout, which the
    /// guest allocator observes. The layout is the one recorded
    /// in the allocation's table entry when the allocation
    /// builtins created the box (see `record_box_layout`); a box
    /// with no recorded layout (built by another path) frees
    /// only in the model, as before. The model's own store entry
    /// is released by the caller (the guest's deallocation
    /// usually frees it itself through the system path; a guest
    /// allocator that pools the block instead is beyond what the
    /// store can represent).
    pub(crate) fn note_box_free(
        &mut self,
        frames: &mut Vec<Frame>,
        box_value: &Value,
    ) {
        let Some(shim) = self.program().alloc_shims.get("__rust_dealloc") else {
            return;
        };
        let shim = shim.clone();
        let Some((id, _)) = box_alloc_pointer(box_value) else {
            return;
        };
        let Some(addr) = self.alloc_addrs.borrow().get(&id).copied() else {
            return;
        };
        let Some((size, align)) =
            self.memory.borrow_mut().take_entry_box_layout(addr)
        else {
            return;
        };
        let (size, align) = (u128::from(size), u128::from(align));
        let Value::Enum { fields, .. } = box_value else {
            return;
        };
        let Some(ptr) = fields.first().cloned() else {
            return;
        };
        let _ = self.call_callable_to_completion(
            frames,
            &Value::FnPtr(shim),
            vec![ptr, Value::Uint(size), alignment_value(align)],
        );
    }

    /// Record the pointee layout of a box the allocation
    /// builtins just created, for `note_box_free`: the record
    /// lives in the allocation's GuestMemory table entry.
    pub(crate) fn record_box_layout(&self, box_value: &Value, size: u128, align: u128) {
        if let Some((id, _)) = box_alloc_pointer(box_value) {
            if let Some(addr) = self.alloc_addrs.borrow().get(&id).copied() {
                self.memory.borrow_mut().set_entry_box_layout(
                    addr,
                    Some((
                        u64::try_from(size).unwrap_or(u64::MAX),
                        u64::try_from(align).unwrap_or(u64::MAX),
                    )),
                );
            }
        }
    }

    /// Record the declared pointee type of a box the
    /// construction builtins just created, for the judgments
    /// that consult an allocation's declared type (see
    /// [`Interpreter::record_alloc_ty`]).
    pub(crate) fn record_box_ty(&self, box_value: &Value, ty: Ty) {
        if let Some((id, _)) = box_alloc_pointer(box_value) {
            self.record_alloc_ty(id, ty);
        }
    }

    /// Allocate through the program's guest allocator shim
    /// (`#[global_allocator]`), when the program defines one:
    /// the allocation the native entry point
    /// (`alloc::alloc::__rust_alloc`) would bind to the shim.
    /// Returns the shim's pointer, or `None` when the program
    /// has no guest allocator (the caller then allocates in the
    /// model directly, as before).
    pub(crate) fn call_guest_alloc(
        &mut self,
        frames: &mut Vec<Frame>,
        size: u128,
        align: u128,
    ) -> InterpResult<Option<Value>> {
        let Some(shim) = self.program().alloc_shims.get("__rust_alloc") else {
            return Ok(None);
        };
        let shim = shim.clone();
        let align_arg = alignment_value(align);
        let ptr = self.call_callable_to_completion(
            frames,
            &Value::FnPtr(shim),
            vec![Value::Uint(size), align_arg],
        )?;
        Ok(Some(ptr))
    }
}

impl<'a> Interpreter<'a> {
    /// The statics-store key of thread `tid`'s storage for the
    /// thread-local static `name`. TLS storage lives in the
    /// statics store under a key no real static can carry (real
    /// keys are item paths, optionally suffixed with a `DefId`
    /// disambiguator), so reads and writes through a TLS reference
    /// route through the ordinary static machinery while the
    /// storage itself stays private to the owning thread: the
    /// reference names that thread's storage permanently, exactly
    /// as a native pointer names that thread's TLS block.
    pub(crate) fn tls_store_key(tid: u64, name: &str) -> String {
        format!("\u{1}tls\u{1}{tid}\u{1}{name}")
    }

    pub(crate) fn missing_static(&self, name: &str) -> InterpError {
        InterpError::UnsupportedTerminator {
            kind: format!(
                "static `{name}` has no storage: its initializer constant was never evaluated"
            ),
        }
    }

    /// Seed the storage of the static `name` from its initializer
    /// constant `seed`, unless it is already seeded. A static
    /// whose initializer mentions itself (or a cycle of statics)
    /// through a reference does not recurse: the nested reference
    /// evaluates to a pointer at the storage the outer seeding is
    /// about to fill, exactly as the nested reference in a native
    /// static initializer names the static's address.
    pub(crate) fn ensure_static(&self, name: &str, seed: &Constant) -> InterpResult<()> {
        if self.statics.borrow().contains_key(name) {
            return Ok(());
        }
        if !self.statics_seeding.borrow_mut().insert(name.to_string()) {
            return Ok(());
        }
        let value = self.eval_constant(seed);
        self.statics_seeding.borrow_mut().remove(name);
        let value = value?;
        self.statics
            .borrow_mut()
            .insert(name.to_string(), value.clone());
        // Mirror the seed into the static's memory (see
        // `mirror_write`): the byte image agrees with the
        // store from the moment the storage exists.
        if let Some(ty) = self.program().static_tys.get(name).cloned() {
            let addr = self.static_address(name);
            self.mirror_value_at(addr, &ty, &value);
        }
        Ok(())
    }

    /// Seed the storage of the static `name` from the
    /// initializer seed the conversion recorded for it in the
    /// program's seed table (see `ir::Program::static_seeds`),
    /// unless it is already seeded (or being seeded, for a
    /// static whose initializer mentions itself). A static
    /// with no recorded seed -- one no converted `StaticRef`
    /// named, as in a hand-built program -- is an explicit
    /// error, never a guessed value.
    pub(crate) fn ensure_static_seeded(&self, name: &str) -> InterpResult<()> {
        if self.statics.borrow().contains_key(name)
            || self.statics_seeding.borrow().contains(name)
        {
            return Ok(());
        }
        let Some(seed) = self.program.static_seeds.get(name) else {
            return Err(InterpError::UnsupportedTerminator {
                kind: format!(
                    "static `{name}` has no storage: no initializer seed \
                     was recorded for it in the program"
                ),
            });
        };
        self.ensure_static(name, seed)
    }

    /// The current value of the storage of the static whose
    /// program key names the item `item` as its last path
    /// segment, when exactly one seeded static matches. The
    /// modelled `rust_test_helpers` check functions (see
    /// `Builtin::FfiStaticMutCheckFour`) read the C library's
    /// global through this: the guest's declaration of the
    /// global and the C body denote the one storage, whose
    /// program key is the declaration's own path, so the last
    /// segment is the name both sides share. A key carrying
    /// the `#DefId(..)` disambiguator suffix names the same
    /// item once the suffix is stripped.
    pub(crate) fn static_by_item_name(&self, item: &str) -> Option<Value> {
        let store = self.statics.borrow();
        let mut found: Option<&Value> = None;
        for (key, value) in store.iter() {
            let base = key.split('#').next().unwrap_or(key);
            if base == item || base.rsplit("::").next() == Some(item) {
                if found.is_some() {
                    return None;
                }
                found = Some(value);
            }
        }
        found.cloned()
    }

    /// The current value of the static `name`'s storage.
    pub(crate) fn static_base(&self, name: &str) -> InterpResult<Value> {
        self.statics
            .borrow()
            .get(name)
            .cloned()
            .ok_or_else(|| self.missing_static(name))
    }

    /// The error for naming an allocation the store no longer
    /// holds (its owning box was dropped, or the id never named
    /// an allocation of this run).
    pub(crate) fn missing_alloc(&self, id: u64) -> InterpError {
        InterpError::type_mismatch(
            "dereference",
            "reference into a live allocation",
            format!("reference into freed allocation #{id}"),
        )
    }

    /// Carve allocation `id`'s real storage from the guest
    /// heap and register its address: from here on, the
    /// allocation's bytes in [`GuestMemory`] are its content
    /// (or the byte image its handle value's writes mirror
    /// into). The carve is the allocation's extent for the
    /// dealloc accounting in `heap_ranges`.
    fn carve_alloc(
        &self,
        id: u64,
        extent: u64,
        align: u64,
        default: crate::interp::guestmem::DefaultState,
    ) -> u64 {
        let extent = extent.max(1);
        let align = align.max(1);
        let addr = self
            .memory
            .borrow()
            .alloc_typed(extent, align, default, None)
            .expect("guest heap carve for a model allocation");
        self.alloc_addrs.borrow_mut().insert(id, addr);
        self.heap_ranges
            .borrow_mut()
            .insert(addr, (id, extent, align));
        addr
    }

    /// Move allocation `id`'s carve to a fresh extent (see
    /// `GuestMemory::grow_entry`), keeping the address
    /// indexes in step. Only an unexposed allocation may
    /// move: a guest-visible address must keep denoting the
    /// same storage.
    pub(crate) fn recarve_alloc(&self, id: u64, extent: u64, align: u64) {
        let Some(old_addr) = self.alloc_addrs.borrow().get(&id).copied() else {
            return;
        };
        let Some(new_addr) =
            self.memory.borrow_mut().grow_entry(old_addr, extent, align)
        else {
            return;
        };
        if new_addr != old_addr {
            self.alloc_addrs.borrow_mut().insert(id, new_addr);
            self.heap_ranges.borrow_mut().remove(&old_addr);
            self.heap_ranges
                .borrow_mut()
                .insert(new_addr, (id, extent, align.max(1)));
        }
    }

    /// Create a heap allocation holding `value` and return
    /// the id that names it. The allocation owns real
    /// GuestMemory storage from creation: a flat byte value's
    /// bytes are written into that storage at once (they are
    /// the content; no value-store entry ever holds them),
    /// and any other value starts in the handle table (see
    /// the `alloc_handles` field), moving into the bytes when
    /// a recorded root type lets the codec store it (see
    /// `promote_alloc`). The storage lives until the model
    /// frees it: for a box, when the owning box's drop glue
    /// completes; for a reference-counted allocation, when
    /// its strong and weak counts both reach zero.
    pub(crate) fn alloc_insert(&self, value: Value) -> u64 {
        let id = self.next_alloc.get();
        self.next_alloc.set(id + 1);
        match value {
            Value::Bytes(bytes) => {
                let len = bytes.len() as u64;
                let addr = self.carve_alloc(
                    id,
                    len,
                    1,
                    crate::interp::guestmem::DefaultState::Uninit,
                );
                if !bytes.is_empty() {
                    let _ = self.memory.borrow_mut().write_bytes(addr, &bytes);
                }
                let mut mem = self.memory.borrow_mut();
                mem.set_entry_flat_bytes(addr, true);
                mem.set_entry_layout(addr, Some((len, 1)));
            }
            value => {
                self.carve_alloc(
                    id,
                    4096,
                    8,
                    crate::interp::guestmem::DefaultState::Uninit,
                );
                self.alloc_handles.borrow_mut().insert(id, value);
            }
        }
        id
    }

    /// Create a raw element block of `size` bytes at
    /// alignment `align` through the GuestMemory substrate
    /// allocator — the storage the `__rust_alloc` family and
    /// the libc allocator family hand out. The block's
    /// content is its guest-memory bytes from the start: a
    /// zeroed block reads as zero from its entry's default
    /// state, and no host-side image is materialised at any
    /// size. Returns the new allocation's id, or `None` when
    /// the substrate cannot satisfy the request (the caller
    /// answers the null address, so the guest's
    /// allocation-error path runs).
    pub(crate) fn alloc_insert_sized(
        &self,
        size: u64,
        align: u64,
        zeroed: bool,
    ) -> Option<u64> {
        let align = align.max(1);
        let extent = size.max(align).max(1);
        let default = if zeroed {
            crate::interp::guestmem::DefaultState::Zero
        } else {
            crate::interp::guestmem::DefaultState::Uninit
        };
        let addr = self.memory.borrow().alloc_typed(extent, align, default, None)?;
        let id = self.next_alloc.get();
        self.next_alloc.set(id + 1);
        self.alloc_addrs.borrow_mut().insert(id, addr);
        self.heap_ranges
            .borrow_mut()
            .insert(addr, (id, extent, align));
        let mut mem = self.memory.borrow_mut();
        mem.set_entry_elem_block(addr, true);
        mem.set_entry_layout(addr, Some((size, align)));
        Some(id)
    }

    /// Move allocation `id`'s storage to a fresh carve of
    /// `new_size` bytes at `align` through the substrate
    /// (the `__rust_realloc` / `realloc` shape): the entry —
    /// records, init map — and the bytes the old and new
    /// extents share move with it, and a handle-held value
    /// carries over. The old id is freed and the new
    /// allocation's id returned, or `None` when the
    /// substrate cannot satisfy the new size (the old
    /// allocation then stays live, as a failed native
    /// realloc leaves it).
    pub(crate) fn alloc_realloc(
        &self,
        id: u64,
        new_size: u64,
        align: u64,
    ) -> Option<u64> {
        let old_addr = self.alloc_addrs.borrow().get(&id).copied()?;
        let align = align.max(1);
        let new_extent = new_size.max(align).max(1);
        let new_addr =
            self.memory.borrow_mut().grow_entry(old_addr, new_extent, align)?;
        let new_id = self.next_alloc.get();
        self.next_alloc.set(new_id + 1);
        self.memory
            .borrow_mut()
            .set_entry_layout(new_addr, Some((new_size, align)));
        self.alloc_addrs.borrow_mut().remove(&id);
        self.alloc_addrs.borrow_mut().insert(new_id, new_addr);
        self.heap_ranges.borrow_mut().remove(&old_addr);
        self.heap_ranges
            .borrow_mut()
            .insert(new_addr, (new_id, new_extent, align));
        // The removals bind first and drop their mutable
        // borrows before the insertions borrow again: a
        // borrow taken in an `if let` scrutinee lives for
        // the whole block, and borrowing the same table
        // inside it panics.
        let handle = self.alloc_handles.borrow_mut().remove(&id);
        if let Some(handle) = handle {
            self.alloc_handles.borrow_mut().insert(new_id, handle);
        }
        let exposed = self.alloc_exposed.borrow_mut().remove(&id);
        if exposed {
            self.alloc_exposed.borrow_mut().insert(new_id);
        }
        Some(new_id)
    }

    /// Move allocation `id`'s handle-held value into its
    /// guest-memory bytes, when the value has a byte image
    /// at the allocation's recorded root type — the heap
    /// counterpart of the frame model's slot promotion (see
    /// `promote_local_to_slot` in `frame_mem`): the value is
    /// denominated, checked encodable, and stored through
    /// the codec; the handle entry is dropped. A value that
    /// cannot move stays in the handle table, exactly as a
    /// local with no byte image stays in `local_handles`.
    /// Raw element blocks never promote as a whole: their
    /// recorded type, when any, denominates positions, and
    /// their bytes move through the element access paths.
    pub(crate) fn promote_alloc(&self, frames: &[Frame], id: u64) {
        if self.is_elem_block(id) {
            return;
        }
        let Some(value) = self.alloc_handles.borrow().get(&id).cloned() else {
            return;
        };
        let Some(ty) = self.alloc_ty(id) else {
            return;
        };
        // A bare slice or str root never promotes: the codec
        // stores its elements but cannot load the value back
        // (its length lives only in the fat pointer that
        // names it, never in the allocation), so the value
        // would be lost the moment the handle entry dropped.
        if matches!(ty, Ty::Slice(_) | Ty::Str) {
            return;
        }
        let Some(addr) = self.alloc_addrs.borrow().get(&id).copied() else {
            return;
        };
        // The value's byte image must fit the carve; an
        // unexposed carve grows to the type's size first (a
        // big pointee created before its size was recorded).
        if let Some(size) = self.ty_size(&ty) {
            let extent = self
                .heap_ranges
                .borrow()
                .get(&addr)
                .map(|&(_, e, _)| e)
                .unwrap_or(0);
            if size > extent {
                if self.alloc_exposed.borrow().contains(&id) {
                    return;
                }
                self.recarve_alloc(id, size, 8);
            }
        }
        let Some(addr) = self.alloc_addrs.borrow().get(&id).copied() else {
            return;
        };
        let Some(denominated) = self.denominate_value(frames, &value, None) else {
            return;
        };
        let codec = crate::interp::codec::Codec::new(&self.program());
        if !codec.encodable(&ty, &denominated) {
            return;
        }
        let mut mem = self.memory.borrow_mut();
        if codec.store(&mut mem, addr, &ty, &denominated).is_ok() {
            drop(mem);
            self.alloc_handles.borrow_mut().remove(&id);
        }
    }

    /// Store `value` as the whole content of allocation
    /// `id` (a whole-root write): a flat byte block's bytes
    /// land in its memory; any other value goes through the
    /// handle table and is promoted into the allocation's
    /// bytes when its form has a byte image at the recorded
    /// root type (see `promote_alloc`).
    pub(crate) fn store_alloc_value(
        &self,
        frames: &[Frame],
        id: u64,
        value: Value,
    ) {
        if let Value::Bytes(bytes) = &value {
            let flat = self
                .alloc_entry(id)
                .map(|info| info.flat_bytes)
                .unwrap_or(false);
            if flat {
                let len = bytes.len() as u64;
                let current = self
                    .alloc_entry(id)
                    .and_then(|info| info.layout)
                    .map(|(size, _)| size)
                    .unwrap_or(0);
                if len != current
                    && !self.alloc_exposed.borrow().contains(&id)
                {
                    self.recarve_alloc(id, len, 1);
                }
                if let Some(addr) = self.alloc_addrs.borrow().get(&id).copied()
                {
                    let mut mem = self.memory.borrow_mut();
                    let _ = mem.write_bytes(addr, bytes);
                    mem.set_entry_layout(addr, Some((len, 1)));
                    mem.set_entry_flat_bytes(addr, true);
                }
                return;
            }
        }
        self.alloc_handles.borrow_mut().insert(id, value);
        self.promote_alloc(frames, id);
    }

    /// The allocation table entry of allocation `id`, as a
    /// snapshot, when the allocation is live.
    pub(crate) fn alloc_entry(
        &self,
        id: u64,
    ) -> Option<crate::interp::guestmem::AllocInfo> {
        let addr = self.alloc_addrs.borrow().get(&id).copied()?;
        self.memory.borrow().allocation_info(addr)
    }

    /// Whether allocation `id`'s value lives in the handle
    /// table (it has no byte image in guest memory).
    pub(crate) fn alloc_is_handle_held(&self, id: u64) -> bool {
        self.alloc_handles.borrow().contains_key(&id)
    }

    /// Record the final state of the owned iterator a consumer
    /// builtin has just driven to exhaustion (see the
    /// `consumed_iter_final` field).
    pub(crate) fn note_consumed_iter_final(&self, state: Value) {
        *self.consumed_iter_final.borrow_mut() = Some(state);
    }

    /// The current value held in allocation `id`, if it is
    /// live: the handle table's value when the allocation is
    /// handle-held; otherwise the value its bytes hold — a
    /// flat byte block reads back as its bytes, and a typed
    /// allocation loads through the lenient codec at its
    /// recorded root type (uninitialised leaves decode as
    /// `Value::Uninit`, as a frame slot's load answers). A
    /// raw element block with no recorded root type has no
    /// whole value: its positions are read through the
    /// element access paths, never as one value.
    pub(crate) fn alloc_value(&self, id: u64) -> Option<Value> {
        if let Some(value) = self.alloc_handles.borrow().get(&id) {
            return Some(value.clone());
        }
        let addr = self.alloc_addrs.borrow().get(&id).copied()?;
        let info = self.memory.borrow().allocation_info(addr)?;
        if info.flat_bytes {
            let len = info.layout.map(|(size, _)| size).unwrap_or(0);
            let mut bytes = vec![0u8; len as usize];
            self.memory.borrow().read_bytes(addr, &mut bytes).ok()?;
            return Some(Value::Bytes(bytes));
        }
        if let Some(ty) = info.ty {
            if let Ok(value) = crate::interp::codec::Codec::lenient(&self.program())
                .load(&self.memory.borrow(), addr, &ty)
            {
                return Some(value);
            }
        }
        // A raw element block whose bytes are all
        // initialised: its whole value is its byte string.
        // (A partially initialised block has no whole value:
        // its positions are read through the element access
        // paths, which judge each span's init state.)
        if info.elem_block && info.size > 0 {
            let mut bytes = vec![0u8; info.size as usize];
            let span = self
                .memory
                .borrow()
                .read_span(addr, &mut bytes)
                .ok()?;
            if matches!(
                span,
                Some(crate::interp::guestmem::InitSpan::AllInit)
            ) {
                return Some(Value::Bytes(bytes));
            }
        }
        None
    }


    /// Record the declared type of allocation `id` in its
    /// GuestMemory table entry. A creation point that knows
    /// the type calls this once, when the allocation is made.
    /// The record is the allocation's own: retargeting a
    /// pointer at the same storage (an `assume_init`
    /// transmute is the canonical case) does not move it,
    /// because the storage was created for the recorded type
    /// whatever the pointer that reaches it declares.
    /// Recording a type also tries to move a handle-held
    /// value into the allocation's bytes (see
    /// `promote_alloc`): the recorded type is what the value
    /// needed to gain a byte image.
    pub(crate) fn record_alloc_ty(&self, id: u64, ty: Ty) {
        if let Some(addr) = self.alloc_addrs.borrow().get(&id).copied() {
            self.memory.borrow_mut().set_entry_ty(addr, Some(ty));
        }
        self.promote_alloc(&[], id);
    }

    /// The declared type recorded for allocation `id`, if its
    /// creation point knew one.
    pub(crate) fn alloc_ty(&self, id: u64) -> Option<Ty> {
        self.alloc_entry(id).and_then(|info| info.ty)
    }

    /// Whether the indices over allocation `id` are denominated
    /// by the type its creation point recorded in the
    /// allocation table: the recorded type is a sequence, so
    /// an index names an element of that sequence -- exactly as
    /// an index over a static array is denominated by the
    /// static's recorded type -- not a count of the units of
    /// whatever pointer currently denotes the position. The
    /// recorded element size must be known and nonzero, the
    /// same conditions under which
    /// [`Self::alloc_typed_offset_absorb`] denominates a
    /// displacement by it.
    pub(crate) fn alloc_index_is_typed(&self, id: u64) -> bool {
        match self.alloc_ty(id) {
            Some(Ty::Array(elem, _)) | Some(Ty::Slice(elem)) => {
                matches!(self.ty_size(&elem), Some(size) if size > 0)
            }
            _ => false,
        }
    }

    /// Whether the ADT `name` (a recorded allocation type, with
    /// generic arguments dropped as `Ty::Adt` carries them) is a
    /// single-field struct: a wrapper whose stored form is one
    /// layer around its one field at every width, never the
    /// position's own multi-part value. The instance's debug
    /// shape answers it (see `debug_shape_for_def`, which
    /// resolves the monomorphic instance of a bare name); an
    /// ADT with no recorded shape is not judged a wrapper.
    pub(crate) fn adt_is_single_field_wrapper(&self, name: &str) -> bool {
        match self.debug_shape_for_def(name) {
            Some(shape) => {
                shape.kind == sparagmos_mir::AdtShapeKind::Struct
                    && shape.variants.len() == 1
                    && shape.variants[0].fields.len() == 1
            }
            None => false,
        }
    }

    pub(crate) fn new_box(&self, pointee: Value) -> Value {
        let id = self.alloc_insert(pointee);
        Value::Enum {
            variant: 0,
            fields: vec![Value::Ref(RefTarget::Alloc {
                id,
                projection: Vec::new(),
            })],
        }
    }

    /// The current contents of allocation `id` (a clone; the
    /// storage is the shared guest memory, so writes go
    /// through `write_resolved`, never through this copy).
    pub(crate) fn alloc_base(&self, id: u64) -> InterpResult<Value> {
        self.alloc_value(id)
            .ok_or_else(|| self.missing_alloc(id))
    }




    /// Mark an allocation as a raw element block: the record
    /// lives in the allocation's GuestMemory table entry.
    pub(crate) fn mark_elem_block(&self, id: u64) {
        if let Some(addr) = self.alloc_addrs.borrow().get(&id).copied() {
            self.memory.borrow_mut().set_entry_elem_block(addr, true);
        }
    }

    /// Whether an allocation is a raw element block.
    /// The projection a raw element block's access uses: a
    /// lone byte offset (the denomination a differently sized
    /// pointer cast left on the pointer, see `PtrCastUnits`)
    /// denotes the block's byte slot of that offset — the
    /// block's slots are byte positions for a byte-denominated
    /// pointer exactly as they are element positions for an
    /// element-denominated one, and the two denominations are
    /// kept apart by the projection form itself. Any other
    /// projection passes through unchanged.
    pub(crate) fn elem_block_projection(
        &self,
        id: u64,
        projection: &[RefProj],
    ) -> Vec<RefProj> {
        if self.is_elem_block(id) {
            if let Some(RefProj::ByteOffset(d)) = projection.first() {
                if let Ok(i) = usize::try_from(*d) {
                    let mut out = vec![RefProj::Index(i)];
                    out.extend_from_slice(&projection[1..]);
                    return out;
                }
            }
            // A field-first projection addresses the pointee's
            // own structure: the block's base pointer denotes
            // its first element, so the element step belongs in
            // front. (A plain field step would otherwise land
            // on the block's element tuple itself, whose field
            // 0 happens to be the element and whose other
            // fields do not exist.) Index- and sub-slice-first
            // projections already denote positions in the
            // block's element sequence and keep their form.
            if matches!(
                projection.first(),
                Some(
                    RefProj::Field(_)
                        | RefProj::UnionField { .. }
                        | RefProj::Downcast(_)
                )
            ) {
                let mut out = vec![RefProj::Index(0)];
                out.extend_from_slice(projection);
                return out;
            }
        }
        projection.to_vec()
    }

    /// Mark element block `id` as demoted from guest
    /// memory into the handle table (see
    /// `AllocEntry::demoted` in `guestmem`).
    pub(crate) fn mark_alloc_demoted(&self, id: u64) {
        if let Some(addr) = self.alloc_addrs.borrow().get(&id).copied() {
            self.memory.borrow_mut().set_entry_demoted(addr, true);
        }
    }

    /// Whether element block `id` was demoted from guest
    /// memory into the handle table.
    pub(crate) fn alloc_was_demoted(&self, id: u64) -> bool {
        self.alloc_entry(id).map(|info| info.demoted).unwrap_or(false)
    }

    pub(crate) fn is_elem_block(&self, id: u64) -> bool {
        self.alloc_entry(id)
            .map(|info| info.elem_block)
            .unwrap_or(false)
    }

    /// Record the width (in bytes) an access denominated
    /// element block `id`'s elements in: the first
    /// denomination stands, a second that agrees confirms
    /// it, and one that disagrees marks the block ambiguous,
    /// after which no denomination is ever taken from the
    /// record. The record lives in the allocation's
    /// GuestMemory table entry.
    pub(crate) fn record_elem_block_width(&self, id: u64, width: u64) {
        if width == 0 {
            return;
        }
        if let Some(addr) = self.alloc_addrs.borrow().get(&id).copied() {
            self.memory
                .borrow_mut()
                .record_entry_elem_width(addr, width);
        }
    }

    /// The unambiguous element width recorded for element
    /// block `id`, if any access denominated one.
    pub(crate) fn elem_block_width(&self, id: u64) -> Option<u64> {
        self.alloc_entry(id).and_then(|info| info.elem_width).flatten()
    }

    /// Whether allocation `id`'s drop glue has completed:
    /// glue reads (and only glue reads) treat a dropped
    /// allocation as empty, though its bytes stay in place
    /// until the free, as a native drop leaves them (the
    /// owning box's destructor body still reads the
    /// pointee's metadata on its way to that free). The
    /// record lives in the allocation's GuestMemory table
    /// entry (see `GuestMemory::drop_completed`).
    pub(crate) fn alloc_glue_dropped(&self, id: u64) -> bool {
        self.alloc_addrs
            .borrow()
            .get(&id)
            .copied()
            .map(|addr| self.memory.borrow().drop_completed(addr))
            .unwrap_or(false)
    }

    /// Record that allocation `id`'s drop glue has
    /// completed (see `alloc_glue_dropped`).
    pub(crate) fn mark_alloc_glue_dropped(&self, id: u64) {
        if let Some(addr) = self.alloc_addrs.borrow().get(&id).copied() {
            self.memory.borrow_mut().mark_drop_completed(addr);
        }
    }

    /// Return allocation `id`'s heap range to the guest
    /// allocator (see `alloc_address`): the address denotes
    /// nothing from here on, and a later allocation may reuse
    /// the range, as a native free allows.
    pub(crate) fn release_alloc_address(&self, id: u64) {
        if let Some(addr) = self.alloc_addrs.borrow_mut().remove(&id) {
            if let Some((_, extent, align)) =
                self.heap_ranges.borrow_mut().remove(&addr)
            {
                self.memory.borrow().dealloc(addr, extent, align);
            }
        }
    }

    /// Free allocation `id`: its carve returns to the guest
    /// allocator (which removes its table entry — the folded
    /// records die with it) and its handle value, if any, is
    /// dropped. Freeing an id that is not present is not an
    /// error: glue also runs for places whose box was
    /// fabricated rather than allocated.
    pub(crate) fn free_alloc(&self, id: u64) {
        self.release_alloc_address(id);
        self.alloc_handles.borrow_mut().remove(&id);
        self.alloc_exposed.borrow_mut().remove(&id);
    }

    /// Set the discriminant of the ADT value `value` to `variant`,
    /// as a `SetDiscriminant` statement does: a coroutine keeps both
    /// of its storages (the transform writes the entered state's
    /// fields through its downcast before the tag moves, and values
    /// saved for other states must survive the change), an enum's
    /// old payload is invalidated.
    pub(crate) fn set_discriminant_value(
        value: &mut Value,
        variant: u32,
        place: &Place,
    ) -> InterpResult<()> {
        match value {
            Value::Coroutine { variant: current, .. } => {
                *current = variant;
                // The state storage is shared between states: the
                // fields stay in place. The transform sets the tag
                // of the state it is entering only after (or before)
                // storing that state's fields through downcast
                // projections, and values saved for later states
                // must survive this tag change.
                Ok(())
            }
            Value::Enum {
                variant: current,
                fields,
            } => {
                if *current != variant {
                    *current = variant;
                    // The old payload is invalidated, as in MIR.
                    fields.clear();
                }
                // A SetDiscriminant naming the variant the place
                // already holds is a tag-only write: in the
                // writes-first order (the order the coroutine
                // transform also uses) the new variant's fields were
                // already stored through its downcast, which
                // switched the tag when it rematerialized the
                // payload, and those stores must survive this
                // statement.
                Ok(())
            }
            other => Err(InterpError::type_mismatch(
                format!("SetDiscriminant on {place}"),
                "ADT value",
                other.kind_name(),
            )),
        }
    }
}

impl<'a> Interpreter<'a> {
    /// Whether a pointer into allocation `id` denotes the
    /// allocation's own base for the allocation family (a free,
    /// or a realloc's move-out of the old block): the projection
    /// must consist of zero steps only, and a nonempty zero-step
    /// projection denotes the base only when the allocation is a
    /// raw element block. In a value-holding allocation the same
    /// step denotes a position inside the stored value -- the
    /// first element of a stored `Vec` value's buffer, reached
    /// through the owning wrapper around it -- whose storage is
    /// the value's own, not the allocation's, so freeing or
    /// moving the allocation under it would destroy the wrapper's
    /// storage instead of the buffer's.
    pub(crate) fn alloc_ptr_is_base(&self, id: u64, projection: &[RefProj]) -> bool {
        projection_is_base(projection)
            && (projection.is_empty() || self.is_elem_block(id))
    }
}
