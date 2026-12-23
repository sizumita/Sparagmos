//! Byte-addressable guest memory (migration phase 1, issue
//! #1162): one set of host virtual-memory reservations per
//! interpreter instance, in which a guest address is the host
//! virtual address itself — no remapping, no offsetting, no
//! tagging. This module is the substrate the byte memory model
//! is built on: frame locals have lived in its stack regions
//! since M1-3, and heap allocations live in its heap region
//! since M1-4 — the interpreter's allocation store is this
//! module's allocation table, and a heap allocation's content
//! is its bytes here (or, for the model forms that have no
//! byte image, a handle-table entry keyed by the allocation
//! id, exactly as frame locals pair slots with handles).
//!
//! Regions:
//!
//! - **Heap** — one large reservation (2 TiB of virtual space
//!   by default; pages commit on first touch under an anonymous
//!   private mapping). Guest heap allocations are carved from
//!   it by [`GuestAllocator`], a free-list allocator that
//!   implements the stable `core::alloc::Allocator` trait, so
//!   the phase-2 `__rust_alloc` shim boundary and any
//!   runtime-side collection that must live in guest memory sit
//!   on the same abstraction (`Box` / `Vec` with this allocator
//!   work through the trait).
//! - **Stack regions** — one reservation per guest thread,
//!   added with [`GuestMemory::add_stack`].
//! - **Statics / const regions** — one reservation each, carved
//!   bump-style by [`GuestMemory::alloc_static`] /
//!   [`GuestMemory::alloc_const`].
//! - **Code range** — not memory: a reserved span of canonical
//!   addresses, never mapped, from which function-pointer
//!   addresses are minted in a later increment. Classification
//!   reports it; reads and writes there are errors.
//!
//! Bookkeeping that is not bytes lives in the allocation
//! table: per live allocation (heap allocation or registered
//! extent) the table records `(size, align, default state,
//! init ranges, drop state, type tag)`. The init map replaces
//! the legacy model's `Value::Uninit` slots: a read of a byte
//! range the map does not cover answers zero for a
//! `Zero`-default allocation and is the interpreter's
//! uninitialised-read error for an `Uninit`-default one. All
//! reads and writes go through this module's init-aware paths;
//! the raw bytes under a `Zero`-default allocation's uncovered
//! ranges may be stale and are never observed.
//!
//! Accounted extent vs. committed bytes: an allocation is a
//! table entry and an address range, not committed pages, so a
//! sparse allocation of 2^40 bytes costs O(1) host memory
//! until its bytes are touched — the property the legacy
//! model's `SparseVec` / `Repeated` forms exist to fake. (On
//! Windows the heap is reserved with `MEM_RESERVE` and each
//! carve commits its exact range, so an astronomical
//! allocation can fail there where it succeeds on Unix.)

use std::alloc::{AllocError, Allocator, Layout};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ptr::NonNull;
use std::rc::Rc;

use crate::error::{InterpError, InterpResult};
use crate::ir::Ty;

/// Default heap reservation: 2 TiB of virtual address space.
pub(crate) const DEFAULT_HEAP_LEN: u64 = 1 << 41;
/// Default statics reservation.
pub(crate) const DEFAULT_STATICS_LEN: u64 = 64 << 20;
/// Default const reservation.
pub(crate) const DEFAULT_CONST_LEN: u64 = 64 << 20;
/// Base of the (never mapped) code range.
pub(crate) const CODE_BASE: u64 = 0x0000_6000_0000_0000;
/// Length of the code range.
pub(crate) const CODE_LEN: u64 = 1 << 32;

/// Which region of guest memory an address belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RegionKind {
    Heap,
    Stack,
    Statics,
    Const,
    Code,
}

/// The region an address falls in, and the live allocation
/// containing it when there is one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RegionInfo {
    pub kind: RegionKind,
    pub base: u64,
    pub len: u64,
    /// `(base, size)` of the allocation table entry containing
    /// the address, when one does.
    pub allocation: Option<(u64, u64)>,
}

/// The default state of an allocation's untouched bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DefaultState {
    /// Untouched bytes are uninitialised: reading them is an
    /// error.
    Uninit,
    /// Untouched bytes read as zero (a `__rust_alloc_zeroed`
    /// allocation, a static's BSS span).
    Zero,
}

/// How a byte span sits in its allocation's init map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InitSpan {
    /// No byte of the span is initialised.
    AllUninit,
    /// Every byte of the span is initialised.
    AllInit,
    /// Some bytes are initialised, some are not.
    Mixed,
}

/// One allocation table entry: the bookkeeping that is not
/// bytes, for one live allocation or registered extent.
#[derive(Clone, Debug)]
pub(crate) struct AllocEntry {
    /// Accounted size in bytes.
    pub size: u64,
    /// Alignment the allocation was carved with.
    pub align: u64,
    /// Default state of untouched bytes.
    pub default: DefaultState,
    /// Initialised byte ranges, as sorted, merged, half-open
    /// `(start, end)` offset pairs relative to the allocation's
    /// base address. Range sets keep sparse extents O(1): an
    /// untouched allocation has an empty set whatever its size.
    pub init: std::rc::Rc<Vec<(u64, u64)>>,
    /// Byte ranges explicitly marked uninitialised after the
    /// fact (a `Value::Uninit` store, a `MaybeUninit` write):
    /// they shadow the entry's default, so a range of a
    /// `Zero`-default allocation reads as uninitialised here
    /// even though its neighbours answer zero. Same encoding
    /// as `init`.
    pub uninit: std::rc::Rc<Vec<(u64, u64)>>,
    /// Whether the allocation's drop glue has completed (the
    /// legacy model's `glue_dropped_allocs` registry, as a bit
    /// in the table).
    pub drop_completed: bool,
    /// The recorded pointee type tag, when the allocating site
    /// named one (the legacy model's `alloc_tys` registry).
    pub tag: Option<String>,
    /// The allocation's recorded root type, when a creation
    /// point or a first typed write named one (the interpreter
    /// `alloc_tys` registry the value model kept beside the
    /// store, folded into the table by M1-4).
    pub ty: Option<Ty>,
    /// The layout a raw allocator call recorded for the block
    /// (the interpreter `alloc_layouts` registry, folded into
    /// the table by M1-4), when one was recorded; the carved
    /// extent above is the accounted size, which a recorded
    /// layout may understate (a zero-size layout still carves
    /// a byte).
    pub layout: Option<(u64, u64)>,
    /// The block is a raw element block: its positions are
    /// element-denominated (the interpreter `elem_blocks`
    /// registry, folded into the table by M1-4).
    pub elem_block: bool,
    /// The element width recorded for an element block (the
    /// interpreter `elem_block_widths` registry, folded into
    /// the table by M1-4): `None` while no width was recorded,
    /// `Some(None)` once two recordings disagreed, so no
    /// single width denominates the block.
    pub elem_width: Option<Option<u64>>,
    /// The pointee layout recorded for a box allocation (the
    /// interpreter `box_layouts` registry, folded into the
    /// table by M1-4), consumed by the box free path.
    pub box_layout: Option<(u64, u64)>,
    /// The block's content is one flat byte string (the
    /// storage a flat byte insert takes): its bytes are the
    /// whole content, read and spliced as bytes, never as an
    /// element list.
    pub flat_bytes: bool,
    /// The block lived in guest memory before a write the
    /// byte paths could not judge demoted it into the
    /// handle table: its byte-priced regions (a raw table's
    /// control bytes, read back by address through the
    /// vector loads) stay in memory even while the block is
    /// handle-held, so byte-priced writes keep landing
    /// there. A block born handle-held never sets this.
    pub demoted: bool,
}

impl AllocEntry {
    fn new(size: u64, align: u64, default: DefaultState) -> Self {
        AllocEntry {
            size,
            align,
            default,
            init: std::rc::Rc::new(Vec::new()),
            uninit: std::rc::Rc::new(Vec::new()),
            drop_completed: false,
            tag: None,
            ty: None,
            layout: None,
            elem_block: false,
            elem_width: None,
            box_layout: None,
            flat_bytes: false,
            demoted: false,
        }
    }
}

/// A snapshot of one allocation table entry, for readers that
/// must not hold the table borrowed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AllocInfo {
    pub base: u64,
    pub size: u64,
    pub align: u64,
    pub default: DefaultState,
    pub drop_completed: bool,
    pub tag: Option<String>,
    pub ty: Option<Ty>,
    pub layout: Option<(u64, u64)>,
    pub elem_block: bool,
    pub elem_width: Option<Option<u64>>,
    pub box_layout: Option<(u64, u64)>,
    pub flat_bytes: bool,
    pub demoted: bool,
}

/// Insert `(start, end)` into a sorted, merged, half-open
/// range set.
fn range_insert(ranges: &mut Vec<(u64, u64)>, start: u64, end: u64) {
    if start >= end {
        return;
    }
    // The ranges are sorted and merged, so only a contiguous
    // window can overlap or touch the inserted range: the
    // first range ending at or after `start`, extended while
    // the following ranges begin at or before the (growing)
    // merged end.
    let lo = ranges.partition_point(|&(_, re)| re < start);
    // Already covered: the only range that can contain the
    // span is the first one ending at or after `start` (a
    // range before it ends before `start`, so it cannot
    // reach `end`; a range after it starts no earlier, so
    // if this one starts too late no other contains the
    // span either). The set then does not change.
    if let Some(&(rs, re)) = ranges.get(lo) {
        if rs <= start && re >= end {
            return;
        }
    }
    let mut s = start;
    let mut e = end;
    let mut hi = lo;
    while hi < ranges.len() && ranges[hi].0 <= e {
        s = s.min(ranges[hi].0);
        e = e.max(ranges[hi].1);
        hi += 1;
    }
    ranges.splice(lo..hi, [(s, e)]);
}

/// Remove `(start, end)` from a sorted, merged, half-open
/// range set.
fn range_remove(ranges: &mut Vec<(u64, u64)>, start: u64, end: u64) {
    if start >= end {
        return;
    }
    // Only the window of ranges overlapping `(start, end)`
    // changes: the first range ending after `start`, extended
    // while ranges begin before `end`. The window's edge
    // ranges leave their non-overlapped pieces behind.
    let lo = ranges.partition_point(|&(_, re)| re <= start);
    // No overlap at all (the first range ending after
    // `start` already begins at or after `end`, and every
    // later range begins no earlier): the set does not
    // change.
    if lo >= ranges.len() || ranges[lo].0 >= end {
        return;
    }
    let mut pieces: Vec<(u64, u64)> = Vec::new();
    let mut hi = lo;
    while hi < ranges.len() && ranges[hi].0 < end {
        let (rs, re) = ranges[hi];
        if rs < start {
            pieces.push((rs, start));
        }
        if re > end {
            pieces.push((end, re));
        }
        hi += 1;
    }
    ranges.splice(lo..hi, pieces);
}

/// Whether `(start, end)` is fully covered by the range set.
fn range_covered(ranges: &[(u64, u64)], start: u64, end: u64) -> bool {
    if start >= end {
        return true;
    }
    let mut pos = start;
    let lo = ranges.partition_point(|&(_, re)| re <= start);
    for &(rs, re) in &ranges[lo..] {
        if re <= pos {
            continue;
        }
        if rs > pos {
            return false;
        }
        pos = re;
        if pos >= end {
            return true;
        }
    }
    pos >= end
}

/// Whether any range of the set overlaps `(start, end)`.
fn range_overlaps(ranges: &[(u64, u64)], start: u64, end: u64) -> bool {
    if start >= end {
        return false;
    }
    // The only range that can overlap is the first one
    // ending after `start` (earlier ranges end at or before
    // `start`; later ranges begin no earlier than it does).
    let lo = ranges.partition_point(|&(_, re)| re <= start);
    matches!(ranges.get(lo), Some(&(rs, _)) if rs < end)
}

/// The total initialised coverage of `[off, end)` inside
/// `entry`: the measure of the entry's init ranges clipped
/// to the span — plus the whole span for a `Zero`-default
/// entry, whose untouched bytes read as initialised zeros —
/// minus the uninit shadows in both cases. Computed by a
/// streaming merge over the two sorted range lists: the
/// sets are sorted and merged, so one pass with two cursors
/// measures the union exactly and builds nothing. (The
/// classification this feeds is total coverage: a span
/// whose first byte is uninitialised but whose later bytes
/// are written is Mixed, not AllUninit — see
/// [`GuestMemory::init_span`].)
/// The [`InitSpan`] classification of `[off, off + len)`
/// of `entry` (see `span_coverage`); a zero-length span
/// reads as all-uninitialised (it carries no bytes that
/// could be initialised).
fn span_class(entry: &AllocEntry, off: u64, len: u64) -> InitSpan {
    if len == 0 {
        return InitSpan::AllUninit;
    }
    let covered = span_coverage(entry, off, off + len);
    if covered == 0 {
        InitSpan::AllUninit
    } else if covered >= len {
        InitSpan::AllInit
    } else {
        InitSpan::Mixed
    }
}

fn span_coverage(entry: &AllocEntry, off: u64, end: u64) -> u64 {
    let shadows = &entry.uninit;
    if entry.default == DefaultState::Zero {
        // The whole span counts as initialised except where
        // a shadow claims it. Shadow ranges are disjoint, so
        // the clipped lengths sum to the union measure.
        let mut shadowed = 0u64;
        let lo = shadows.partition_point(|&(_, re)| re <= off);
        for &(ss, se) in &shadows[lo..] {
            if ss >= end {
                break;
            }
            shadowed += se.min(end) - ss.max(off);
        }
        return (end - off) - shadowed;
    }
    let inits = &entry.init;
    let mut covered = 0u64;
    // The shadow cursor persists across segments: a shadow
    // ending at or before a segment's start can overlap no
    // later segment either.
    let mut si = shadows.partition_point(|&(_, re)| re <= off);
    let lo = inits.partition_point(|&(_, re)| re <= off);
    for &(rs, re) in &inits[lo..] {
        if rs >= end {
            break;
        }
        let seg_end = re.min(end);
        let mut pos = rs.max(off);
        while si < shadows.len() && shadows[si].1 <= pos {
            si += 1;
        }
        let mut sj = si;
        while sj < shadows.len() && shadows[sj].0 < seg_end {
            let (ss, se) = shadows[sj];
            if ss > pos {
                covered += ss.min(seg_end) - pos;
            }
            pos = pos.max(se);
            if pos >= seg_end {
                break;
            }
            sj += 1;
        }
        if pos < seg_end {
            covered += seg_end - pos;
        }
    }
    covered
}

fn align_up(v: u64, align: u64) -> Option<u64> {
    debug_assert!(align.is_power_of_two());
    v.checked_add(align - 1).map(|x| x & !(align - 1))
}

/// The heap allocator's mutable state: the free list over the
/// heap region and the heap's slice of the allocation table.
struct HeapState {
    /// Heap region base address.
    base: u64,
    /// Free ranges as `(start offset -> end offset)`, offsets
    /// from `base`, sorted and coalesced.
    free: BTreeMap<u64, u64>,
    /// Live heap allocations, keyed by base address.
    table: BTreeMap<u64, AllocEntry>,
}

/// First-fit carve of `(size, align)` out of the free list;
/// returns the offset from the heap base.
fn free_carve(free: &mut BTreeMap<u64, u64>, size: u64, align: u64) -> Option<u64> {
    let mut chosen: Option<(u64, u64, u64)> = None;
    for (&start, &end) in free.iter() {
        if let Some(cand) = align_up(start, align) {
            if cand.checked_add(size).is_some_and(|e| e <= end) {
                chosen = Some((start, end, cand));
                break;
            }
        }
    }
    let (start, end, cand) = chosen?;
    free.remove(&start);
    if cand > start {
        free.insert(start, cand);
    }
    let tail = cand + size;
    if tail < end {
        free.insert(tail, end);
    }
    Some(cand)
}

/// Return `(start, end)` (offsets) to the free list,
/// coalescing with adjacent free ranges.
fn free_release(free: &mut BTreeMap<u64, u64>, start: u64, end: u64) {
    if start >= end {
        return;
    }
    let mut s = start;
    let mut e = end;
    if let Some((&ps, &pe)) = free.range(..=start).next_back() {
        if pe == start {
            s = ps;
            free.remove(&ps);
        }
    }
    if let Some((&ns, &ne)) = free.range(end..).next() {
        if ns == end {
            e = ne;
            free.remove(&ns);
        }
    }
    free.insert(s, e);
}

/// The guest heap allocator: a free-list allocator over one
/// [`GuestMemory`] heap region, implementing the stable
/// `core::alloc::Allocator` trait. Cloning a handle shares the
/// same heap. Handles must not be used after the owning
/// `GuestMemory` is dropped (its regions are unmapped then).
#[derive(Clone)]
pub(crate) struct GuestAllocator {
    heap: Rc<RefCell<HeapState>>,
}

impl GuestAllocator {
    /// The dangling address a zero-sized allocation returns:
    /// the alignment value itself, the convention the legacy
    /// model uses for allocation-less dangling pointers. It is
    /// never dereferenced and never recorded in the table.
    fn zst_dangling(align: usize) -> NonNull<u8> {
        // SAFETY: the address is the alignment value (>= 1),
        // hence non-null; it is never dereferenced, per the
        // zero-sized allocation contract.
        unsafe { NonNull::new_unchecked(align as *mut u8) }
    }
}

// SAFETY (the Allocator contract): `allocate` returns either
// an error or a non-null, `layout`-aligned block of
// `layout.size()` bytes carved exclusively from the heap
// region, recorded in the allocation table; the block stays
// valid and unaliased until `deallocate` (or a grow/shrink)
// with the same layout. `deallocate` returns the exact range
// to the free list. Alignments above the page granularity
// are satisfied by rounding the carve offset within a free
// range (the region base is page-aligned).
unsafe impl Allocator for GuestAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let size = layout.size() as u64;
        let align = layout.align() as u64;
        if size == 0 {
            return Ok(NonNull::slice_from_raw_parts(
                Self::zst_dangling(layout.align()),
                0,
            ));
        }
        let mut st = self.heap.borrow_mut();
        let off = free_carve(&mut st.free, size, align).ok_or(AllocError)?;
        let addr = st.base + off;
        // On Windows the heap is only reserved: commit the
        // carved range. On Unix this is a no-op (the anonymous
        // mapping commits on touch).
        if platform::commit(addr as *mut u8, size as usize).is_err() {
            free_release(&mut st.free, off, off + size);
            return Err(AllocError);
        }
        st.table
            .insert(addr, AllocEntry::new(size, align, DefaultState::Uninit));
        let ptr = NonNull::new(addr as *mut u8).ok_or(AllocError)?;
        Ok(NonNull::slice_from_raw_parts(ptr, layout.size()))
    }

    fn allocate_zeroed(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let block = self.allocate(layout)?;
        if layout.size() > 0 {
            // The zeroed reading is represented, not written:
            // the entry's default state answers zero for every
            // byte the init map does not cover, so a sparse
            // zeroed allocation commits no pages.
            let addr = block.as_ptr() as *mut u8 as u64;
            let mut st = self.heap.borrow_mut();
            if let Some(entry) = st.table.get_mut(&addr) {
                entry.default = DefaultState::Zero;
            }
        }
        Ok(block)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        let size = layout.size() as u64;
        if size == 0 {
            return;
        }
        let addr = ptr.as_ptr() as u64;
        let mut st = self.heap.borrow_mut();
        // Rust's dealloc contract passes the original size
        // and alignment, so no size header is needed; an
        // address the table does not hold is a contract
        // violation by the caller, and the range is left
        // alone.
        if st.table.remove(&addr).is_some() {
            let off = addr - st.base;
            free_release(&mut st.free, off, off + size);
            platform::decommit(addr as *mut u8, size as usize);
        }
    }

    // Grow by allocate-copy-deallocate, but the copy moves
    // only the old allocation's initialised ranges (and the
    // new entry inherits the old default state), so growing a
    // sparse allocation never materialises its untouched
    // extent the way the trait's default byte copy would.
    unsafe fn grow(
        &self,
        ptr: NonNull<u8>,
        old_layout: Layout,
        new_layout: Layout,
    ) -> Result<NonNull<[u8]>, AllocError> {
        debug_assert!(new_layout.size() >= old_layout.size());
        let new_block = self.allocate(new_layout)?;
        if old_layout.size() == 0 {
            return Ok(new_block);
        }
        let old_addr = ptr.as_ptr() as u64;
        let new_addr = new_block.as_ptr() as *mut u8 as u64;
        let init_ranges: std::rc::Rc<Vec<(u64, u64)>> = {
            let mut st = self.heap.borrow_mut();
            let (ranges, default, shadows) = match st.table.get(&old_addr) {
                Some(entry) => (entry.init.clone(), entry.default, entry.uninit.clone()),
                None => (
                    std::rc::Rc::new(Vec::new()),
                    DefaultState::Uninit,
                    std::rc::Rc::new(Vec::new()),
                ),
            };
            if let Some(entry) = st.table.get_mut(&new_addr) {
                entry.default = default;
                for &(s, e) in ranges.iter() {
                    let end = e.min(new_layout.size() as u64);
                    if s < end {
                        range_insert(std::rc::Rc::make_mut(&mut entry.init), s, end);
                    }
                }
                for &(s, e) in shadows.iter() {
                    let end = e.min(new_layout.size() as u64);
                    if s < end {
                        range_insert(std::rc::Rc::make_mut(&mut entry.uninit), s, end);
                    }
                }
            }
            ranges
        };
        for (s, e) in init_ranges.iter().copied() {
            let end = e.min(new_layout.size() as u64);
            if s < end {
                // SAFETY: both ranges are live allocations of
                // at least `end` bytes, the source range is
                // initialised (its bytes are real), and the
                // two allocations do not overlap.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        (old_addr + s) as *const u8,
                        (new_addr + s) as *mut u8,
                        (end - s) as usize,
                    );
                }
            }
        }
        // SAFETY: `ptr` is the live old allocation of
        // `old_layout` the caller handed over for growing.
        unsafe {
            self.deallocate(ptr, old_layout);
        }
        Ok(new_block)
    }

    // Shrink in place: the address (and so the alignment) is
    // unchanged, the entry's size and init map are clipped,
    // and the tail range returns to the free list.
    unsafe fn shrink(
        &self,
        ptr: NonNull<u8>,
        old_layout: Layout,
        new_layout: Layout,
    ) -> Result<NonNull<[u8]>, AllocError> {
        debug_assert!(new_layout.size() <= old_layout.size());
        let addr = ptr.as_ptr() as u64;
        let new_size = new_layout.size() as u64;
        if new_size == 0 {
            // SAFETY: `ptr` is the live old allocation of
            // `old_layout` the caller handed over for
            // shrinking.
            unsafe {
                self.deallocate(ptr, old_layout);
            }
            return Ok(NonNull::slice_from_raw_parts(
                Self::zst_dangling(new_layout.align()),
                0,
            ));
        }
        let mut st = self.heap.borrow_mut();
        let old_size = match st.table.get_mut(&addr) {
            Some(entry) => {
                let old = entry.size;
                entry.size = new_size;
                entry.init = std::rc::Rc::new(
                    entry
                        .init
                        .iter()
                        .filter(|&&(s, _)| s < new_size)
                        .map(|&(s, e)| (s, e.min(new_size)))
                        .collect(),
                );
                entry.uninit = std::rc::Rc::new(
                    entry
                        .uninit
                        .iter()
                        .filter(|&&(s, _)| s < new_size)
                        .map(|&(s, e)| (s, e.min(new_size)))
                        .collect(),
                );
                old
            }
            None => return Err(AllocError),
        };
        if new_size < old_size {
            let off = addr - st.base;
            free_release(&mut st.free, off + new_size, off + old_size);
            platform::decommit((addr + new_size) as *mut u8, (old_size - new_size) as usize);
        }
        let ptr = NonNull::new(addr as *mut u8).ok_or(AllocError)?;
        Ok(NonNull::slice_from_raw_parts(ptr, new_layout.size()))
    }
}

/// The alignment every region base carries, so a carve
/// offset aligned to `a` is an absolutely aligned address
/// for every `a` up to this bound (guest alignments above
/// it are honoured relative to the region base).
const REGION_BASE_ALIGN: u64 = 1 << 16;

/// One mapped region of guest memory.
struct Region {
    kind: RegionKind,
    base: u64,
    len: u64,
    /// The `(addr, len)` pair that releases the reservation
    /// (differs from `(base, len)` where the aligned window
    /// sits inside a larger allocation, on Windows).
    release_base: u64,
    release_len: u64,
}

/// One interpreter instance's guest memory: the region
/// reservations, the heap allocator, and the allocation table
/// for the non-heap extents (stack / statics / const carves).




/// A snapshot of the heap allocator's state, taken by
/// [`GuestMemory::snapshot_heap`] and consumed by
/// [`GuestMemory::restore_heap`].
#[derive(Clone)]
pub(crate) struct HeapSnapshot {
    free: BTreeMap<u64, u64>,
    table: BTreeMap<u64, AllocEntry>,
    bytes: Vec<(u64, Vec<u8>)>,
}

pub(crate) struct GuestMemory {
    /// Mapped regions (heap, stacks, statics, const), in
    /// creation order.
    regions: Vec<Region>,
    /// The heap allocator's state (shared with every
    /// [`GuestAllocator`] handle handed out).
    heap: Rc<RefCell<HeapState>>,
    /// Allocation table for non-heap extents, keyed by base
    /// address.
    extents: BTreeMap<u64, AllocEntry>,
    /// Hint for the next entry lookup: the `(base, in
    /// extents)` of the entry the previous lookup resolved.
    /// Purely an optimisation of `find_entry` /
    /// `find_extent_ref`: the candidate entry is always
    /// fetched fresh from its table and must contain the
    /// whole requested range, so a stale hint (the entry
    /// was removed, or a different entry now sits at the
    /// base) simply falls back to the full scan and can
    /// never return an entry the scan would not.
    entry_hint: Cell<Option<(u64, bool)>>,
    /// Bump cursor (offset) into the statics region.
    statics_cursor: u64,
    /// Bump cursor (offset) into the const region.
    const_cursor: u64,
    /// Statics region `(base, len)`.
    statics: (u64, u64),
    /// Const region `(base, len)`.
    consts: (u64, u64),
}

impl GuestMemory {
    /// Reserve guest memory with the default region sizes.
    pub(crate) fn new() -> InterpResult<Self> {
        Self::with_sizes(DEFAULT_HEAP_LEN, DEFAULT_STATICS_LEN, DEFAULT_CONST_LEN)
    }

    /// Reserve guest memory with explicit region sizes (the
    /// statics and const regions are committed whole; the
    /// heap commits on touch).
    pub(crate) fn with_sizes(heap_len: u64, statics_len: u64, const_len: u64) -> InterpResult<Self> {
        let align = REGION_BASE_ALIGN as usize;
        let (heap_base, heap_rel, heap_rel_len) =
            platform::reserve_aligned(heap_len as usize, align, false).map_err(mem_err)?;
        let (statics_base, statics_rel, statics_rel_len) =
            match platform::reserve_aligned(statics_len as usize, align, true) {
                Ok(t) => t,
                Err(e) => {
                    platform::release(heap_rel as *mut u8, heap_rel_len as usize);
                    return Err(mem_err(e));
                }
            };
        let (const_base, const_rel, const_rel_len) =
            match platform::reserve_aligned(const_len as usize, align, true) {
                Ok(t) => t,
                Err(e) => {
                    platform::release(heap_rel as *mut u8, heap_rel_len as usize);
                    platform::release(statics_rel as *mut u8, statics_rel_len as usize);
                    return Err(mem_err(e));
                }
            };
        let mut free = BTreeMap::new();
        if heap_len > 0 {
            free.insert(0, heap_len);
        }
        Ok(GuestMemory {
            regions: vec![
                Region {
                    kind: RegionKind::Heap,
                    base: heap_base,
                    len: heap_len,
                    release_base: heap_rel,
                    release_len: heap_rel_len,
                },
                Region {
                    kind: RegionKind::Statics,
                    base: statics_base,
                    len: statics_len,
                    release_base: statics_rel,
                    release_len: statics_rel_len,
                },
                Region {
                    kind: RegionKind::Const,
                    base: const_base,
                    len: const_len,
                    release_base: const_rel,
                    release_len: const_rel_len,
                },
            ],
            heap: Rc::new(RefCell::new(HeapState {
                base: heap_base,
                free,
                table: BTreeMap::new(),
            })),
            extents: BTreeMap::new(),
            entry_hint: Cell::new(None),
            statics_cursor: 0,
            const_cursor: 0,
            statics: (statics_base, statics_len),
            consts: (const_base, const_len),
        })
    }

    /// The heap allocator handle. The module's own allocation
    /// entry points below go through this same trait interface.
    pub(crate) fn allocator(&self) -> GuestAllocator {
        GuestAllocator {
            heap: Rc::clone(&self.heap),
        }
    }

    fn layout(size: u64, align: u64) -> Option<Layout> {
        Layout::from_size_align(size as usize, align as usize).ok()
    }

    /// Allocate `(size, align)` from the guest heap through
    /// the [`Allocator`] interface; `None` when the region
    /// cannot satisfy the request (the allocation-error path's
    /// signal, as the legacy shim's null pointer is).
    pub(crate) fn alloc(&self, size: u64, align: u64) -> Option<u64> {
        let layout = Self::layout(size, align)?;
        let block = self.allocator().allocate(layout).ok()?;
        Some(block.as_ptr() as *mut u8 as u64)
    }

    /// Allocate zeroed memory (the `__rust_alloc_zeroed`
    /// shape): untouched bytes read as zero without being
    /// written.
    pub(crate) fn alloc_zeroed(&self, size: u64, align: u64) -> Option<u64> {
        let layout = Self::layout(size, align)?;
        let block = self.allocator().allocate_zeroed(layout).ok()?;
        Some(block.as_ptr() as *mut u8 as u64)
    }

    /// Allocate through the trait interface, then record the
    /// bookkeeping the trait cannot express: the default state
    /// and the pointee type tag.
    pub(crate) fn alloc_typed(
        &self,
        size: u64,
        align: u64,
        default: DefaultState,
        tag: Option<String>,
    ) -> Option<u64> {
        let addr = self.alloc(size, align)?;
        let mut st = self.heap.borrow_mut();
        if let Some(entry) = st.table.get_mut(&addr) {
            entry.default = default;
            entry.tag = tag;
        }
        Some(addr)
    }

    /// Free a heap allocation, given the exact `(size, align)`
    /// it was allocated with (Rust's dealloc contract).
    pub(crate) fn dealloc(&self, addr: u64, size: u64, align: u64) {
        if let Some(layout) = Self::layout(size, align) {
            if let Some(ptr) = NonNull::new(addr as *mut u8) {
                // SAFETY: the caller passes the (size, align)
                // the allocation at `addr` was created with,
                // per the dealloc contract this entry point
                // mirrors.
                unsafe {
                    self.allocator().deallocate(ptr, layout);
                }
            }
        }
    }

    /// Reallocate through the trait's grow/shrink: the address
    /// changes exactly when the trait implementation moves
    /// the block.
    pub(crate) fn realloc(&self, addr: u64, old_size: u64, align: u64, new_size: u64) -> Option<u64> {
        let old_layout = Self::layout(old_size, align)?;
        let new_layout = Self::layout(new_size, align)?;
        let ptr = NonNull::new(addr as *mut u8)?;
        let alloc = self.allocator();
        // SAFETY: `addr` is a live allocation of `old_layout`
        // (or the zero-sized dangling value), per the realloc
        // contract the caller mirrors from `__rust_realloc`.
        let block = unsafe {
            if new_size >= old_size {
                alloc.grow(ptr, old_layout, new_layout)
            } else {
                alloc.shrink(ptr, old_layout, new_layout)
            }
        }
        .ok()?;
        Some(block.as_ptr() as *mut u8 as u64)
    }

    /// Carve `(size, align)` from the statics region; the
    /// extent is registered with a `Zero` default (BSS).
    pub(crate) fn alloc_static(&mut self, size: u64, align: u64) -> Option<u64> {
        let (base, len) = self.statics;
        let addr = Self::bump(&mut self.statics_cursor, base, len, size, align)?;
        self.extents
            .insert(addr, AllocEntry::new(size, align.max(1), DefaultState::Zero));
        Some(addr)
    }

    /// Carve `(size, align)` from the const region; the extent
    /// is registered with a `Zero` default.
    pub(crate) fn alloc_const(&mut self, size: u64, align: u64) -> Option<u64> {
        let (base, len) = self.consts;
        let addr = Self::bump(&mut self.const_cursor, base, len, size, align)?;
        self.extents
            .insert(addr, AllocEntry::new(size, align.max(1), DefaultState::Zero));
        Some(addr)
    }

    fn bump(cursor: &mut u64, base: u64, len: u64, size: u64, align: u64) -> Option<u64> {
        let align = align.max(1);
        let off = align_up(*cursor, align)?;
        let end = off.checked_add(size)?;
        if end > len {
            return None;
        }
        *cursor = end;
        Some(base + off)
    }

    /// Reserve a new stack region of `len` bytes and return
    /// its base address.
    pub(crate) fn add_stack(&mut self, len: u64) -> Option<u64> {
        let ptr = platform::reserve(len as usize, true).ok()?;
        let base = ptr as u64;
        self.regions.push(Region {
            kind: RegionKind::Stack,
            base,
            len,
            release_base: base,
            release_len: len,
        });
        Some(base)
    }

    /// Release the stack region starting at `base`, dropping
    /// any extents registered inside it.
    pub(crate) fn remove_stack(&mut self, base: u64) -> bool {
        let Some(pos) = self
            .regions
            .iter()
            .position(|r| r.kind == RegionKind::Stack && r.base == base)
        else {
            return false;
        };
        let region = self.regions.remove(pos);
        self.extents
            .retain(|&addr, _| addr < region.base || addr >= region.base + region.len);
        platform::release(region.release_base as *mut u8, region.release_len as usize);
        true
    }

    /// Register an extent of an existing region (a stack frame
    /// extent, in later increments) in the allocation table,
    /// so its bytes carry an init map. Returns false when the
    /// extent is not inside one region or overlaps an existing
    /// entry.
    pub(crate) fn register_extent(
        &mut self,
        addr: u64,
        size: u64,
        align: u64,
        default: DefaultState,
        tag: Option<String>,
    ) -> bool {
        let inside = self
            .regions
            .iter()
            .any(|r| addr >= r.base && addr + size <= r.base + r.len);
        if !inside || self.any_entry_overlaps(addr, size) {
            return false;
        }
        let mut entry = AllocEntry::new(size, align.max(1), default);
        entry.tag = tag;
        self.extents.insert(addr, entry);
        true
    }

    /// The base address of the region of the given kind (the
    /// first one, for stacks).
    pub(crate) fn region_base(&self, kind: RegionKind) -> Option<u64> {
        match kind {
            RegionKind::Code => Some(CODE_BASE),
            _ => self.regions.iter().find(|r| r.kind == kind).map(|r| r.base),
        }
    }

    /// Which region an address belongs to, and the live
    /// allocation containing it when there is one.
    pub(crate) fn classify(&self, addr: u64) -> Option<RegionInfo> {
        if (CODE_BASE..CODE_BASE + CODE_LEN).contains(&addr) {
            return Some(RegionInfo {
                kind: RegionKind::Code,
                base: CODE_BASE,
                len: CODE_LEN,
                allocation: None,
            });
        }
        let region = self
            .regions
            .iter()
            .find(|r| addr >= r.base && addr < r.base + r.len)?;
        let allocation = self.find_entry(addr, 1).map(|(base, entry)| (base, entry.size));
        Some(RegionInfo {
            kind: region.kind,
            base: region.base,
            len: region.len,
            allocation,
        })
    }

    /// The allocation table entry containing `addr`, as a
    /// snapshot.
    pub(crate) fn allocation_info(&self, addr: u64) -> Option<AllocInfo> {
        let (base, entry) = self.find_entry(addr, 1)?;
        Some(AllocInfo {
            base,
            size: entry.size,
            align: entry.align,
            default: entry.default,
            drop_completed: entry.drop_completed,
            tag: entry.tag.clone(),
            ty: entry.ty.clone(),
            layout: entry.layout,
            elem_block: entry.elem_block,
            elem_width: entry.elem_width,
            box_layout: entry.box_layout,
            flat_bytes: entry.flat_bytes,
            demoted: entry.demoted,
        })
    }

    /// The total accounted extent of live heap allocations.
    pub(crate) fn accounted_extent(&self) -> u64 {
        self.heap.borrow().table.values().map(|e| e.size).sum()
    }

    /// Record that the allocation at `addr`'s drop glue has
    /// completed.
    pub(crate) fn mark_drop_completed(&mut self, addr: u64) {
        if let Some(entry) = self.extents.get_mut(&addr) {
            entry.drop_completed = true;
            return;
        }
        let mut st = self.heap.borrow_mut();
        if let Some(entry) = st.table.get_mut(&addr) {
            entry.drop_completed = true;
        }
    }

    /// Whether the allocation containing `addr` has completed
    /// its drop glue.
    pub(crate) fn drop_completed(&self, addr: u64) -> bool {
        self.find_entry(addr, 1)
            .map(|(_, e)| e.drop_completed)
            .unwrap_or(false)
    }

    /// Record the root type of the allocation at base `addr`
    /// (see [`AllocEntry::ty`]).
    pub(crate) fn set_entry_ty(&mut self, addr: u64, ty: Option<Ty>) {
        self.with_entry_mut(addr, |entry| entry.ty = ty);
    }

    /// Record the raw layout of the allocation at base `addr`
    /// (see [`AllocEntry::layout`]).
    pub(crate) fn set_entry_layout(&mut self, addr: u64, layout: Option<(u64, u64)>) {
        self.with_entry_mut(addr, |entry| entry.layout = layout);
    }

    /// Mark the allocation at base `addr` a raw element block
    /// (see [`AllocEntry::elem_block`]).
    pub(crate) fn set_entry_elem_block(&mut self, addr: u64, elem_block: bool) {
        self.with_entry_mut(addr, |entry| entry.elem_block = elem_block);
    }

    /// Record an element width for the element block at base
    /// `addr`: the first recording stands; a disagreeing
    /// second one marks the width ambiguous (see
    /// [`AllocEntry::elem_width`]).
    pub(crate) fn record_entry_elem_width(&mut self, addr: u64, width: u64) {
        self.with_entry_mut(addr, |entry| {
            match entry.elem_width {
                None => entry.elem_width = Some(Some(width)),
                Some(Some(w)) if w != width => entry.elem_width = Some(None),
                _ => {}
            }
        });
    }

    /// Record the pointee layout of the box allocation at
    /// base `addr` (see [`AllocEntry::box_layout`]).
    pub(crate) fn set_entry_box_layout(&mut self, addr: u64, layout: Option<(u64, u64)>) {
        self.with_entry_mut(addr, |entry| entry.box_layout = layout);
    }

    /// Take the recorded box layout of the allocation at base
    /// `addr`, clearing the record.
    pub(crate) fn take_entry_box_layout(&mut self, addr: u64) -> Option<(u64, u64)> {
        let mut taken = None;
        self.with_entry_mut(addr, |entry| taken = entry.box_layout.take());
        taken
    }

    /// Mark the allocation at base `addr` a flat byte block
    /// (see [`AllocEntry::flat_bytes`]).
    pub(crate) fn set_entry_flat_bytes(&mut self, addr: u64, flat_bytes: bool) {
        self.with_entry_mut(addr, |entry| entry.flat_bytes = flat_bytes);
    }

    /// Record that the block at `addr` was demoted from
    /// guest memory into the handle table (see
    /// [`AllocEntry::demoted`]).
    pub(crate) fn set_entry_demoted(&mut self, addr: u64, demoted: bool) {
        self.with_entry_mut(addr, |entry| entry.demoted = demoted);
    }

    /// Move the heap allocation at `base` to a fresh carve
    /// of `new_size` at `new_align`, returning the new base:
    /// the allocation's table entry — records, default
    /// state, init map (clipped to the new size) — and its
    /// initialised, unshadowed bytes move with it, as a
    /// realloc's contents move. A same-size request keeps
    /// the carve only when it already satisfies the
    /// requested alignment: an under-aligned carve moves
    /// even at the same size, so the returned base always
    /// honours `new_align`. `None` when the substrate cannot satisfy
    /// the new carve, or `base` names no heap allocation.
    pub(crate) fn grow_entry(
        &mut self,
        base: u64,
        new_size: u64,
        new_align: u64,
    ) -> Option<u64> {
        let old = self.heap.borrow().table.get(&base).cloned()?;
        let new_align = new_align.max(1);
        if new_size == old.size && base % new_align == 0 {
            return Some(base);
        }
        let new_base = self.alloc(new_size, new_align)?;
        // Copy the old entry's observable bytes into the new
        // carve (the fresh entry there validates the spans).
        for &(start, end) in old.init.iter() {
            let len = end - start;
            let Ok(image) = self.read_bytes_maybe(base + start, len) else {
                continue;
            };
            let mut i = 0usize;
            while i < image.len() {
                if image[i].is_none() {
                    i += 1;
                    continue;
                }
                let run_start = i;
                let mut run: Vec<u8> = Vec::new();
                while i < image.len() {
                    match image[i] {
                        Some(b) => {
                            run.push(b);
                            i += 1;
                        }
                        None => break,
                    }
                }
                let run_addr = start + run_start as u64;
                let keep = (new_size - run_addr.min(new_size)) as usize;
                let run = &run[..run.len().min(keep)];
                if !run.is_empty() {
                    let _ = self.write_bytes(new_base + run_addr, run);
                }
            }
        }
        let mut moved = old.clone();
        moved.size = new_size;
        moved.align = new_align;
        if new_size < old.size {
            // A shrink clips the init map to the new extent:
            // ranges past it name bytes the allocation no
            // longer has.
            let clip = |ranges: &mut Vec<(u64, u64)>| {
                for r in ranges.iter_mut() {
                    r.1 = r.1.min(new_size);
                }
                ranges.retain(|&(start, end)| start < end);
            };
            clip(std::rc::Rc::make_mut(&mut moved.init));
            clip(std::rc::Rc::make_mut(&mut moved.uninit));
        }
        self.heap.borrow_mut().table.insert(new_base, moved);
        self.entry_hint.set(None);
        self.dealloc(base, old.size, old.align);
        Some(new_base)
    }

    /// Snapshot the heap allocator's whole state — free list,
    /// allocation table, and the bytes under every entry's
    /// initialised, unshadowed ranges — for the pre-exec fork
    /// copy (see [`Self::restore_heap`]). Bytes outside those
    /// ranges are unobservable (they answer from the table
    /// alone: zero for a `Zero` default, the uninitialised
    /// error otherwise), so they are not copied.
    pub(crate) fn snapshot_heap(&self) -> HeapSnapshot {
        let st = self.heap.borrow();
        let mut bytes: Vec<(u64, Vec<u8>)> = Vec::new();
        for (&base, entry) in st.table.iter() {
            for &(start, end) in entry.init.iter() {
                let len = (end - start) as usize;
                let Ok(image) = self.read_bytes_maybe(base + start, len as u64) else {
                    continue;
                };
                let mut i = 0usize;
                while i < image.len() {
                    if image[i].is_none() {
                        i += 1;
                        continue;
                    }
                    let run_start = i;
                    let mut run: Vec<u8> = Vec::new();
                    while i < image.len() {
                        match image[i] {
                            Some(b) => {
                                run.push(b);
                                i += 1;
                            }
                            None => break,
                        }
                    }
                    bytes.push((base + start + run_start as u64, run));
                }
            }
        }
        HeapSnapshot {
            free: st.free.clone(),
            table: st.table.clone(),
            bytes,
        }
    }

    /// Restore a heap snapshot taken by
    /// [`Self::snapshot_heap`]: allocations created since the
    /// snapshot vanish, ones freed since return, and every
    /// copied byte reads as it did. The snapshot's byte runs
    /// never overlap an uninit shadow (shadowed bytes were
    /// not copied), so writing them back cannot clear one.
    pub(crate) fn restore_heap(&mut self, snapshot: HeapSnapshot) {
        {
            let mut st = self.heap.borrow_mut();
            st.free = snapshot.free;
            st.table = snapshot.table;
        }
        self.entry_hint.set(None);
        for (addr, run) in &snapshot.bytes {
            let _ = self.write_bytes(*addr, run);
        }
    }

    /// Find the entry (heap table or extents) whose range
    /// fully contains `[addr, addr + len)`; returns the
    /// entry's base and a clone of the entry.
    fn find_entry(&self, addr: u64, len: u64) -> Option<(u64, AllocEntry)> {
        if let Some((base, in_extents)) = self.entry_hint.get() {
            if addr >= base {
                let hit = if in_extents {
                    self.extents.get(&base).and_then(|entry| {
                        entry_contains(base, entry.size, addr, len)
                            .then(|| (base, entry.clone()))
                    })
                } else {
                    self.heap.borrow().table.get(&base).and_then(|entry| {
                        entry_contains(base, entry.size, addr, len)
                            .then(|| (base, entry.clone()))
                    })
                };
                if hit.is_some() {
                    return hit;
                }
            }
        }
        let heap = self.heap.borrow();
        if let Some(hit) = find_in(&heap.table, addr, len) {
            self.entry_hint.set(Some((hit.0, false)));
            return Some(hit);
        }
        let hit = find_in(&self.extents, addr, len);
        if let Some(hit) = &hit {
            self.entry_hint.set(Some((hit.0, true)));
        }
        hit
    }

    /// [`GuestMemory::find_entry`] without the entry clone,
    /// for the read paths: only the extents table can lend
    /// a reference (the heap table sits behind a
    /// `RefCell`). A miss here is not a miss overall — the
    /// caller falls back to `find_entry`.
    fn find_extent_ref(&self, addr: u64, len: u64) -> Option<(u64, &AllocEntry)> {
        if let Some((base, true)) = self.entry_hint.get() {
            if addr >= base {
                if let Some(entry) = self.extents.get(&base) {
                    if entry_contains(base, entry.size, addr, len) {
                        return Some((base, entry));
                    }
                }
            }
        }
        let hit = find_in_ref(&self.extents, addr, len);
        if let Some(hit) = &hit {
            self.entry_hint.set(Some((hit.0, true)));
        }
        hit
    }

    /// Whether any table entry overlaps `[addr, addr + size)`.
    fn any_entry_overlaps(&self, addr: u64, size: u64) -> bool {
        let overlaps = |map: &BTreeMap<u64, AllocEntry>| {
            map.iter()
                .any(|(&b, e)| addr < b + e.size && b < addr + size)
        };
        overlaps(&self.heap.borrow().table) || overlaps(&self.extents)
    }

    fn entry_range(&self, addr: u64, len: u64) -> InterpResult<(u64, AllocEntry)> {
        self.find_entry(addr, len).ok_or_else(|| {
            InterpError::type_mismatch(
                "guest memory access",
                "an address inside a live allocation",
                format!("{addr:#x} (+{len} bytes)"),
            )
        })
    }

    /// Read `buf.len()` bytes at `addr`, honouring the owning
    /// allocation's init map: covered bytes come from the
    /// mapping, uncovered bytes answer zero for a `Zero`
    /// default and are the uninitialised-read error for an
    /// `Uninit` default.
    pub(crate) fn read_bytes(&self, addr: u64, buf: &mut [u8]) -> InterpResult<()> {
        let len = buf.len() as u64;
        if len == 0 {
            return Ok(());
        }
        if let Some((base, entry)) = self.find_extent_ref(addr, len) {
            return self.read_from_entry(base, entry, addr, buf);
        }
        let (base, entry) = self.entry_range(addr, len)?;
        self.read_from_entry(base, &entry, addr, buf)
    }

    /// The init-map state of `[addr, addr + buf.len())`
    /// (the classification [`Self::init_span`] reports),
    /// reading the span's bytes into `buf` in the same
    /// single table lookup when the span is fully
    /// initialised — the bytes are then exactly what
    /// [`Self::read_bytes`] would produce. `Ok(None)` when
    /// no live allocation contains the span.
    pub(crate) fn read_span(
        &self,
        addr: u64,
        buf: &mut [u8],
    ) -> InterpResult<Option<InitSpan>> {
        if let Some((base, entry)) = self.find_extent_ref(addr, buf.len() as u64) {
            return self.read_span_in(base, entry, addr, buf).map(Some);
        }
        let Some((base, entry)) = self.find_entry(addr, buf.len() as u64) else {
            return Ok(None);
        };
        self.read_span_in(base, &entry, addr, buf).map(Some)
    }

    /// [`GuestMemory::read_span`] over an entry already
    /// found.
    fn read_span_in(
        &self,
        base: u64,
        entry: &AllocEntry,
        addr: u64,
        buf: &mut [u8],
    ) -> InterpResult<InitSpan> {
        let len = buf.len() as u64;
        if len == 0 {
            return Ok(InitSpan::AllUninit);
        }
        let off = addr - base;
        let covered = span_coverage(entry, off, off + len);
        let span = if covered == 0 {
            InitSpan::AllUninit
        } else if covered >= len {
            InitSpan::AllInit
        } else {
            InitSpan::Mixed
        };
        if span == InitSpan::AllInit {
            // Every byte of the span is initialised and
            // unshadowed (the coverage count just proved
            // it), so the span's image is the mapping's
            // bytes verbatim: one copy, where
            // `read_from_entry` would walk the init ranges
            // segment by segment to assemble the same
            // bytes.
            // SAFETY: [addr, addr + len) is inside the
            // owning allocation's mapping and fully
            // initialised, so its bytes are real.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    addr as *const u8,
                    buf.as_mut_ptr(),
                    buf.len(),
                );
            }
        }
        Ok(span)
    }

    /// [`Self::read_bytes`] over an entry already found:
    /// `base` is the entry's base address and `addr` the
    /// read's start inside it.
    fn read_from_entry(
        &self,
        base: u64,
        entry: &AllocEntry,
        addr: u64,
        buf: &mut [u8],
    ) -> InterpResult<()> {
        let len = buf.len() as u64;
        let off = addr - base;
        let end = off + len;
        let mut pos = off;
        let init_lo = entry.init.partition_point(|&(_, re)| re <= off);
        let uninit_lo = entry.uninit.partition_point(|&(_, re)| re <= off);
        let mut ranges = entry.init[init_lo..].iter().peekable();
        let mut shadows = entry.uninit[uninit_lo..].iter().peekable();
        while pos < end {
            // Skip ranges that end at or before pos.
            while let Some(&&(_, re)) = ranges.peek() {
                if re <= pos {
                    ranges.next();
                } else {
                    break;
                }
            }
            while let Some(&&(_, re)) = shadows.peek() {
                if re <= pos {
                    shadows.next();
                } else {
                    break;
                }
            }
            if let Some(&&(rs, re)) = ranges.peek() {
                if rs <= pos {
                    let take = re.min(end) - pos;
                    // SAFETY: [base + pos, base + pos + take)
                    // is inside the owning allocation's
                    // mapping and the range is initialised, so
                    // its bytes are real.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            (base + pos) as *const u8,
                            buf.as_mut_ptr().add((pos - off) as usize),
                            take as usize,
                        );
                    }
                    pos += take;
                    continue;
                }
            }
            // A gap: readable as zero only under a Zero
            // default and outside every shadow range, and
            // only up to the next init or shadow range.
            let shadowed = matches!(shadows.peek(), Some(&&(ss, _)) if ss <= pos);
            if entry.default == DefaultState::Zero && !shadowed {
                let next_init = ranges.peek().map(|&&(rs, _)| rs).unwrap_or(end);
                let next_shadow = shadows.peek().map(|&&(ss, _)| ss).unwrap_or(end);
                let gap_end = next_init.min(next_shadow).min(end);
                buf[(pos - off) as usize..(gap_end - off) as usize].fill(0);
                pos = gap_end;
            } else {
                return Err(InterpError::UninitializedRead {
                    func: "guest memory".to_string(),
                    place: format!("{:#x}", base + pos),
                });
            }
        }
        Ok(())
    }

    /// Read `len` bytes at `addr` as per-byte initialisation:
    /// `Some` for an initialised byte (a `Zero`-default
    /// untouched byte is `Some(0)`), `None` for an
    /// uninitialised one. The union byte form's read.
    pub(crate) fn read_bytes_maybe(&self, addr: u64, len: u64) -> InterpResult<Vec<Option<u8>>> {
        let (base, entry) = self.entry_range(addr, len)?;
        let off = addr - base;
        let end = off + len;
        let mut out = vec![None; len as usize];
        // One windowed pass over the init ranges overlapping
        // the span (they are sorted and merged, so a single
        // scan from the first range that can overlap): a
        // covered byte reads from the mapping.
        let init = &entry.init;
        let start = init.partition_point(|&(_, re)| re <= off);
        for &(rs, re) in &init[start..] {
            if rs >= end {
                break;
            }
            let lo = rs.max(off);
            let hi = re.min(end);
            for pos in lo..hi {
                // SAFETY: the byte is inside the owning
                // allocation's mapping and initialised.
                out[(pos - off) as usize] =
                    Some(unsafe { *((base + pos) as *const u8) });
            }
        }
        if entry.default == DefaultState::Zero {
            // A byte the init map does not cover and the
            // uninit map does not claim reads as zero: assume
            // zero for every byte still unknown, then hand
            // the uninit-claimed positions back to None.
            for b in out.iter_mut() {
                if b.is_none() {
                    *b = Some(0);
                }
            }
            let uninit = &entry.uninit;
            let start = uninit.partition_point(|&(_, re)| re <= off);
            for &(rs, re) in &uninit[start..] {
                if rs >= end {
                    break;
                }
                let lo = rs.max(off);
                let hi = re.min(end);
                for pos in lo..hi {
                    out[(pos - off) as usize] = None;
                }
            }
        }
        Ok(out)
    }

    /// Register a foreign extent: memory the host owns
    /// (a real FFI call's returned buffer, a loaded
    /// library's static storage), at its real host
    /// address, so the byte model can read and write it
    /// like any other extent. Unlike
    /// [`Self::register_extent`] the address is not
    /// inside any guest region — the memory is the
    /// host process's own mapping, which this process
    /// shares — so the only check is overlap with a
    /// live entry. The extent is registered fully
    /// initialised: its bytes are real host bytes the
    /// host wrote before the guest received the
    /// address. Returns false when a live entry already
    /// overlaps the span.
    pub(crate) fn register_foreign_extent(&mut self, addr: u64, size: u64) -> bool {
        if size == 0 || self.any_entry_overlaps(addr, size) {
            return false;
        }
        let mut entry = AllocEntry::new(size, 1, DefaultState::Uninit);
        entry.init = std::rc::Rc::new(vec![(0, size)]);
        self.extents.insert(addr, entry);
        true
    }

    /// Remove an extent registered with
    /// [`Self::register_extent`] or
    /// [`Self::register_foreign_extent`], by base
    /// address: the span denotes nothing from here on.
    /// Returns whether an entry stood there.
    pub(crate) fn unregister_extent(&mut self, addr: u64) -> bool {
        let removed = self.extents.remove(&addr).is_some();
        if removed {
            self.entry_hint.set(None);
        }
        removed
    }

    /// Write `bytes` at `addr` and mark the range initialised
    /// in the owning allocation's init map.
    pub(crate) fn write_bytes(&mut self, addr: u64, bytes: &[u8]) -> InterpResult<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let len = bytes.len() as u64;
        // The owning entry, resolved by reference when it
        // is an extent (the hot case: frame slots), by
        // snapshot otherwise.
        if let Some((base, entry)) = self.find_extent_ref(addr, len) {
            let off = addr - base;
            let already = range_covered(&entry.init, off, off + len)
                && !range_overlaps(&entry.uninit, off, off + len);
            // SAFETY: [addr, addr + bytes.len()) is inside
            // the owning allocation's mapping (checked
            // above).
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), addr as *mut u8, bytes.len());
            }
            if !already {
                self.with_entry_mut(base, |entry| {
                    range_insert(std::rc::Rc::make_mut(&mut entry.init), off, off + len);
                    range_remove(std::rc::Rc::make_mut(&mut entry.uninit), off, off + len);
                });
            }
            return Ok(());
        }
        let (base, entry) = self.entry_range(addr, len)?;
        let off = addr - base;
        // The steady state of a hot span — a frame slot a
        // loop rewrites every iteration — is already fully
        // covered by the init set and untouched by the
        // uninit shadows: both range updates below are then
        // no-ops (inserting a contained range, removing a
        // non-overlapping one), so skip the table update.
        let already = range_covered(&entry.init, off, off + len)
            && !range_overlaps(&entry.uninit, off, off + len);
        // Drop the snapshot before the copy and the table
        // update: while it lives, the entry's range sets
        // are shared, and the update would copy them
        // (`Rc::make_mut`) instead of editing in place.
        drop(entry);
        // SAFETY: [addr, addr + bytes.len()) is inside the
        // owning allocation's mapping (checked above).
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), addr as *mut u8, bytes.len());
        }
        if !already {
            self.with_entry_mut(base, |entry| {
                range_insert(std::rc::Rc::make_mut(&mut entry.init), off, off + len);
                range_remove(std::rc::Rc::make_mut(&mut entry.uninit), off, off + len);
            });
        }
        Ok(())
    }

    /// Write the `Some` bytes of a per-byte image at `addr`
    /// (the union byte form's write): a `None` byte writes
    /// nothing and leaves the init state as it stands.
    pub(crate) fn write_bytes_maybe(&mut self, addr: u64, bytes: &[Option<u8>]) -> InterpResult<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let (base, _) = self.entry_range(addr, bytes.len() as u64)?;
        // Group consecutive Some bytes into write runs.
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i].is_none() {
                i += 1;
                continue;
            }
            let start = i;
            let mut run: Vec<u8> = Vec::new();
            while i < bytes.len() {
                match bytes[i] {
                    Some(b) => {
                        run.push(b);
                        i += 1;
                    }
                    None => break,
                }
            }
            // SAFETY: the run is inside the owning
            // allocation's mapping (checked above).
            unsafe {
                std::ptr::copy_nonoverlapping(run.as_ptr(), (addr + start as u64) as *mut u8, run.len());
            }
            let off = addr + start as u64 - base;
            let run_len = run.len() as u64;
            self.with_entry_mut(base, |entry| {
                range_insert(std::rc::Rc::make_mut(&mut entry.init), off, off + run_len);
                range_remove(std::rc::Rc::make_mut(&mut entry.uninit), off, off + run_len);
            });
        }
        Ok(())
    }

    /// Mark `[addr, addr + len)` uninitialised in the owning
    /// allocation's init map (storing the legacy model's
    /// `Value::Uninit` marker into byte memory).
    pub(crate) fn mark_uninit(&mut self, addr: u64, len: u64) -> InterpResult<()> {
        if len == 0 {
            return Ok(());
        }
        let (base, _) = self.entry_range(addr, len)?;
        let off = addr - base;
        self.with_entry_mut(base, |entry| {
            range_remove(std::rc::Rc::make_mut(&mut entry.init), off, off + len);
            range_insert(std::rc::Rc::make_mut(&mut entry.uninit), off, off + len);
        });
        Ok(())
    }


    /// The init-map state of `[addr, addr + len)`: `None` when
    /// no live allocation contains the span. A zero-length span
    /// inside an allocation reads as all-uninitialised (it
    /// carries no bytes that could be initialised). The state
    /// is the span's total initialised coverage (see
    /// `span_coverage`): no byte covered is `AllUninit`, every
    /// byte covered is `AllInit`, anything between is `Mixed`.
    pub(crate) fn init_span(&self, addr: u64, len: u64) -> Option<InitSpan> {
        if let Some((base, entry)) = self.find_extent_ref(addr, len) {
            return Some(span_class(entry, addr - base, len));
        }
        let (base, entry) = self.find_entry(addr, len)?;
        Some(span_class(&entry, addr - base, len))
    }

    /// Mark `[addr, addr + len)` initialised without writing
    /// bytes: the store a value takes when the value itself
    /// lives in a side table (a host handle) and the memory
    /// span only carries its token.
    pub(crate) fn mark_init(&mut self, addr: u64, len: u64) {
        if len == 0 {
            return;
        }
        let Ok((base, _)) = self.entry_range(addr, len) else {
            return;
        };
        let off = addr - base;
        self.with_entry_mut(base, |entry| {
            range_remove(std::rc::Rc::make_mut(&mut entry.uninit), off, off + len);
            range_insert(std::rc::Rc::make_mut(&mut entry.init), off, off + len);
        });
    }

    /// Apply `f` to the entry at exact base `base`, whichever
    /// table holds it.
    fn with_entry_mut(&mut self, base: u64, f: impl FnOnce(&mut AllocEntry)) {
        if self.extents.contains_key(&base) {
            let entry = self.extents.get_mut(&base).expect("checked above");
            f(entry);
            return;
        }
        let mut st = self.heap.borrow_mut();
        if let Some(entry) = st.table.get_mut(&base) {
            f(entry);
        }
    }
}

impl Drop for GuestMemory {
    fn drop(&mut self) {
        for region in &self.regions {
            platform::release(region.release_base as *mut u8, region.release_len as usize);
        }
    }
}

/// Find the entry in `map` whose `[base, base + size)` fully
/// contains `[addr, addr + len)`; returns the entry's base
/// and a clone of the entry.
/// Whether `[addr, addr + len)` lies inside the entry
/// `[base, base + size)`.
fn entry_contains(base: u64, size: u64, addr: u64, len: u64) -> bool {
    addr >= base && addr - base <= size && len <= size - (addr - base)
}

fn find_in(map: &BTreeMap<u64, AllocEntry>, addr: u64, len: u64) -> Option<(u64, AllocEntry)> {
    let (&base, entry) = map.range(..=addr).next_back()?;
    if entry_contains(base, entry.size, addr, len) {
        Some((base, entry.clone()))
    } else {
        None
    }
}

/// [`find_in`] lending the entry instead of cloning it.
fn find_in_ref<'m>(
    map: &'m BTreeMap<u64, AllocEntry>,
    addr: u64,
    len: u64,
) -> Option<(u64, &'m AllocEntry)> {
    let (&base, entry) = map.range(..=addr).next_back()?;
    if entry_contains(base, entry.size, addr, len) {
        Some((base, entry))
    } else {
        None
    }
}

fn mem_err(e: std::io::Error) -> InterpError {
    InterpError::type_mismatch(
        "guest memory reservation",
        "a successful mmap/VirtualAlloc",
        e.to_string(),
    )
}

/// Platform reservation primitives, following the pattern of
/// `sparagmos-jit`'s `memory.rs`: `mmap` / `munmap` through
/// `libc` on Unix; `VirtualAlloc` / `VirtualFree` declared
/// directly on Windows, as `libc`'s Windows bindings do not
/// carry them.
mod platform {
    use std::ffi::c_void;
    use std::ptr;

    #[cfg(not(windows))]
    pub(crate) fn page_size() -> usize {
        // SAFETY: sysconf with a valid name returns the page
        // size (or -1).
        let v = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if v > 0 {
            v as usize
        } else {
            4096
        }
    }

    #[cfg(windows)]
    pub(crate) fn page_size() -> usize {
        // SAFETY: GetSystemInfo fills the whole struct it is
        // given; its page_size field is the host page size.
        let v = unsafe {
            let mut info = std::mem::zeroed::<win32::SystemInfo>();
            win32::GetSystemInfo(&mut info);
            info.page_size
        };
        if v > 0 {
            v as usize
        } else {
            4096
        }
    }

    fn round_up(v: usize, align: usize) -> usize {
        v.div_ceil(align) * align
    }

    /// Reserve `len` bytes of read-write memory. With
    /// `commit_all` the whole range is committed up front
    /// (bounded regions); without it the Unix mapping commits
    /// on touch and the Windows reservation is committed per
    /// carve by [`commit`].
    pub(crate) fn reserve(len: usize, commit_all: bool) -> std::io::Result<*mut u8> {
        let len = round_up(len.max(1), page_size());
        #[cfg(not(windows))]
        {
            let _ = commit_all;
            let mut flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
            // The reservations are sparse by design (a
            // multi-TiB heap whose pages commit on touch);
            // NORESERVE keeps them out of the kernel's
            // overcommit accounting, which would otherwise
            // refuse them outright.
            #[cfg(target_os = "linux")]
            {
                flags |= libc::MAP_NORESERVE;
            }
            // SAFETY: standard anonymous private mmap; result
            // checked below.
            let p = unsafe {
                libc::mmap(
                    ptr::null_mut(),
                    len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    flags,
                    -1,
                    0,
                )
            };
            if p == libc::MAP_FAILED {
                return Err(std::io::Error::last_os_error());
            }
            Ok(p as *mut u8)
        }
        #[cfg(windows)]
        {
            let alloc_type = if commit_all {
                win32::MEM_RESERVE | win32::MEM_COMMIT
            } else {
                win32::MEM_RESERVE
            };
            // SAFETY: standard VirtualAlloc reservation;
            // result checked below.
            let p = unsafe { win32::VirtualAlloc(ptr::null_mut(), len, alloc_type, win32::PAGE_READWRITE) };
            if p.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            Ok(p as *mut u8)
        }
    }

    /// Reserve `len` bytes whose base is aligned to `align`
    /// (a power of two), returning `(base, release_base,
    /// release_len)` for [`release`]. On Unix the padding
    /// around the aligned window is unmapped immediately, so
    /// the release pair is the window itself; on Windows the
    /// padding stays reserved and the release pair is the
    /// original allocation base with size 0, as MEM_RELEASE
    /// requires.
    pub(crate) fn reserve_aligned(
        len: usize,
        align: usize,
        commit_all: bool,
    ) -> std::io::Result<(u64, u64, u64)> {
        let padded = len.checked_add(align).ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "reservation too large")
        })?;
        let raw = reserve(padded, commit_all)? as u64;
        let base = raw.div_ceil(align as u64) * align as u64;
        #[cfg(not(windows))]
        {
            let window = round_up(len.max(1), page_size()) as u64;
            if base > raw {
                release(raw as *mut u8, (base - raw) as usize);
            }
            let raw_end = raw + round_up(padded, page_size()) as u64;
            let tail = base + window;
            if raw_end > tail {
                release(tail as *mut u8, (raw_end - tail) as usize);
            }
            Ok((base, base, window))
        }
        #[cfg(windows)]
        {
            let _ = len;
            Ok((base, raw, 0))
        }
    }

    /// Commit a range of a reservation (Windows heap carves).
    /// A no-op on Unix, where the anonymous mapping commits
    /// on touch.
    pub(crate) fn commit(addr: *mut u8, len: usize) -> std::io::Result<()> {
        #[cfg(not(windows))]
        {
            let _ = (addr, len);
            Ok(())
        }
        #[cfg(windows)]
        {
            // SAFETY: addr/len describe a range of our own
            // reservation; result checked below.
            let p = unsafe {
                win32::VirtualAlloc(addr as *mut c_void, len, win32::MEM_COMMIT, win32::PAGE_READWRITE)
            };
            if p.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        }
    }

    /// Decommit a range of a reservation (Windows). A no-op
    /// on Unix.
    pub(crate) fn decommit(addr: *mut u8, len: usize) {
        #[cfg(not(windows))]
        {
            let _ = (addr, len);
        }
        #[cfg(windows)]
        {
            // SAFETY: addr/len describe a range of our own
            // reservation being returned to the free list.
            unsafe {
                win32::VirtualFree(addr as *mut c_void, len, win32::MEM_DECOMMIT);
            }
        }
    }

    /// Release a whole reservation.
    pub(crate) fn release(addr: *mut u8, len: usize) {
        #[cfg(not(windows))]
        {
            // SAFETY: addr/len describe our own live mapping,
            // freed once here.
            unsafe {
                libc::munmap(addr as *mut c_void, len);
            }
        }
        #[cfg(windows)]
        {
            let _ = len;
            // SAFETY: addr describes our own live allocation,
            // released once here (MEM_RELEASE takes size 0).
            unsafe {
                win32::VirtualFree(addr as *mut c_void, 0, win32::MEM_RELEASE);
            }
        }
    }

    /// The Windows memory primitives, declared directly (see
    /// the module doc).
    #[cfg(windows)]
    mod win32 {
        use std::ffi::c_void;

        pub const MEM_COMMIT: u32 = 0x1000;
        pub const MEM_RESERVE: u32 = 0x2000;
        pub const MEM_DECOMMIT: u32 = 0x4000;
        pub const MEM_RELEASE: u32 = 0x8000;
        pub const PAGE_READWRITE: u32 = 0x04;

        /// `SYSTEM_INFO`, up to the fields this module reads;
        /// the layout is the documented one.
        #[repr(C)]
        pub struct SystemInfo {
            processor_architecture: u16,
            reserved: u16,
            pub page_size: u32,
            minimum_application_address: *mut c_void,
            maximum_application_address: *mut c_void,
            active_processor_mask: usize,
            number_of_processors: u32,
            processor_type: u32,
            allocation_granularity: u32,
            processor_level: u16,
            processor_revision: u16,
        }

        extern "system" {
            pub fn VirtualAlloc(
                addr: *mut c_void,
                size: usize,
                alloc_type: u32,
                protect: u32,
            ) -> *mut c_void;
            pub fn VirtualFree(addr: *mut c_void, size: usize, free_type: u32) -> i32;
            pub fn GetSystemInfo(info: *mut SystemInfo);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn small() -> GuestMemory {
        GuestMemory::with_sizes(1 << 20, 1 << 16, 1 << 16).unwrap()
    }

    /// `span_coverage` against a per-byte reference over
    /// hand-built range sets: the streaming merge must
    /// measure exactly the union the set-built computation
    /// did (init ranges, plus the whole span under a `Zero`
    /// default, minus the uninit shadows).
    #[test]
    fn span_coverage_matches_per_byte_reference() {
        fn reference(entry: &AllocEntry, off: u64, end: u64) -> u64 {
            let mut covered = 0u64;
            for pos in off..end {
                let in_init = entry
                    .init
                    .iter()
                    .any(|&(s, e)| s <= pos && pos < e);
                let shadowed = entry
                    .uninit
                    .iter()
                    .any(|&(s, e)| s <= pos && pos < e);
                let init = (in_init || entry.default == DefaultState::Zero)
                    && !shadowed;
                if init {
                    covered += 1;
                }
            }
            covered
        }
        // A tiny deterministic generator (no external
        // crates): overlapping-prone range sets over a
        // 64-byte span, both defaults, several span windows.
        let mut state = 0x2545F4914F6CDD1Du64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..300 {
            let mut entry = AllocEntry::new(64, 1, DefaultState::Uninit);
            if next() % 2 == 0 {
                entry.default = DefaultState::Zero;
            }
            let mut build = |next: &mut dyn FnMut() -> u64| {
                let mut ranges: Vec<(u64, u64)> = Vec::new();
                for _ in 0..next() % 5 {
                    let s = next() % 72;
                    let e = s + next() % 24;
                    range_insert(&mut ranges, s, e.min(80));
                }
                ranges
            };
            entry.init = std::rc::Rc::new(build(&mut next));
            entry.uninit = std::rc::Rc::new(build(&mut next));
            for _ in 0..12 {
                let off = next() % 64;
                let end = off + next() % (65 - off.min(64));
                let end = end.min(64);
                assert_eq!(
                    span_coverage(&entry, off, end),
                    reference(&entry, off, end),
                    "entry {entry:?} span [{off}, {end})"
                );
            }
        }
    }

    #[test]
    fn regions_classify() {
        let mem = small();
        let heap = mem.region_base(RegionKind::Heap).unwrap();
        let statics = mem.region_base(RegionKind::Statics).unwrap();
        let consts = mem.region_base(RegionKind::Const).unwrap();
        assert_eq!(mem.classify(heap).unwrap().kind, RegionKind::Heap);
        assert_eq!(mem.classify(statics).unwrap().kind, RegionKind::Statics);
        assert_eq!(mem.classify(consts).unwrap().kind, RegionKind::Const);
        assert_eq!(mem.classify(CODE_BASE + 16).unwrap().kind, RegionKind::Code);
        assert!(mem.classify(0).is_none());
        assert!(mem.classify(heap).unwrap().allocation.is_none());
    }

    #[test]
    fn alloc_write_read_round_trip() {
        let mut mem = small();
        let addr = mem.alloc(64, 8).unwrap();
        let info = mem.classify(addr).unwrap();
        assert_eq!(info.allocation, Some((addr, 64)));
        let pattern: Vec<u8> = (0..64u8).map(|i| i ^ 0x5A).collect();
        mem.write_bytes(addr, &pattern).unwrap();
        let mut back = vec![0u8; 64];
        mem.read_bytes(addr, &mut back).unwrap();
        assert_eq!(back, pattern);
        // A displaced read inside the allocation works too.
        let mut tail = [0u8; 4];
        mem.read_bytes(addr + 60, &mut tail).unwrap();
        assert_eq!(&tail, &pattern[60..]);
        mem.dealloc(addr, 64, 8);
        assert!(mem.classify(addr).unwrap().allocation.is_none());
    }

    #[test]
    fn first_fit_reuses_the_exact_freed_range() {
        let mem = small();
        let a = mem.alloc(100, 8).unwrap();
        let b = mem.alloc(100, 8).unwrap();
        assert_ne!(a, b);
        mem.dealloc(a, 100, 8);
        let c = mem.alloc(100, 8).unwrap();
        assert_eq!(c, a);
        mem.dealloc(b, 100, 8);
        mem.dealloc(c, 100, 8);
        assert_eq!(mem.accounted_extent(), 0);
    }

    #[test]
    fn alignment_up_to_2_to_the_16_is_honoured() {
        let mem = small();
        let _small = mem.alloc(3, 1).unwrap();
        let big = mem.alloc(1, 1 << 16).unwrap();
        assert_eq!(big % (1 << 16), 0);
        let info = mem.allocation_info(big).unwrap();
        assert_eq!(info.align, 1 << 16);
    }

    #[test]
    fn uninit_reads_are_errors_and_partial_writes_stay_partial() {
        let mut mem = small();
        let addr = mem.alloc(16, 8).unwrap();
        let mut buf = [0u8; 16];
        assert!(matches!(
            mem.read_bytes(addr, &mut buf),
            Err(InterpError::UninitializedRead { .. })
        ));
        mem.write_bytes(addr + 4, &[1, 2, 3, 4]).unwrap();
        let mut four = [0u8; 4];
        mem.read_bytes(addr + 4, &mut four).unwrap();
        assert_eq!(four, [1, 2, 3, 4]);
        // The whole span still has uninitialised bytes.
        assert!(mem.read_bytes(addr, &mut buf).is_err());
        let maybe = mem.read_bytes_maybe(addr, 16).unwrap();
        assert_eq!(maybe[0], None);
        assert_eq!(maybe[4], Some(1));
        assert_eq!(maybe[7], Some(4));
        assert_eq!(maybe[8], None);
    }

    #[test]
    fn zeroed_allocations_read_zero_without_being_written() {
        let mem = small();
        let addr = mem.alloc_zeroed(4096, 8).unwrap();
        let mut buf = vec![0xFFu8; 4096];
        mem.read_bytes(addr, &mut buf).unwrap();
        assert!(buf.iter().all(|&b| b == 0));
        let info = mem.allocation_info(addr).unwrap();
        assert_eq!(info.default, DefaultState::Zero);
    }

    #[test]
    fn sparse_2_to_the_40_allocation_is_accounted_not_committed() {
        let mut mem = GuestMemory::new().unwrap();
        let size: u64 = 1 << 40;
        let addr = mem.alloc_zeroed(size, 8).unwrap();
        assert_eq!(mem.accounted_extent(), size);
        // Reading untouched bytes deep inside the extent
        // answers zero from the default state.
        let mut probe = [0xFFu8; 16];
        mem.read_bytes(addr + (1 << 39), &mut probe).unwrap();
        assert!(probe.iter().all(|&b| b == 0));
        // Writing and reading back the last bytes touches one
        // page at the end of the extent.
        mem.write_bytes(addr + size - 8, &[1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
        let mut tail = [0u8; 8];
        mem.read_bytes(addr + size - 8, &mut tail).unwrap();
        assert_eq!(tail, [1, 2, 3, 4, 5, 6, 7, 8]);
        mem.dealloc(addr, size, 8);
        assert_eq!(mem.accounted_extent(), 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn sparse_allocation_keeps_resident_pages_low() {
        fn resident_bytes() -> u64 {
            let statm = std::fs::read_to_string("/proc/self/statm").unwrap();
            let resident_pages: u64 =
                statm.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
            resident_pages * (platform::page_size() as u64)
        }
        let before = resident_bytes();
        let mut mem = GuestMemory::new().unwrap();
        let size: u64 = 1 << 40;
        let addr = mem.alloc_zeroed(size, 8).unwrap();
        mem.write_bytes(addr, &[7u8; 64]).unwrap();
        mem.write_bytes(addr + size - 64, &[9u8; 64]).unwrap();
        let after = resident_bytes();
        // Saturating: under parallel test load another thread
        // can free memory between the two readings, making the
        // net difference negative. That is zero growth for this
        // test's purposes, not an underflow to panic on. The
        // bound keeps its teeth for any real growth, which is
        // what a non-sparse allocation would produce.
        let grew = after.saturating_sub(before);
        // Two touched pages plus bookkeeping: nowhere near
        // the accounted extent. The bound is generous so the
        // test measures the substrate, not the CI runner's
        // noise.
        assert!(
            grew < (256 << 20),
            "resident memory grew by {} bytes for a sparse 2^40 allocation",
            grew
        );
        mem.dealloc(addr, size, 8);
    }

    #[test]
    fn allocator_trait_drives_box_and_vec() {
        let mem = small();
        let alloc = mem.allocator();
        let boxed: Box<u64, GuestAllocator> = Box::new_in(41, alloc.clone());
        assert_eq!(*boxed, 41);
        // The box lives in guest memory: its address is
        // inside the heap region and recorded in the table.
        let box_addr = &*boxed as *const u64 as u64;
        assert_eq!(mem.classify(box_addr).unwrap().kind, RegionKind::Heap);
        assert!(mem.allocation_info(box_addr).is_some());
        let mut v: Vec<u32, GuestAllocator> = Vec::new_in(alloc);
        for i in 0..10_000u32 {
            v.push(i * 3);
        }
        assert_eq!(v.len(), 10_000);
        assert_eq!(v[9_999], 29_997);
        drop(v);
        drop(boxed);
    }

    #[test]
    fn grow_preserves_initialised_bytes_and_shrink_clips() {
        let mut mem = small();
        let alloc = mem.allocator();
        let old_layout = Layout::from_size_align(16, 8).unwrap();
        let block = alloc.allocate(old_layout).unwrap();
        let addr = block.as_ptr() as *mut u8 as u64;
        mem.write_bytes(addr, &[3u8; 16]).unwrap();
        // SAFETY: `addr` is a live allocation of `old_layout`.
        let grown = unsafe {
            alloc.grow(
                NonNull::new(addr as *mut u8).unwrap(),
                old_layout,
                Layout::from_size_align(4096, 8).unwrap(),
            )
        }
        .unwrap();
        let grown_addr = grown.as_ptr() as *mut u8 as u64;
        assert_eq!(mem.allocation_info(grown_addr).unwrap().size, 4096);
        let mut head = [0u8; 16];
        mem.read_bytes(grown_addr, &mut head).unwrap();
        assert_eq!(head, [3u8; 16]);
        // SAFETY: `grown_addr` is a live allocation of 4096
        // bytes at alignment 8.
        let shrunk = unsafe {
            alloc.shrink(
                NonNull::new(grown_addr as *mut u8).unwrap(),
                Layout::from_size_align(4096, 8).unwrap(),
                Layout::from_size_align(8, 8).unwrap(),
            )
        }
        .unwrap();
        assert_eq!(shrunk.len(), 8);
        assert_eq!(mem.allocation_info(grown_addr).unwrap().size, 8);
        mem.dealloc(grown_addr, 8, 8);
    }

    #[test]
    fn realloc_entry_point_moves_and_keeps_bytes() {
        let mut mem = small();
        let addr = mem.alloc(24, 8).unwrap();
        mem.write_bytes(addr, &[5u8; 24]).unwrap();
        let moved = mem.realloc(addr, 24, 8, 1 << 16).unwrap();
        let mut head = [0u8; 24];
        mem.read_bytes(moved, &mut head).unwrap();
        assert_eq!(head, [5u8; 24]);
        let same = mem.realloc(moved, 1 << 16, 8, 24).unwrap();
        assert_eq!(same, moved);
        mem.dealloc(same, 24, 8);
    }

    #[test]
    fn stack_regions_and_extents() {
        let mut mem = small();
        let base = mem.add_stack(1 << 16).unwrap();
        assert_eq!(mem.classify(base).unwrap().kind, RegionKind::Stack);
        assert!(mem.register_extent(base, 64, 8, DefaultState::Uninit, None));
        mem.write_bytes(base + 8, &[1, 2, 3]).unwrap();
        let mut buf = [0u8; 3];
        mem.read_bytes(base + 8, &mut buf).unwrap();
        assert_eq!(buf, [1, 2, 3]);
        assert!(mem.remove_stack(base));
        assert!(mem.classify(base).is_none());
    }

    #[test]
    fn statics_and_const_carves_are_zero_default() {
        let mut mem = small();
        let s = mem.alloc_static(24, 8).unwrap();
        assert_eq!(mem.classify(s).unwrap().kind, RegionKind::Statics);
        let mut buf = [0xFFu8; 24];
        mem.read_bytes(s, &mut buf).unwrap();
        assert!(buf.iter().all(|&b| b == 0));
        let c = mem.alloc_const(8, 8).unwrap();
        assert_eq!(mem.classify(c).unwrap().kind, RegionKind::Const);
        // Carves are aligned and disjoint.
        let s2 = mem.alloc_static(1, 16).unwrap();
        assert_eq!(s2 % 16, 0);
        assert!(s2 >= s + 24);
    }

    #[test]
    fn code_range_is_not_memory() {
        let mem = small();
        let mut buf = [0u8; 4];
        assert!(mem.read_bytes(CODE_BASE, &mut buf).is_err());
    }

    #[test]
    fn drop_state_and_tag_live_in_the_table() {
        let mut mem = small();
        let addr = mem
            .alloc_typed(32, 8, DefaultState::Uninit, Some("Vec<u8>".to_string()))
            .unwrap();
        let info = mem.allocation_info(addr).unwrap();
        assert_eq!(info.tag.as_deref(), Some("Vec<u8>"));
        assert!(!info.drop_completed);
        mem.mark_drop_completed(addr);
        assert!(mem.drop_completed(addr));
        mem.dealloc(addr, 32, 8);
    }

    #[test]
    fn mark_uninit_restores_the_uninitialised_read_error() {
        let mut mem = small();
        let addr = mem.alloc(8, 8).unwrap();
        mem.write_bytes(addr, &[1u8; 8]).unwrap();
        mem.mark_uninit(addr + 4, 4).unwrap();
        let mut tail = [0u8; 4];
        assert!(mem.read_bytes(addr + 4, &mut tail).is_err());
        let mut head = [0u8; 4];
        mem.read_bytes(addr, &mut head).unwrap();
        assert_eq!(head, [1u8; 4]);
    }
}
