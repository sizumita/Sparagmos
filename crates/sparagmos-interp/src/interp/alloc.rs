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
        // The buffer pointer travels in the allocation form
        // or, since pointers became addresses, in the address
        // form: either names this note's allocation when it
        // is the block's base and the block is still live.
        let live = match &ptr {
            Value::Ref(RefTarget::Alloc { id, projection }) => {
                self.alloc_ptr_is_base(*id, projection)
                    && self.alloc_addrs.borrow().contains_key(id)
            }
            Value::Ref(RefTarget::Address(addr)) => {
                matches!(self.alloc_at_heap_address(*addr), Some((_, 0)))
            }
            _ => return,
        };
        if !live {
            return;
        }
        // The shim receives the block's base pointer: an
        // element block's base also travels in the element-0
        // form, which the deallocation path does not price.
        let ptr = match ptr {
            Value::Ref(RefTarget::Alloc { id, .. }) => Value::Ref(RefTarget::Alloc {
                id,
                projection: Vec::new(),
            }),
            other => other,
        };
        let Some(shim) = self.program().alloc_shims.get("__rust_dealloc") else {
            return;
        };
        let shim = shim.clone();
        let _ = self.call_callable_to_completion(
            frames,
            &Value::FnPtr(self.fn_address(&shim)),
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
            &Value::FnPtr(self.fn_address(&shim)),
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
            &Value::FnPtr(self.fn_address(&shim)),
            vec![Value::Uint(size), align_arg],
        )?;
        Ok(Some(ptr))
    }
}

/// Whether a decoded element value is uninitialised in
/// every leaf: the lenient load of a position nothing
/// was stored at. Aggregates are uninitialised when all
/// their fields are; every other form is a stored value.
pub(crate) fn value_wholly_uninit(value: &Value) -> bool {
    match value {
        Value::Uninit => true,
        Value::Tuple(items) => items.iter().all(value_wholly_uninit),
        Value::Enum { fields, .. } => {
            fields.iter().all(value_wholly_uninit)
        }
        _ => false,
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
    /// constant `seed`, unless it is already seeded: the seed's
    /// value is stored as the storage's content through
    /// [`Self::store_static_value`], which encodes it into the
    /// static's span of the guest statics region when it has a
    /// byte image at the recorded type. A static whose
    /// initializer mentions itself (or a cycle of statics) through
    /// a reference does not recurse: the nested reference
    /// evaluates to a pointer at the static's pre-assigned
    /// address, exactly as the nested reference in a native
    /// static initializer names the static's address.
    pub(crate) fn seed_static(&self, name: &str, seed: &Constant) -> InterpResult<()> {
        if self.statics_seeded.borrow().contains(name) {
            return Ok(());
        }
        if !self.statics_seeding.borrow_mut().insert(name.to_string()) {
            return Ok(());
        }
        let value = self.eval_constant(seed);
        self.statics_seeding.borrow_mut().remove(name);
        let value = value?;
        self.store_static_value(name, value);
        self.statics_seeded.borrow_mut().insert(name.to_string());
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
    pub(crate) fn seed_static_from_program(&self, name: &str) -> InterpResult<()> {
        if self.statics_seeded.borrow().contains(name)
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
        self.seed_static(name, seed)
    }

    /// The const encoder's load pass: seed every static the
    /// program's seed table names, so each static's storage
    /// holds its initializer's byte image before any code runs
    /// (addresses were assigned by `init_address_space`, so a
    /// seed that mentions another static encodes its known
    /// address). Best effort by design: a seed whose evaluation
    /// fails here stays unseeded, and the failure surfaces at
    /// the first touch that demands the storage, exactly as it
    /// did when seeding was lazy.
    pub(crate) fn init_statics(&self) {
        let names: Vec<String> = self.program.static_seeds.keys().cloned().collect();
        for name in &names {
            let _ = self.seed_static_from_program(name);
        }
    }

    /// The recorded type of the static `name`'s storage: the
    /// type tables are keyed by the static's own name; a
    /// thread-local storage's key names its owning thread first
    /// (see `tls_store_key`), and its type is its base static's.
    pub(crate) fn static_ty(&self, name: &str) -> Option<Ty> {
        let base_name = name
            .strip_prefix("\u{1}tls\u{1}")
            .and_then(|rest| rest.split_once('\u{1}').map(|(_, n)| n))
            .unwrap_or(name);
        self.program().static_tys.get(base_name).cloned()
    }

    /// Whether the static `name`'s value lives in the handle
    /// table (it has no byte image in the statics region).
    pub(crate) fn static_is_handle_held(&self, name: &str) -> bool {
        self.static_handles.borrow().contains_key(name)
    }

    /// Store `value` as the whole content of the static
    /// `name`'s storage (a whole-root write): the value is
    /// encoded into the static's span of the statics region
    /// through the codec when it has a byte image at the
    /// recorded type; any other value — a host handle, a bare
    /// slice/str root, the uninitialised marker (a state, not a
    /// byte image: the handle table answers it exactly), or a
    /// shape the codec cannot encode — is held in the handle
    /// table, and a later byte-form store replaces it there.
    pub(crate) fn store_static_value(&self, name: &str, value: Value) {
        // A reference to an interned constant block denotes
        // the block's aggregate value (a constant aggregate
        // used as a static's seed, or assigned to a mutable
        // static): hold the block itself rather than storing
        // the block's const-region address as the static's
        // value. The collapse is the aggregate's own level
        // only: when the static's type is itself a pointer,
        // the static's value IS the reference and the block
        // is its pointee, so the reference is stored as the
        // pointer it is (the codec path below).
        if let Value::Ref(RefTarget::Address(addr)) = &value {
            let pointer_typed = matches!(
                self.static_ty(name),
                Some(Ty::Ref(..) | Ty::FnPtr)
            );
            if !pointer_typed {
                if let Some((bytes, relocs)) = self.const_block_image(*addr) {
                    self.static_handles.borrow_mut().insert(
                        name.to_string(),
                        Value::ErasedBlock { bytes, relocs },
                    );
                    return;
                }
            }
        }
        if value != Value::Uninit {
            if let Some(ty) = self.static_ty(name) {
                if !matches!(
                    ty,
                    Ty::Slice(_) | Ty::Str | Ty::Dynamic(_) | Ty::Foreign(_) | Ty::Never
                ) {
                    let codec = crate::interp::codec::Codec::new(&self.program());
                    if codec.encodable(&ty, &value) {
                        let addr = self.static_address(name);
                        let stored = {
                            let mut mem = self.memory.borrow_mut();
                            codec.store(&mut mem, addr, &ty, &value).is_ok()
                        };
                        if stored {
                            if matches!(value, Value::Bytes(_)) {
                                self.memory
                                    .borrow_mut()
                                    .set_entry_flat_bytes(addr, true);
                            }
                            self.static_handles.borrow_mut().remove(name);
                            return;
                        }
                    }
                }
            }
        }
        self.static_handles
            .borrow_mut()
            .insert(name.to_string(), value);
    }

    /// The current value of the static `name`'s storage: the
    /// handle table's value when the static is handle-held;
    /// otherwise the value its statics-region bytes hold — a
    /// flat byte static reads back as its bytes, and any other
    /// static loads through the lenient codec at its recorded
    /// type (uninitialised leaves decode as `Value::Uninit`, as
    /// a frame slot's load answers). An unseeded static is
    /// seeded from the program's seed table on demand; a static
    /// with no seed and no storage is the missing-static error.
    pub(crate) fn static_value(&self, name: &str) -> InterpResult<Value> {
        if let Some(value) = self.static_handles.borrow().get(name) {
            return Ok(value.clone());
        }
        if !self.statics_seeded.borrow().contains(name) {
            self.seed_static_from_program(name)?;
        }
        let addr = self.static_address(name);
        {
            let mem = self.memory.borrow();
            if let Some(info) = mem.allocation_info(addr) {
                if info.flat_bytes {
                    let len = info.layout.map(|(size, _)| size).unwrap_or(0);
                    let mut bytes = vec![0u8; len as usize];
                    mem.read_bytes(addr, &mut bytes)?;
                    return Ok(Value::Bytes(bytes));
                }
            }
        }
        let Some(ty) = self.static_ty(name) else {
            return Err(self.missing_static(name));
        };
        crate::interp::codec::Codec::lenient(&self.program())
            .load(&self.memory.borrow(), addr, &ty)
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
        let mut names: Vec<String> =
            self.statics_seeded.borrow().iter().cloned().collect();
        for key in self.static_handles.borrow().keys() {
            if !names.contains(key) {
                names.push(key.clone());
            }
        }
        let mut found: Option<Value> = None;
        for key in &names {
            let base = key.split('#').next().unwrap_or(key);
            if base == item || base.rsplit("::").next() == Some(item) {
                if found.is_some() {
                    return None;
                }
                found = Some(self.static_value(key).ok()?);
            }
        }
        found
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
        // A sequence type on record counts the block's
        // elements at the old extent: a reallocation that
        // lands on a whole number of elements re-counts it,
        // so element positions keep denominating in the
        // element type rather than in a stale one-element
        // array (whose loads return each element wrapped in
        // the array's own one-field shape).
        if let Some(Ty::Array(elem, _)) = self.alloc_ty(new_id) {
            if let Some(elem_size) = self.ty_size_full(&elem) {
                if elem_size > 0 && new_size % elem_size == 0 {
                    let count = new_size / elem_size;
                    self.record_alloc_ty(
                        new_id,
                        Ty::Array(elem, count),
                    );
                }
            }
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
        // The value's byte image must fit the carve, and the
        // carve must satisfy the type's alignment: an
        // unexposed carve is re-carved to the type's layout
        // first (a big or highly aligned pointee created
        // before its layout was recorded -- the placeholder
        // carve of `alloc_insert` carries neither the size
        // nor the alignment the pointee's address must
        // honour when the guest observes it).
        if let Some(size) = self.ty_size(&ty) {
            let align = self.ty_align(&ty).unwrap_or(1).max(1);
            let (extent, carve_align) = self
                .heap_ranges
                .borrow()
                .get(&addr)
                .map(|&(_, e, a)| (e, a))
                .unwrap_or((0, 1));
            let needed = size.max(align).max(1);
            if needed > extent || align > carve_align {
                if self.alloc_exposed.borrow().contains(&id) {
                    // The address is already guest-visible and
                    // can no longer move. A value that would
                    // not fit stays unpromoted, as before; one
                    // that fits but sits under-aligned keeps
                    // the carve it has.
                    if size > extent {
                        return;
                    }
                } else {
                    self.recarve_alloc(id, needed.max(extent), align);
                }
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
        if info.elem_block {
            // An element block's recorded type is its
            // ELEMENT type, not a root type: loading the
            // block whole at it would return its first
            // element as the block's value, and every
            // consumer that resolves the block whole (a
            // slice's base value, a debug formatter's
            // argument) would see one element where the
            // sequence stands. The block's whole value is
            // its element sequence, loaded element by
            // element through the codec.
            if let Some(elems) = self.elem_block_elements(id) {
                // Only a fully initialised sequence is a
                // whole value: a block with an unwritten
                // tail (a buffer's spare capacity) has no
                // whole value, and its consumers judge it
                // through the element paths, which carry
                // the length the block itself does not
                // know.
                if !elems.iter().any(value_wholly_uninit) {
                    return Some(Value::Tuple(elems));
                }
            }
        }
        // An element block never loads whole at its recorded
        // type: the record denominates the block's elements,
        // so a whole load at it would return the first
        // element as the block's value (and a subslice
        // window over that scalar then judges against a
        // one-element length). Its whole value is the
        // element sequence above, or the byte string below.
        if !info.elem_block {
            if let Some(ty) = info.ty {
                if let Ok(value) = crate::interp::codec::Codec::lenient(&self.program())
                    .load(&self.memory.borrow(), addr, &ty)
                {
                    return Some(value);
                }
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

    /// The slot sequence of a memory-resident raw element
    /// block, in the form the storage walks consume: one
    /// slot per byte position of the block, holding the
    /// element value that starts at that position in the
    /// bucket region (positions before `ctrl_offset`, at
    /// element starts, decoded by the codec's lenient
    /// load -- an element's padding bytes stay
    /// uninitialised by construction, so no whole-span
    /// initialisation is demanded) and the raw byte at
    /// every position from
    /// `ctrl_offset` on. Positions holding no value stay
    /// the uninitialised value. The block's bytes are the
    /// only source: the walk over them sees exactly the
    /// entries the block's memory holds, where the
    /// handle-held form of the same block held them as a
    /// slot tuple built by projected writes. `None` when
    /// the block is handle-held, is not a raw element
    /// block, or has no element type on record to decode
    /// the bucket region with.
    pub(crate) fn elem_block_slot_values(
        &self,
        id: u64,
        ctrl_offset: usize,
    ) -> Option<Vec<Value>> {
        if self.alloc_is_handle_held(id) {
            return None;
        }
        let info = self.alloc_entry(id)?;
        if !info.elem_block {
            return None;
        }
        let addr = self.alloc_addrs.borrow().get(&id).copied()?;
        let extent = info.size as usize;
        if ctrl_offset > extent {
            return None;
        }
        let elem_ty = self.alloc_ty(id)?;
        let elem_size = usize::try_from(self.ty_size_full(&elem_ty)?).ok()?;
        if elem_size == 0 {
            return None;
        }
        let codec = crate::interp::codec::Codec::lenient(&self.program());
        let mem = self.memory.borrow();
        let mut slots = vec![Value::Uninit; extent];
        let mut pos = 0usize;
        while pos + elem_size <= ctrl_offset {
            // The element's value is the lenient load at
            // its position -- not a whole-span initialised
            // check: an element's byte image includes its
            // type's padding, which no store initialises,
            // so a span test would refuse every padded
            // element. A position nothing was stored at
            // loads as the wholly-uninitialised value and
            // keeps the uninitialised slot.
            if let Ok(value) = codec.load(&mem, addr + pos as u64, &elem_ty) {
                if !value_wholly_uninit(&value) {
                    slots[pos] = value;
                }
            }
            pos += elem_size;
        }
        if ctrl_offset < extent {
            let bytes = mem
                .read_bytes_maybe(
                    addr + ctrl_offset as u64,
                    (extent - ctrl_offset) as u64,
                )
                .ok()?;
            for (i, byte) in bytes.into_iter().enumerate() {
                slots[ctrl_offset + i] = match byte {
                    Some(byte) => Value::Uint(byte as u128),
                    None => Value::Uninit,
                };
            }
        }
        Some(slots)
    }

    /// The elements of a memory-resident raw element
    /// block, one per element position of the block's
    /// extent, decoded by the codec's lenient load at the
    /// element type on record: the whole-load a consumer
    /// of the block's sequence performs (a ring buffer's
    /// slots for `vec_deque_elements`), where the
    /// handle-held form of the same block held the
    /// sequence as a tuple. A position nothing was stored
    /// at reads as the uninitialised value (an element's
    /// padding stays uninitialised by construction, so no
    /// whole-span initialisation is demanded -- see
    /// `elem_block_slot_values`). `None` when the block
    /// is handle-held, is not a raw element block, or has
    /// no element type on record to decode with.
    pub(crate) fn elem_block_elements(
        &self,
        id: u64,
    ) -> Option<Vec<Value>> {
        let info = self.alloc_entry(id)?;
        if !info.elem_block {
            return None;
        }
        if self.alloc_is_handle_held(id) {
            // A handle-held block's elements are its held
            // value's items: the demote fiction is the
            // block's element sequence, patched at element
            // positions by the projected writes, exactly as
            // the memory-resident reading below assembles
            // the sequence from the block's bytes. The
            // judgement is the extent arithmetic the byte
            // reading performs -- the held tuple counts as
            // the sequence only when its length is the
            // block's extent denominated in the element
            // size the record (or the width record) names:
            // a held value of any other length is a
            // different fiction (one element held whole, a
            // partial seed), whose items are not the
            // block's elements, and the block keeps the
            // refusal it had.
            let held = {
                let store = self.alloc_handles.borrow();
                match store.get(&id) {
                    Some(Value::Tuple(items)) => items.clone(),
                    _ => return None,
                }
            };
            let (elem_ty, elem_size) = match self.alloc_ty(id) {
                Some(recorded) => {
                    let elem_ty = match &recorded {
                        Ty::Array(elem, _) | Ty::Slice(elem)
                            if sequence_elem_denomination(elem) =>
                        {
                            (**elem).clone()
                        }
                        _ => recorded,
                    };
                    let size =
                        usize::try_from(self.ty_size_full(&elem_ty)?)
                            .ok()?;
                    (Some(elem_ty), size)
                }
                None => (
                    None,
                    usize::try_from(self.elem_block_width(id)?).ok()?,
                ),
            };
            if elem_size == 0 || info.size as usize % elem_size != 0 {
                return None;
            }
            let count = info.size as usize / elem_size;
            // The fiction holds the elements that were
            // written; the block's remaining positions are
            // its unwritten tail (a vector buffer's spare
            // capacity above all), which the memory reading
            // reports as uninitialised elements, so the
            // held items pad to the block's count with the
            // uninitialised value. A held tuple longer
            // than the count is not the sequence (one
            // element held whole spills its fields into a
            // tuple of the field count, which a small block
            // cannot house as elements), and a held item
            // that is not a value of the element type is
            // not an element either: both keep the refusal.
            if held.len() > count {
                return None;
            }
            if let Some(elem_ty) = &elem_ty {
                if held.iter().any(|item| {
                    *item != Value::Uninit
                        && !crate::interp::values::value_fits_ty(
                            item, elem_ty,
                        )
                }) {
                    return None;
                }
            }
            let mut elems = held;
            elems.resize(count, Value::Uninit);
            return Some(elems);
        }
        let addr = self.alloc_addrs.borrow().get(&id).copied()?;
        // The recorded type denominates the block's elements:
        // a block whose creation point recorded the element
        // type itself is denominated by it directly, and a
        // block that recorded a sequence type (a boxed
        // array's pointee, above all) is denominated by that
        // sequence's element type -- the recorded sequence
        // describes the block's whole contents, exactly as
        // an index over the allocation names an element of
        // that sequence (see `alloc_index_is_typed`). The
        // sequence denomination applies only to an element
        // type the codec loads whole (see
        // `sequence_elem_denomination`): an aggregate element
        // outside that judgement (a fieldless enum above all)
        // has no codec load of its own -- the load would fail
        // and report every element uninitialised -- and its
        // stored form is what the element consumers judge,
        // so the block keeps the sequence denomination (one
        // element, the whole stored sequence) it had before.
        let recorded = self.alloc_ty(id)?;
        let elem_ty = match &recorded {
            Ty::Array(elem, _) | Ty::Slice(elem)
                if sequence_elem_denomination(elem) =>
            {
                (**elem).clone()
            }
            _ => recorded,
        };
        let elem_size =
            usize::try_from(self.ty_size_full(&elem_ty)?).ok()?;
        if elem_size == 0 {
            return None;
        }
        let count = info.size as usize / elem_size;
        let codec = crate::interp::codec::Codec::lenient(&self.program());
        let mem = self.memory.borrow();
        let mut out = Vec::with_capacity(count);
        for k in 0..count {
            let at = addr + (k * elem_size) as u64;
            match codec.load(&mem, at, &elem_ty) {
                Ok(value) if !value_wholly_uninit(&value) => {
                    out.push(value)
                }
                _ => out.push(Value::Uninit),
            }
        }
        Some(out)
    }

    /// Account a zero-sized write at an element position
    /// of an element block in the block's held value. The
    /// write carries no bytes, so the block's byte image
    /// cannot record it (the write itself stays the no-op
    /// `write_resolved_typed` performs), but the position
    /// it names is one of the block's elements: the held
    /// tuple is the block's element sequence -- the
    /// accounting every element consumer of a handle-held
    /// block reads (see `elem_block_elements`) -- and a
    /// buffer built by pushes of a zero-sized element
    /// stands or falls by it, since those pushes are
    /// exactly these writes. The tuple grows to the
    /// written position with uninitialised slots (the
    /// elided-store form a never-written element slot
    /// takes) and the written slot takes the written
    /// value, as a sized element write leaves it. Only a
    /// whole-element position is accounted -- the block's
    /// root or one index step, in the block's own
    /// denomination: a write into an element's interior
    /// or at any other shape keeps the plain no-op, as
    /// does a block whose held value is not the element
    /// tuple (a different fiction, whose accounting is
    /// its own).
    pub(crate) fn account_zero_sized_element_write(
        &self,
        target: &Resolved,
        value: &Value,
    ) {
        let Resolved::Alloc { id, projection } = target else {
            return;
        };
        let id = *id;
        if !self.is_elem_block(id) {
            return;
        }
        let translated = self.elem_block_projection(id, projection);
        let position = match translated.as_slice() {
            [] => 0,
            [RefProj::Index(k)] => *k,
            _ => return,
        };
        let mut store = self.alloc_handles.borrow_mut();
        let Some(Value::Tuple(items)) = store.get_mut(&id) else {
            return;
        };
        if items.len() <= position {
            items.resize(position + 1, Value::Uninit);
        }
        items[position] = value.clone();
    }

    /// The element at a bare element position of an
    /// element block, for drop glue's per-element sessions
    /// (see `read_at_raw` in the glue module): the block
    /// as a whole has no value while part of it stands
    /// unwritten -- a buffer's spare capacity is exactly
    /// that -- so `alloc_value` declines it, yet one
    /// element position reads on its own through the same
    /// per-element reading the whole value composes. A
    /// position that stands unwritten (a spare-capacity
    /// slot, a moved-out element) has no glue, exactly as
    /// the whole-value decline answered for it. `None`
    /// when the projection is not a bare element position
    /// of an element block, or the position's element is
    /// uninitialised or unreadable.
    pub(crate) fn elem_block_element(
        &self,
        id: u64,
        projection: &[RefProj],
    ) -> Option<Value> {
        if !self.is_elem_block(id) {
            return None;
        }
        let translated = self.elem_block_projection(id, projection);
        let [RefProj::Index(k)] = translated.as_slice() else {
            return None;
        };
        let elems = self.elem_block_elements(id)?;
        let elem = elems.get(*k)?;
        if value_wholly_uninit(elem) {
            return None;
        }
        Some(elem.clone())
    }

    /// The heap allocation whose range contains `addr`,
    /// with the address's offset inside it: the heap half
    /// of `resolve_address`, for consumers that hold a
    /// bare address (an aggregate's buffer pointer in its
    /// address form) and no frames to resolve through.
    pub(crate) fn alloc_at_heap_address(
        &self,
        addr: u64,
    ) -> Option<(u64, u64)> {
        let ranges = self.heap_ranges.borrow();
        let (base, (id, size, _)) =
            ranges.range(..=addr).next_back()?;
        let (base, id, size) = (*base, *id, *size);
        if addr < base + size || addr == base {
            Some((id, addr - base))
        } else {
            None
        }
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
        // The rules compose: a pointer displaced from an
        // already displaced base carries one byte offset
        // per displacement (a scan over a sub-slice of a
        // path's buffer forms exactly it), and folding the
        // first displacement can expose the next one's
        // prefix in the folded form, so the translation
        // runs to a fixed point. Each folding pass removes
        // one byte-offset step and the field-first pass
        // fires at most once ahead of them, so the loop
        // terminates.
        let mut current = projection.to_vec();
        while let Some(next) = self.elem_block_projection_once(id, &current) {
            if next == current {
                break;
            }
            current = next;
        }
        current
    }

    fn elem_block_projection_once(
        &self,
        id: u64,
        projection: &[RefProj],
    ) -> Option<Vec<RefProj>> {
        if self.is_elem_block(id) {
            if let Some(RefProj::ByteOffset(d)) = projection.first() {
                if let Ok(i) = usize::try_from(*d) {
                    let mut out = vec![RefProj::Index(i)];
                    out.extend_from_slice(&projection[1..]);
                    return Some(out);
                }
            }
            // A byte displacement behind leading steps
            // that all denote position zero (a buffer
            // pointer formed as the block's element 0 --
            // by an element step, or by the field-0 entries
            // of the pointee's own wrapper chain, which
            // start at the block's base -- then offset in
            // bytes by a raw-pointer add -- the shape a
            // vector's `as_mut_ptr().add(len)` takes at
            // O3, and the shape a path's byte scan forms
            // through the `Path`/`OsStr` field chain): the
            // steps before the displacement contribute
            // position zero, so the whole prefix is the
            // displacement's own byte position.
            if let Some(at) = projection
                .iter()
                .position(|s| matches!(s, RefProj::ByteOffset(_)))
            {
                // A byte displacement behind a leading
                // element step and the field-0 entries of
                // that element's wrapper chain (a pointer
                // formed at element `k` of the block -- a
                // sub-slice's start -- then offset in
                // bytes: a byte scan over a path's
                // file-name part forms exactly it): the
                // prefix denotes element position `k`, and
                // the displacement folds into it in the
                // block's recorded element width -- one
                // byte wide, the sum itself; wider, the
                // byte position the pair denotes, folded
                // only where it names a whole element.
                // With no width on record the pair's
                // denomination is unjudged and the
                // projection keeps its form.
                if at > 0 {
                    let lead = match (projection.first(), &projection[at]) {
                        (
                            Some(RefProj::Index(k)),
                            RefProj::ByteOffset(d),
                        ) if *k > 0
                            && projection[1..at]
                                .iter()
                                .all(|s| matches!(s, RefProj::Field(0))) => {
                            Some((*k as u64, *d))
                        }
                        _ => None,
                    };
                    if let Some((k, d)) = lead {
                        if let Ok(i) = u64::try_from(d) {
                            let width = self.elem_block_elem_size(id);
                            let folded = match width {
                                Some(1) => k.checked_add(i),
                                Some(size) => k
                                    .checked_mul(size)
                                    .and_then(|bytes| bytes.checked_add(i))
                                    .filter(|bytes| bytes % size == 0)
                                    .map(|bytes| bytes / size),
                                None => None,
                            };
                            if let Some(idx) = folded {
                                if let Ok(idx) = usize::try_from(idx) {
                                    let mut out =
                                        vec![RefProj::Index(idx)];
                                    out.extend_from_slice(
                                        &projection[at + 1..],
                                    );
                                    return Some(out);
                                }
                            }
                        }
                    }
                }
                if at > 0
                    && projection[..at].iter().all(|s| {
                        matches!(
                            s,
                            RefProj::Index(0) | RefProj::Field(0)
                        )
                    })
                {
                    if let RefProj::ByteOffset(d) = projection[at] {
                        if let Ok(i) = usize::try_from(d) {
                            // Over a block whose recorded
                            // type is a sequence, positions
                            // denominate in elements, so the
                            // displacement folds to the
                            // element index it names; over a
                            // byte-denominated block it folds
                            // to the byte slot itself.
                            let folded = match self.alloc_ty(id) {
                                Some(
                                    Ty::Array(elem, _)
                                    | Ty::Slice(elem),
                                ) => self
                                    .ty_size_full(&elem)
                                    .filter(|size| {
                                        *size > 0 && i as u64 % size == 0
                                    })
                                    .map(|size| i as u64 / size),
                                _ => None,
                            };
                            let mut out = vec![RefProj::Index(
                                folded.unwrap_or(i as u64) as usize,
                            )];
                            out.extend_from_slice(&projection[at + 1..]);
                            return Some(out);
                        }
                    }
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
                return Some(out);
            }
        }
        None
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

    /// The element size of element block `id` on the
    /// block's own evidence: the recorded element width
    /// (see [`Self::elem_block_width`]), else the element
    /// size of the recorded type (see [`Self::alloc_ty`])
    /// -- an array/slice record names its element, any
    /// other record is itself the element type a typed
    /// sequence access recorded. This is the width the
    /// `elem_block_projection` fold prices a displaced
    /// element step with, and the width a sequence access
    /// whose element size differs from it cannot compose
    /// in (see `seq_element_target`).
    pub(crate) fn elem_block_elem_size(&self, id: u64) -> Option<u64> {
        if let Some(width) = self.elem_block_width(id) {
            return Some(width);
        }
        match self.alloc_ty(id) {
            Some(Ty::Array(elem, _) | Ty::Slice(elem)) => {
                self.ty_size_full(&elem)
            }
            Some(t) => self.ty_size_full(&t),
            None => None,
        }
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
        // A foreign extent (real FFI, phase 3 increment
        // P3-4) is host memory, not a guest carve: its
        // release routes by ownership (see
        // `free_foreign_alloc`), never through the guest
        // allocator.
        if self.free_foreign_alloc(id) {
            return;
        }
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

/// Whether a recorded sequence's element type denominates
/// its elements directly in
/// [`Interpreter::elem_block_elements`]: a scalar leaf loads
/// as itself, and a tuple of such leaves loads fieldwise --
/// the composite the codec builds from the block's bytes (a
/// boxed array of tuples is the standing case); an array of
/// such an element type loads elementwise the same way. Any
/// other aggregate (a bare ADT name above all) has no codec
/// load of its own, so the sequence denomination does not
/// apply to it.
fn sequence_elem_denomination(elem: &Ty) -> bool {
    match elem {
        Ty::Bool
        | Ty::Int(_)
        | Ty::Uint(_)
        | Ty::Float(_)
        | Ty::FnPtr
        | Ty::Ref(_) => true,
        Ty::Tuple(fields) => fields.iter().all(sequence_elem_denomination),
        Ty::Array(elem, _) => sequence_elem_denomination(elem),
        _ => false,
    }
}
