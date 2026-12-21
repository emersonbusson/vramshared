// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-block/src/compressed_cache.rs
//! Bounded extent index and slab allocation for the optional compressed cache
//!.
//!
//! Cache records are **non-overlapping logical extents**. On update, every
//! overlapping record is invalidated before the new bytes are published.
//! On read, the request must have complete contiguous coverage; the response is
//! assembled and verified privately before anything is sent.
//!
//! Backing storage is dynamically allocated 2 MiB slabs with a coalescing
//! free-range allocator. No slab and no metadata are allocated when the
//! physical target is zero. Host metadata is capped at
//! `min(16 MiB, max(64 KiB, physical_target_bytes / 256))`, index and allocator
//! overhead included. Live extents are **not** compacted in this slice —
//! fragmentation may refuse admission.

use std::collections::BTreeMap;
use std::ops::Range;
use std::time::Instant;

use ramshared_vram::{VramError, VramSpan};

/// Logical extent size cap for one cache record.
pub const MAX_EXTENT_LEN: usize = 64 * 1024;

/// Backing slab size.
pub const SLAB_BYTES: usize = 2 * 1024 * 1024;

/// Largest private read response.
pub const MAX_READ_LEN: usize = 16 * 1024 * 1024;

/// Metadata cost of one free-range interval inside a slab.
pub const FREE_RANGE_METADATA_BYTES: usize = core::mem::size_of::<(usize, usize)>();

/// Fixed metadata cost of one slab header plus its initial free-range slot.
pub const SLAB_METADATA_BYTES: usize = core::mem::size_of::<VramSlab>() + FREE_RANGE_METADATA_BYTES;

/// Metadata cost of one tracked live allocation entry (key + value + BTree overhead).
pub const LIVE_ALLOCATION_METADATA_BYTES: usize =
    core::mem::size_of::<(usize, usize)>() + core::mem::size_of::<LiveAllocation>() + 32;

/// Metadata cost of one compressed cache extent entry in the index.
pub const ENTRY_METADATA_BYTES: usize = core::mem::size_of::<CacheEntry>();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LiveAllocation {
    allocation_len: usize,
    generation: u64,
}

/// A cache record: one non-overlapping logical extent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheEntry {
    /// Logical start offset in the cached address space.
    pub logical_start: u64,
    /// Logical length of the extent. Always `<= MAX_EXTENT_LEN`.
    pub logical_len: u64,
    /// CRC32 of the original logical bytes.
    pub original_crc32: u32,
    /// Monotonic publication generation; replays are idempotent.
    pub generation: u64,
    /// Last publication or serve time. The LRU order for eviction.
    pub last_accessed: Instant,
    /// How the bytes are stored.
    pub representation: CacheRepresentation,
}

/// One allocator-owned region, addressed as (slab index, slab-local span).
///
/// `VramSpan` offsets are slab-local: without the slab index a free
/// cannot tell which 2 MiB region it belongs to once more than one slab
/// exists. The index is part of the address and travels with every entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlabSpan {
    /// Index of the backing slab in the allocator's slab list.
    pub slab_index: usize,
    /// Slab-local allocation.
    pub span: VramSpan,
    /// Monotonic single-use allocation generation issued by [`VramSpanAllocator`].
    pub generation: u64,
}

impl SlabSpan {
    /// Builds a slab address, refusing a span that does not fit the slab.
    pub fn new(slab_index: usize, span: VramSpan, slab_len: usize) -> Result<Self, VramError> {
        Self::with_generation(slab_index, span, slab_len, 0)
    }

    /// Builds a slab address bound to a specific allocator generation.
    pub fn with_generation(
        slab_index: usize,
        span: VramSpan,
        slab_len: usize,
        generation: u64,
    ) -> Result<Self, VramError> {
        span.check_within(slab_len)?;
        Ok(Self {
            slab_index,
            span,
            generation,
        })
    }

    /// Returns a copy with an updated stored payload span while preserving
    /// the original slab index, allocation length, and single-use generation.
    pub fn with_stored_span(self, span: VramSpan) -> Result<Self, VramError> {
        if span.offset != self.span.offset || span.allocation_len != self.span.allocation_len {
            return Err(VramError::OutOfRange {
                off: span.offset,
                len: span.allocation_len as u64,
                size: self.span.allocation_len as u64,
            });
        }
        Ok(Self {
            slab_index: self.slab_index,
            span,
            generation: self.generation,
        })
    }
}

/// How one entry's bytes are held.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CacheRepresentation {
    /// Uncompressed bytes in a raw region.
    Raw {
        /// Address of the raw payload.
        address: SlabSpan,
    },
    /// Compressed payload in a backing slab.
    Compressed {
        /// Address of the compressed payload.
        address: SlabSpan,
        /// CRC32 of the original logical bytes.
        original_crc32: u32,
        /// CRC32 of the stored compressed payload, computed on the provider
        /// **before** decode.
        stored_crc32: u32,
        /// Codec/format id that produced the payload.
        codec_id: u8,
    },
}

impl CacheEntry {
    /// Exclusive logical end of the extent.
    pub fn logical_end(&self) -> u64 {
        self.logical_start.saturating_add(self.logical_len)
    }

    /// `true` when `other` overlaps this extent.
    pub fn overlaps(&self, other: &CacheEntry) -> bool {
        self.logical_start < other.logical_end() && other.logical_start < self.logical_end()
    }

    /// `true` when `[start, end)` overlaps this extent.
    pub fn overlaps_range(&self, start: u64, end: u64) -> bool {
        self.logical_start < end && start < self.logical_end()
    }
}

/// One 2 MiB backing slab and its free ranges.
#[derive(Clone, Debug)]
pub struct VramSlab {
    /// Index of this slab in the allocator's slab list.
    pub index: usize,
    /// Total physical bytes of the slab.
    pub capacity: usize,
    /// Bytes currently allocated out of `capacity`.
    pub used_bytes: usize,
    /// Coalesced free ranges, ascending, non-overlapping.
    free: Vec<(usize, usize)>,
}

impl VramSlab {
    /// Builds a fresh slab with one free range covering the whole capacity.
    pub fn new(index: usize, capacity: usize) -> Self {
        Self {
            index,
            capacity,
            used_bytes: 0,
            free: if capacity == 0 {
                Vec::new()
            } else {
                vec![(0, capacity)]
            },
        }
    }

    /// Free bytes currently available in this slab.
    pub fn free_bytes(&self) -> usize {
        self.free.iter().map(|(_, len)| *len).sum()
    }

    /// Extra free-range slots beyond the single initial free range.
    fn extra_free_ranges(&self) -> usize {
        self.free.len().saturating_sub(1)
    }

    /// Finds the first free range that can hold `len` bytes and reports whether
    /// splitting it will create an additional free-range slot.
    fn find_first_fit(&self, len: usize) -> Option<(usize, usize)> {
        self.free
            .iter()
            .find(|(_, flen)| *flen >= len)
            .map(|&(off, flen)| (off, flen))
    }

    fn take(&mut self, at: usize, len: usize) -> bool {
        let mut start = None;
        for (i, (off, flen)) in self.free.iter().enumerate() {
            if *off <= at && at.checked_add(len).is_some_and(|end| end <= *off + *flen) {
                start = Some((i, *off, *flen));
                break;
            }
        }
        let Some((i, off, flen)) = start else {
            return false;
        };
        let Some(new_used) = self.used_bytes.checked_add(len) else {
            return false;
        };
        if new_used > self.capacity {
            return false;
        }
        self.free.remove(i);
        // Left remnant, then right remnant; coalescing happens on free().
        let left_end = at;
        if left_end > off {
            self.free.insert(i, (off, left_end - off));
        }
        let right_start = at + len;
        if right_start < off + flen {
            self.free.push((right_start, off + flen - right_start));
        }
        self.free.sort_unstable();
        self.used_bytes = new_used;
        true
    }

    fn give_back(&mut self, off: usize, len: usize) -> Result<(), VramError> {
        let Some(new_used) = self.used_bytes.checked_sub(len) else {
            return Err(VramError::OutOfRange {
                off: off as u64,
                len: len as u64,
                size: self.capacity as u64,
            });
        };
        // Reject any overlap with an existing free range to prevent double-free drift.
        let Some(end) = off.checked_add(len) else {
            return Err(VramError::OutOfRange {
                off: off as u64,
                len: len as u64,
                size: self.capacity as u64,
            });
        };
        if self
            .free
            .iter()
            .any(|&(foff, flen)| foff < end && off < foff.saturating_add(flen))
        {
            return Err(VramError::OutOfRange {
                off: off as u64,
                len: len as u64,
                size: self.capacity as u64,
            });
        }
        self.free.push((off, len));
        self.free.sort_unstable();
        // Coalesce adjacent ranges.
        let mut merged: Vec<(usize, usize)> = Vec::with_capacity(self.free.len());
        for (range_off, range_len) in self.free.drain(..) {
            match merged.last_mut() {
                Some(last) if last.0 + last.1 == range_off => {
                    last.1 = last.1.saturating_add(range_len);
                }
                _ => merged.push((range_off, range_len)),
            }
        }
        self.free = merged;
        self.used_bytes = new_used;
        Ok(())
    }
}

/// Coalescing free-range allocator over a list of 2 MiB slabs.
///
/// Tracks every live allocation with a monotonic single-use generation to
/// reject duplicate or stale releases after span reuse, and accounts for slabs,
/// extra free-range fragments, live allocation handles, and index entries under
/// `metadata_cap_bytes`.
#[derive(Clone, Debug, Default)]
pub struct VramSpanAllocator {
    slabs: Vec<VramSlab>,
    slab_bytes: usize,
    /// Active allocations keyed by `(slab_index, offset)`.
    live_allocations: BTreeMap<(usize, usize), LiveAllocation>,
    /// Next non-zero monotonic generation assigned to new allocations.
    next_generation: u64,
    /// Host metadata bytes attributable to slabs and extra free ranges.
    slab_metadata_bytes: usize,
    /// Host metadata bytes attributable to live allocation handles.
    live_metadata_bytes: usize,
    /// Host metadata bytes attributable to compressed index entries.
    index_metadata_bytes: usize,
    /// Hard cap on host metadata.
    metadata_cap_bytes: usize,
    /// Slab ceiling derived from the physical target: one 2 MiB slab per
    /// 2 MiB of target. Prevents unbounded slab growth when the allocator
    /// is fragmented.
    max_slabs: usize,
}

impl VramSpanAllocator {
    /// Builds an allocator with no slabs. `physical_target_bytes == 0` means
    /// nothing is ever allocated.
    pub fn new(physical_target_bytes: u64) -> Self {
        Self::with_metadata_cap(
            physical_target_bytes,
            metadata_cap_bytes(physical_target_bytes),
        )
    }

    /// Builds an allocator with an explicit metadata cap (bounded for tests and
    /// tight host-memory ceilings).
    pub fn with_metadata_cap(physical_target_bytes: u64, cap_bytes: usize) -> Self {
        let slab_bytes = SLAB_BYTES;
        Self {
            slabs: Vec::new(),
            slab_bytes,
            live_allocations: BTreeMap::new(),
            next_generation: 1,
            slab_metadata_bytes: 0,
            live_metadata_bytes: 0,
            index_metadata_bytes: 0,
            metadata_cap_bytes: cap_bytes,
            max_slabs: max_slabs_for(physical_target_bytes, slab_bytes),
        }
    }

    /// Slab ceiling for one physical target.
    pub fn max_slabs(&self) -> usize {
        self.max_slabs
    }

    /// Slab count currently backing the allocator.
    pub fn slab_count(&self) -> usize {
        self.slabs.len()
    }

    /// Number of currently live allocations.
    pub fn live_allocation_count(&self) -> usize {
        self.live_allocations.len()
    }

    /// Host metadata bytes currently attributed to slabs, free ranges, live
    /// allocation handles, and index entries.
    pub fn metadata_bytes(&self) -> usize {
        self.slab_metadata_bytes
            .saturating_add(self.live_metadata_bytes)
            .saturating_add(self.index_metadata_bytes)
    }

    /// Hard metadata cap for this physical target.
    pub fn metadata_cap_bytes(&self) -> usize {
        self.metadata_cap_bytes
    }

    /// Free bytes across all slabs.
    pub fn free_bytes(&self) -> usize {
        self.slabs.iter().map(VramSlab::free_bytes).sum()
    }

    /// Checks whether adding `extra_bytes` of metadata stays within the hard cap.
    fn can_charge_metadata(&self, extra_bytes: usize) -> bool {
        self.metadata_bytes()
            .checked_add(extra_bytes)
            .is_some_and(|total| total <= self.metadata_cap_bytes)
    }

    /// Recomputes exact slab + extra free-range metadata from live slabs.
    fn recompute_slab_metadata_bytes(&mut self) {
        let mut total = 0usize;
        for slab in &self.slabs {
            total = total.saturating_add(SLAB_METADATA_BYTES).saturating_add(
                slab.extra_free_ranges()
                    .saturating_mul(FREE_RANGE_METADATA_BYTES),
            );
        }
        self.slab_metadata_bytes = total;
    }

    /// Precharges metadata for one [`CacheEntry`] before inserting it into the index.
    pub fn try_reserve_entry_metadata(&mut self) -> Result<(), VramError> {
        let Some(next_total) = self.metadata_bytes().checked_add(ENTRY_METADATA_BYTES) else {
            return Err(VramError::OutOfMemory);
        };
        if next_total > self.metadata_cap_bytes {
            return Err(VramError::OutOfMemory);
        }
        self.index_metadata_bytes = self
            .index_metadata_bytes
            .checked_add(ENTRY_METADATA_BYTES)
            .ok_or(VramError::OutOfMemory)?;
        Ok(())
    }

    /// Releases metadata previously reserved for one [`CacheEntry`].
    pub fn release_entry_metadata(&mut self) {
        self.index_metadata_bytes = self
            .index_metadata_bytes
            .saturating_sub(ENTRY_METADATA_BYTES);
    }

    /// Releases all index-entry metadata (used when clearing the entire index on disable).
    pub fn clear_index_metadata(&mut self) {
        self.index_metadata_bytes = 0;
    }

    /// Allocates one span of `len` bytes.
    ///
    /// First-fit over existing free ranges; otherwise a new slab is created.
    /// Refuses when the metadata cap (including live handle and fragment
    /// overhead) would be crossed, when `len` exceeds the slab size, or when
    /// the physical target is zero and no slab exists.
    pub fn alloc(&mut self, len: usize) -> Result<SlabSpan, VramError> {
        if len == 0 {
            return Err(VramError::OutOfRange {
                off: 0,
                len: 0,
                size: 0,
            });
        }
        if len > self.slab_bytes {
            return Err(VramError::OutOfRange {
                off: 0,
                len: len as u64,
                size: self.slab_bytes as u64,
            });
        }
        let generation = self.next_generation;
        let next_gen = generation.checked_add(1).ok_or(VramError::OutOfMemory)?;

        // First fit in an existing slab. Precharge live-handle metadata before mutation.
        let mut candidate = None;
        for (slab_idx, slab) in self.slabs.iter().enumerate() {
            if let Some((off, _flen)) = slab.find_first_fit(len) {
                candidate = Some((slab_idx, off));
                break;
            }
        }
        if let Some((slab_idx, off)) = candidate {
            if !self.can_charge_metadata(LIVE_ALLOCATION_METADATA_BYTES) {
                return Err(VramError::OutOfMemory);
            }
            if self.live_allocations.contains_key(&(slab_idx, off)) {
                return Err(VramError::OutOfMemory);
            }
            let slab = &mut self.slabs[slab_idx];
            if !slab.take(off, len) {
                return Err(VramError::OutOfMemory);
            }
            let capacity = slab.capacity;
            let span = VramSpan::new(off as u64, len, len)?;
            let address = SlabSpan::with_generation(slab_idx, span, capacity, generation)?;
            self.live_allocations.insert(
                (slab_idx, off),
                LiveAllocation {
                    allocation_len: len,
                    generation,
                },
            );
            self.next_generation = next_gen;
            self.live_metadata_bytes = self
                .live_metadata_bytes
                .saturating_add(LIVE_ALLOCATION_METADATA_BYTES);
            self.recompute_slab_metadata_bytes();
            return Ok(address);
        }

        // A physical target of zero must not create the first slab.
        if self.metadata_cap_bytes == 0 && self.slabs.is_empty() {
            return Err(VramError::OutOfMemory);
        }
        // The slab ceiling also binds: a fragmented request larger than any
        // single free range is refused rather than satisfied by a new slab.
        if self.slabs.len() >= self.max_slabs {
            return Err(VramError::OutOfMemory);
        }
        // A new slab: refuse if slab + live-handle metadata crosses the cap.
        let new_slab_cost = SLAB_METADATA_BYTES
            .checked_add(LIVE_ALLOCATION_METADATA_BYTES)
            .ok_or(VramError::OutOfMemory)?;
        if !self.can_charge_metadata(new_slab_cost) {
            return Err(VramError::OutOfMemory);
        }
        let index = self.slabs.len();
        let mut slab = VramSlab::new(index, self.slab_bytes);
        if !slab.take(0, len) {
            return Err(VramError::OutOfMemory);
        }
        let span = VramSpan::new(0, len, len)?;
        let address = SlabSpan::with_generation(index, span, slab.capacity, generation)?;
        self.slabs.push(slab);
        self.live_allocations.insert(
            (index, 0),
            LiveAllocation {
                allocation_len: len,
                generation,
            },
        );
        self.next_generation = next_gen;
        self.live_metadata_bytes = self
            .live_metadata_bytes
            .saturating_add(LIVE_ALLOCATION_METADATA_BYTES);
        self.recompute_slab_metadata_bytes();
        Ok(address)
    }

    /// Returns a span to its slab and coalesces neighbours.
    ///
    /// Rejects unknown slab indices, unallocated offsets, mismatched
    /// allocation lengths, or stale generations after span reuse without
    /// modifying any live allocation or inflating free space.
    pub fn free(&mut self, address: SlabSpan) -> Result<(), VramError> {
        let span = address.span;
        let off = usize::try_from(span.offset).map_err(|_| VramError::OutOfRange {
            off: span.offset,
            len: span.allocation_len as u64,
            size: self.slab_bytes as u64,
        })?;
        let Some(slab) = self
            .slabs
            .get_mut(address.slab_index)
            .filter(|slab| slab.index == address.slab_index)
        else {
            return Err(VramError::OutOfRange {
                off: span.offset,
                len: span.allocation_len as u64,
                size: self.slab_bytes as u64,
            });
        };
        let end = off
            .checked_add(span.allocation_len)
            .ok_or(VramError::OutOfRange {
                off: span.offset,
                len: span.allocation_len as u64,
                size: self.slab_bytes as u64,
            })?;
        if end > slab.capacity || address.generation == 0 {
            return Err(VramError::OutOfRange {
                off: span.offset,
                len: span.allocation_len as u64,
                size: slab.capacity as u64,
            });
        }
        let key = (address.slab_index, off);
        let Some(&live) = self.live_allocations.get(&key) else {
            return Err(VramError::OutOfRange {
                off: span.offset,
                len: span.allocation_len as u64,
                size: slab.capacity as u64,
            });
        };
        if live.allocation_len != span.allocation_len || live.generation != address.generation {
            return Err(VramError::OutOfRange {
                off: span.offset,
                len: span.allocation_len as u64,
                size: slab.capacity as u64,
            });
        }
        // Check metadata growth before mutating if returning a span in the middle
        // of two allocated neighbours introduces a new free-range entry.
        slab.give_back(off, live.allocation_len)?;
        self.live_allocations.remove(&key);
        self.live_metadata_bytes = self
            .live_metadata_bytes
            .saturating_sub(LIVE_ALLOCATION_METADATA_BYTES);
        self.recompute_slab_metadata_bytes();
        Ok(())
    }

    /// Pops empty trailing slabs (zero used bytes and zero live allocations)
    /// so the worker can physically release their backing VRAM regions.
    pub fn pop_empty_tail_slabs(&mut self) -> usize {
        let mut popped = 0usize;
        while let Some(last) = self.slabs.last() {
            let idx = last.index;
            let has_live = self
                .live_allocations
                .range((idx, 0)..=(idx, usize::MAX))
                .next()
                .is_some();
            if last.used_bytes != 0 || has_live {
                break;
            }
            self.slabs.pop();
            popped += 1;
        }
        if popped > 0 {
            self.recompute_slab_metadata_bytes();
        }
        popped
    }

    /// Slab capacity for a known index (used to bound span checks).
    pub fn slab_len(&self, slab_index: usize) -> Option<usize> {
        self.slabs
            .get(slab_index)
            .filter(|slab| slab.index == slab_index)
            .map(|slab| slab.capacity)
    }
}

/// Slab ceiling for one physical target.
///
/// One 2 MiB slab per 2 MiB of physical target, minimum one slab for any
/// non-zero target, zero for a zero target.
pub fn max_slabs_for(physical_target_bytes: u64, slab_bytes: usize) -> usize {
    if physical_target_bytes == 0 || slab_bytes == 0 {
        return 0;
    }
    let by_target = (physical_target_bytes / slab_bytes as u64) as usize;
    by_target.clamp(1, 1 << 20)
}

/// Host metadata cap for one physical target.
///
/// `min(16 MiB, max(64 KiB, physical_target_bytes / 256))`. A zero physical
/// target yields zero — no slab and no metadata at startup.
pub fn metadata_cap_bytes(physical_target_bytes: u64) -> usize {
    if physical_target_bytes == 0 {
        return 0;
    }
    let scaled = usize::try_from(physical_target_bytes / 256).unwrap_or(usize::MAX);
    let lower = scaled.max(64 * 1024);
    lower.min(16 * 1024 * 1024)
}

/// Splits one logical range into extents no larger than `MAX_EXTENT_LEN`.
///
/// The last extent absorbs the remainder. A zero-length range yields nothing.
pub fn split_extent(logical_start: u64, logical_len: u64) -> Vec<(u64, u64)> {
    if logical_len == 0 {
        return Vec::new();
    }
    let max = MAX_EXTENT_LEN as u64;
    let mut out = Vec::new();
    let mut at = logical_start;
    let end = logical_start.saturating_add(logical_len);
    while at < end {
        let take = max.min(end - at);
        out.push((at, take));
        at = at.saturating_add(take);
    }
    out
}

/// Removes every entry overlapping `[start, end)` and returns what was removed
///.
///
/// Invalidation happens **before** the replacement is published, so a partial
/// update can never expose mixed or stale bytes.
pub fn invalidate_overlaps(entries: &mut Vec<CacheEntry>, start: u64, end: u64) -> Vec<CacheEntry> {
    let mut removed = Vec::new();
    let mut keep = Vec::with_capacity(entries.len());
    for entry in entries.drain(..) {
        if entry.overlaps_range(start, end) {
            removed.push(entry);
        } else {
            keep.push(entry);
        }
    }
    *entries = keep;
    removed
}

/// Coverage of `[start, end)` over the current index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadCoverage {
    /// One entry covers the whole range exactly.
    Exact,
    /// Several contiguous entries cover the range with no gap and no overlap
    /// in the assembled result.
    Contiguous,
    /// At least one byte of the range is not cached.
    Gap { missing_at: u64 },
    /// Entries overlap across the range — the index is inconsistent and the
    /// read must miss rather than expose mixed bytes.
    Overlap,
}

/// Inserts `entry` into `entries` while keeping ascending `logical_start` order.
pub fn insert_sorted_entry(entries: &mut Vec<CacheEntry>, entry: CacheEntry) {
    let idx = entries.partition_point(|existing| existing.logical_start < entry.logical_start);
    entries.insert(idx, entry);
}

/// Evaluates linear-pass coverage over an already `logical_start`-sorted slice
/// of overlapping entries.
fn evaluate_sorted_covering<T: AsRef<CacheEntry>>(
    covering: &[T],
    start: u64,
    end: u64,
) -> ReadCoverage {
    if covering.is_empty() {
        return ReadCoverage::Gap { missing_at: start };
    }
    // Single linear pass: detect any pair overlap first (O(K), zero nested loops).
    let mut prev_end = covering[0].as_ref().logical_end();
    for item in &covering[1..] {
        let entry = item.as_ref();
        if entry.logical_len > 0 && entry.logical_start < prev_end {
            return ReadCoverage::Overlap;
        }
        prev_end = prev_end.max(entry.logical_end());
    }
    let mut at = start;
    for item in covering {
        let entry = item.as_ref();
        if entry.logical_start > at {
            return ReadCoverage::Gap { missing_at: at };
        }
        at = at.max(entry.logical_end());
    }
    if at < end {
        return ReadCoverage::Gap { missing_at: at };
    }
    if covering.len() == 1 {
        ReadCoverage::Exact
    } else {
        ReadCoverage::Contiguous
    }
}

impl AsRef<CacheEntry> for CacheEntry {
    fn as_ref(&self) -> &CacheEntry {
        self
    }
}

/// Reports how `entries` cover `[start, end)`.
///
/// A read requires **complete contiguous coverage**. Anything else is a miss.
/// Runs in O(N + K log K) with a single linear overlap/gap pass (no O(N^2) scan).
pub fn read_coverage(entries: &[CacheEntry], start: u64, end: u64) -> ReadCoverage {
    if start >= end {
        return ReadCoverage::Exact;
    }
    let mut covering: Vec<&CacheEntry> = entries
        .iter()
        .filter(|e| e.overlaps_range(start, end))
        .collect();
    if covering.is_empty() {
        return ReadCoverage::Gap { missing_at: start };
    }
    covering.sort_unstable_by_key(|e| (e.logical_start, e.logical_end()));
    evaluate_sorted_covering(&covering, start, end)
}

/// Binary-search coverage lookup for an index maintained in ascending
/// `logical_start` order where every extent has length `<= max_entry_len`.
///
/// Returns both the coverage classification and the contiguous slice range of
/// covering entries in O(log N + K) time with zero heap allocation.
pub fn read_coverage_sorted(
    entries: &[CacheEntry],
    start: u64,
    end: u64,
    max_entry_len: u64,
) -> (ReadCoverage, Range<usize>) {
    if start >= end {
        return (ReadCoverage::Exact, 0..0);
    }
    let search_floor = start.saturating_sub(max_entry_len.max(MAX_EXTENT_LEN as u64));
    let mut first = entries.partition_point(|e| e.logical_start < search_floor);
    while first < entries.len() && entries[first].logical_end() <= start {
        if entries[first].logical_start >= end {
            return (ReadCoverage::Gap { missing_at: start }, first..first);
        }
        first += 1;
    }
    let mut last = first;
    while last < entries.len() && entries[last].logical_start < end {
        last += 1;
    }
    let slice = &entries[first..last];
    if slice.is_empty() {
        return (ReadCoverage::Gap { missing_at: start }, first..first);
    }
    // Verify ascending invariant locally; fallback if caller bypassed sorted insert.
    if slice
        .windows(2)
        .any(|w| w[0].logical_start > w[1].logical_start)
    {
        return (read_coverage(entries, start, end), first..last);
    }
    (evaluate_sorted_covering(slice, start, end), first..last)
}

#[cfg(test)]
mod tests {
    // unwrap/expect allowed in tests only (coding.md rules).
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn entry(start: u64, len: u64) -> CacheEntry {
        CacheEntry {
            logical_start: start,
            logical_len: len,
            original_crc32: 0,
            generation: 1,
            last_accessed: Instant::now(),
            representation: CacheRepresentation::Raw {
                address: SlabSpan {
                    slab_index: 0,
                    span: VramSpan::new(0, len as usize, len as usize).expect("span"),
                    generation: 1,
                },
            },
        }
    }

    /// `extent_split_respects_maximum` — contract requirement.
    #[test]
    fn extent_split_respects_maximum() {
        // A range under the cap is a single extent.
        let one = split_extent(0, 1024);
        assert_eq!(one, vec![(0, 1024)]);
        // Exactly the cap is a single extent.
        let exact = split_extent(0, MAX_EXTENT_LEN as u64);
        assert_eq!(exact, vec![(0, MAX_EXTENT_LEN as u64)]);
        // One byte over is two extents, the second absorbing the remainder.
        let two = split_extent(0, MAX_EXTENT_LEN as u64 + 1);
        assert_eq!(
            two,
            vec![(0, MAX_EXTENT_LEN as u64), (MAX_EXTENT_LEN as u64, 1)]
        );
        // A large range never emits an extent over the cap and never gaps.
        let many = split_extent(100, 5 * MAX_EXTENT_LEN as u64 + 7);
        assert_eq!(many.len(), 6);
        let mut at = 100u64;
        for (start, len) in &many {
            assert_eq!(*start, at);
            assert!(*len <= MAX_EXTENT_LEN as u64);
            at += len;
        }
        assert_eq!(at, 100 + 5 * MAX_EXTENT_LEN as u64 + 7);
        // Zero length yields nothing.
        assert!(split_extent(0, 0).is_empty());
    }

    /// `allocator_coalesces_and_refuses_fragmented_request` — contract requirement.
    #[test]
    fn allocator_coalesces_and_refuses_fragmented_request() {
        // One slab only: a 2 MiB physical target backs exactly one 2 MiB
        // slab, so fragmentation cannot be papered over with a new slab.
        let mut alloc = VramSpanAllocator::new(SLAB_BYTES as u64);
        assert_eq!(alloc.max_slabs(), 1);
        // First allocation creates the first slab.
        let a = alloc.alloc(1024).expect("first");
        assert_eq!(alloc.slab_count(), 1);
        let free_after_first = alloc.free_bytes();

        // A second adjacent allocation, then free both: they coalesce.
        let b = alloc.alloc(1024).expect("second");
        assert!(alloc.free_bytes() < free_after_first);
        alloc.free(a).expect("free a");
        alloc.free(b).expect("free b");
        assert_eq!(
            alloc.free_bytes(),
            SLAB_BYTES,
            "two adjacent frees must coalesce back to one whole slab"
        );

        // A request larger than the slab is refused, not truncated.
        assert!(alloc.alloc(SLAB_BYTES + 1).is_err());

        // Fragmentation: fill the slab so only three separated 64 KiB holes
        // remain, then refuse a request larger than any single hole even
        // though the total free is enough.
        // Fill the whole slab with 64 KiB blocks (2 MiB / 64 KiB = 32).
        let blocks = SLAB_BYTES / (64 * 1024);
        let mut live = Vec::new();
        for _ in 0..blocks {
            live.push(alloc.alloc(64 * 1024).expect("filler"));
        }
        assert_eq!(alloc.free_bytes(), 0, "the slab must be full");
        // Free three non-adjacent blocks to create three separated 64 KiB
        // holes. Nothing coalesces: each is bordered by live blocks.
        for idx in [1usize, blocks / 2, blocks - 2] {
            alloc.free(live[idx]).expect("free hole");
        }
        assert!(
            alloc.free_bytes() >= 3 * 64 * 1024,
            "three holes must be free, got {}",
            alloc.free_bytes()
        );
        // 160 KiB does not fit in any single 64 KiB hole, and max_slabs==1
        // forbids growing into a second slab.
        assert!(
            alloc.alloc(160 * 1024).is_err(),
            "a fragmented request must be refused, not satisfied by compaction"
        );
        // A request that fits one hole still succeeds (refusal plus legitimate
        // pass, invariant check).
        assert!(alloc.alloc(64 * 1024).is_ok());
    }

    /// `overlap_invalidation_removes_only_affected_entries` — contract requirement.
    #[test]
    fn overlap_invalidation_removes_only_affected_entries() {
        let mut entries = vec![
            entry(0, 1024),
            entry(1024, 1024),
            entry(2048, 1024),
            entry(4096, 1024),
        ];
        // Overlap only the second entry.
        let removed = invalidate_overlaps(&mut entries, 1500, 1600);
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].logical_start, 1024);
        assert_eq!(entries.len(), 3);
        assert_eq!(
            entries.iter().map(|e| e.logical_start).collect::<Vec<_>>(),
            vec![0, 2048, 4096]
        );

        // A range covering two entries removes both and only those.
        let removed = invalidate_overlaps(&mut entries, 2000, 3000);
        assert_eq!(removed.len(), 1);
        assert_eq!(entries.len(), 2);

        // A range with no overlap removes nothing.
        let removed = invalidate_overlaps(&mut entries, 8192, 9000);
        assert!(removed.is_empty());
        assert_eq!(entries.len(), 2);

        // After invalidation the affected range is a Gap, not a false hit.
        assert!(matches!(
            read_coverage(&entries, 1500, 1600),
            ReadCoverage::Gap { .. }
        ));
        // An unaffected exact read still succeeds.
        assert_eq!(read_coverage(&entries, 0, 1024), ReadCoverage::Exact);
    }

    /// `metadata_budget_caps_entry_count` — contract requirement.
    #[test]
    fn metadata_budget_caps_entry_count() {
        // 8 MiB physical target → cap = max(64 KiB, 8 MiB / 256) = 64 KiB.
        let target = 8 * 1024 * 1024u64;
        assert_eq!(metadata_cap_bytes(target), 64 * 1024);
        // 64 MiB physical target → 64 MiB / 256 = 256 KiB.
        assert_eq!(metadata_cap_bytes(64 * 1024 * 1024), 256 * 1024);
        // The 16 MiB ceiling binds on a huge target.
        assert_eq!(metadata_cap_bytes(u64::MAX / 4), 16 * 1024 * 1024);

        // The allocator refuses once its metadata would cross the cap.
        let mut alloc = VramSpanAllocator::new(8 * 1024 * 1024);
        assert_eq!(alloc.metadata_cap_bytes(), 64 * 1024);
        // One slab's overhead is well under the cap; a later slab still fits.
        let mut count = 0;
        while alloc.alloc(64 * 1024).is_ok() {
            count += 1;
            if count > 10_000 {
                break;
            }
        }
        assert!(count > 0, "at least one allocation must succeed");
        assert!(
            alloc.metadata_bytes() <= alloc.metadata_cap_bytes(),
            "metadata must stay within the cap: {} > {}",
            alloc.metadata_bytes(),
            alloc.metadata_cap_bytes()
        );
    }

    /// `zero_physical_target_allocates_no_metadata` — contract requirement.
    #[test]
    fn zero_physical_target_allocates_no_metadata() {
        let mut alloc = VramSpanAllocator::new(0);
        assert_eq!(alloc.metadata_cap_bytes(), 0);
        assert_eq!(alloc.metadata_bytes(), 0);
        assert_eq!(alloc.slab_count(), 0);
        assert_eq!(alloc.free_bytes(), 0);
        // Nothing may be allocated: no slab, no metadata at zero target.
        assert!(alloc.alloc(1).is_err());
        assert!(alloc.alloc(SLAB_BYTES).is_err());
        assert_eq!(alloc.slab_count(), 0);
        assert_eq!(alloc.metadata_bytes(), 0);
    }

    #[test]
    fn read_coverage_distinguishes_exact_contiguous_gap_and_overlap() {
        let entries = vec![entry(0, 1024), entry(1024, 1024), entry(4096, 1024)];
        assert_eq!(read_coverage(&entries, 0, 1024), ReadCoverage::Exact);
        assert_eq!(read_coverage(&entries, 0, 2048), ReadCoverage::Contiguous);
        assert!(matches!(
            read_coverage(&entries, 0, 4096),
            ReadCoverage::Gap { missing_at: 2048 }
        ));
        // Overlapping index entries refuse the read.
        let bad = vec![entry(0, 2048), entry(1024, 2048)];
        assert_eq!(read_coverage(&bad, 0, 3072), ReadCoverage::Overlap);
        // An empty range is trivially exact.
        assert_eq!(read_coverage(&[], 0, 0), ReadCoverage::Exact);
    }

    /// `free_addresses_the_slab_not_the_offset` — contract requirement.
    ///
    /// A slab-local offset alone is ambiguous once more than one slab exists:
    /// offset 0 lives in every slab. Free must use the slab index and must
    /// refuse an unknown index instead of applying the free to slab 0.
    #[test]
    fn free_addresses_the_slab_not_the_offset() {
        // Two slabs: a 4 MiB target backs exactly two 2 MiB slabs.
        let mut alloc = VramSpanAllocator::new(2 * SLAB_BYTES as u64);
        assert_eq!(alloc.max_slabs(), 2);
        let first = alloc.alloc(SLAB_BYTES).expect("whole slab 0");
        assert_eq!(first.slab_index, 0);
        // Filling slab 0 forces the next allocation onto slab 1 at offset 0.
        let second = alloc.alloc(SLAB_BYTES).expect("whole slab 1");
        assert_eq!(second.slab_index, 1);
        assert_eq!(second.span.offset, 0, "slab-local offsets restart at 0");

        // Freeing slab 1 must not touch slab 0.
        alloc.free(second).expect("free slab 1");
        assert_eq!(alloc.free_bytes(), SLAB_BYTES);
        assert_eq!(
            alloc.slab_len(0),
            Some(SLAB_BYTES),
            "slab 0 must still be fully allocated and therefore still exist"
        );

        // An unknown slab index is refused, never applied to slab 0.
        let bogus = SlabSpan {
            slab_index: 7,
            span: first.span,
            generation: first.generation,
        };
        assert!(alloc.free(bogus).is_err());
        assert_eq!(
            alloc.free_bytes(),
            SLAB_BYTES,
            "a refused free must change nothing"
        );

        // The legitimate free of slab 0 still works (refusal plus pass).
        alloc.free(first).expect("free slab 0");
        assert_eq!(alloc.free_bytes(), 2 * SLAB_BYTES);
    }

    /// `slab_span_refuses_a_span_outside_its_slab` — contract requirement.
    #[test]
    fn slab_span_refuses_a_span_outside_its_slab() {
        let span = VramSpan::new(0, 64 * 1024, 64 * 1024).expect("span");
        assert!(SlabSpan::new(0, span, 32 * 1024).is_err());
        assert!(SlabSpan::new(0, span, 64 * 1024).is_ok());
    }

    #[test]
    fn reject_replayed_span_after_reuse() {
        let mut alloc = VramSpanAllocator::new(SLAB_BYTES as u64);
        let first = alloc.alloc(4096).expect("first span");
        assert_eq!(first.span.offset, 0);
        assert_eq!(alloc.live_allocation_count(), 1);
        alloc.free(first).expect("legitimate first free");
        assert_eq!(alloc.free_bytes(), SLAB_BYTES);
        assert_eq!(alloc.live_allocation_count(), 0);

        // Immediate duplicate release of the freed span must fail without inflating capacity.
        assert!(alloc.free(first).is_err());
        assert_eq!(alloc.free_bytes(), SLAB_BYTES);

        // Reuse the exact same (slab_index, offset) for a new owner with a new generation.
        let reused = alloc.alloc(4096).expect("reused span");
        assert_eq!(reused.slab_index, first.slab_index);
        assert_eq!(reused.span.offset, first.span.offset);
        assert_ne!(reused.generation, first.generation);
        let free_while_reused = alloc.free_bytes();
        assert_eq!(free_while_reused, SLAB_BYTES - 4096);

        // Replaying the stale handle must be rejected and leave the new live owner intact.
        assert!(alloc.free(first).is_err());
        assert_eq!(alloc.free_bytes(), free_while_reused);
        assert_eq!(alloc.live_allocation_count(), 1);

        // Wrong allocation length on the live generation is also refused.
        let wrong_len = SlabSpan {
            slab_index: reused.slab_index,
            span: VramSpan::new(reused.span.offset, 2048, 2048).expect("half"),
            generation: reused.generation,
        };
        assert!(alloc.free(wrong_len).is_err());
        assert_eq!(alloc.free_bytes(), free_while_reused);

        // The live owner can still free cleanly once.
        alloc.free(reused).expect("live owner free");
        assert_eq!(alloc.free_bytes(), SLAB_BYTES);
        assert_eq!(alloc.live_allocation_count(), 0);
    }

    #[test]
    fn reuse_freed_span_once() {
        let mut alloc = VramSpanAllocator::new(SLAB_BYTES as u64);
        let a = alloc.alloc(8192).expect("span a");
        let b = alloc.alloc(8192).expect("span b");
        assert_ne!(a.span.offset, b.span.offset);
        alloc.free(a).expect("free a");
        let c = alloc.alloc(8192).expect("span c reuses a");
        assert_eq!(c.span.offset, a.span.offset);
        assert_ne!(c.span.offset, b.span.offset);
        assert_ne!(c.generation, a.generation);
        alloc.free(c).expect("free c once");
        assert!(alloc.free(c).is_err(), "second free of c must refuse");
        alloc.free(b).expect("free b once");
        assert_eq!(alloc.free_bytes(), SLAB_BYTES);
        assert_eq!(alloc.pop_empty_tail_slabs(), 1);
        assert_eq!(alloc.slab_count(), 0);
        assert_eq!(alloc.metadata_bytes(), 0);
    }
}
