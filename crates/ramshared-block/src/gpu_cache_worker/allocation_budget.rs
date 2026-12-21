// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-block/src/gpu_cache_worker/allocation_budget.rs
//! Physical allocation admission for legacy compressed slabs.
use super::*;

/// Outcome of a single eviction step, separating logical index removal from
/// physically released provider backing bytes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct EvictionOutcome {
    pub(super) logical_evicted: bool,
    pub(super) physical_bytes_released: u64,
}

impl<'p, P: VramProvider + 'p> GpuCacheWorker<'p, P> {
    /// Grows the slab backing by one provider allocation.
    ///
    /// Called only after the span allocator has accepted a new slab, and only
    /// when the full free floor admits the allocation.
    pub(super) fn grow_slab_backing(&mut self) -> bool {
        let needed = crate::compressed_cache::SLAB_BYTES as u64;
        let slabs = self
            .compressed_slabs
            .iter()
            .fold(0u64, |sum, slab| sum.saturating_add(slab.len() as u64));
        let workspace = self
            .codec_workspace
            .as_ref()
            .map_or(0, |mem| mem.len() as u64);
        let committed = self
            .raw_cached_bytes()
            .saturating_add(slabs)
            .saturating_add(workspace)
            .saturating_add(self.device_codec_reservation);
        if committed.saturating_add(needed) > self.effective_target_bytes {
            return false;
        }
        if !self.codec_admission_allows(needed) {
            return false;
        }
        match self.provider.alloc(crate::compressed_cache::SLAB_BYTES) {
            Ok(mem) => {
                self.compressed_slabs.push(mem);
                true
            }
            Err(_) => false,
        }
    }

    pub(super) fn allocate_and_write(&mut self, chunk_base: u64, chunk_off: u64, data: &[u8]) {
        if self.pressure_constrained {
            return;
        }
        let chunk_bytes = self.config.chunk_bytes;
        let needed = chunk_bytes as u64;

        // Preserve the display reserve and runtime buffer from the live headroom
        // on every allocation, including allocations after external GPU use changes.
        let admissible = self.provider.budget_snapshot().is_ok_and(|budget| {
            budget.can_admit(0)
                && budget.available_bytes()
                    >= needed.saturating_add(budget.required_free_bytes(
                        self.config.reserve_floor_bytes,
                        self.runtime_buffer_bytes,
                    ))
        });
        if !admissible {
            return;
        }

        let compressed_bytes = self
            .compressed_slabs
            .iter()
            .fold(0u64, |sum, slab| sum.saturating_add(slab.len() as u64));
        let workspace_bytes = self
            .codec_workspace
            .as_ref()
            .map_or(0, |mem| mem.len() as u64);
        let raw_ceiling = self.effective_target_bytes.saturating_sub(
            compressed_bytes
                .saturating_add(workspace_bytes)
                .saturating_add(self.device_codec_reservation),
        );
        if needed > raw_ceiling {
            return;
        }
        while self.raw_cached_bytes().saturating_add(needed) > raw_ceiling {
            if !self.evict_coldest_chunk_with_release().logical_evicted {
                return;
            }
        }

        if let Ok(mut mem) = self.provider.alloc(chunk_bytes)
            && mem.write_at(chunk_off, data).is_ok()
        {
            self.chunks.insert(
                chunk_base,
                CacheChunk {
                    mem,
                    last_accessed: Instant::now(),
                    valid_ranges: vec![(chunk_off, chunk_off + data.len() as u64)],
                },
            );
        }
    }

    pub(super) fn evict_coldest_chunk_with_release(&mut self) -> EvictionOutcome {
        let coldest = self
            .chunks
            .iter()
            .min_by_key(|(_, chunk)| chunk.last_accessed)
            .map(|(&base, _)| base);
        if let Some(base) = coldest
            && let Some(chunk) = self.chunks.remove(&base)
        {
            let released = chunk.mem.len() as u64;
            drop(chunk);
            return EvictionOutcome {
                logical_evicted: true,
                physical_bytes_released: released,
            };
        }
        self.evict_coldest_compressed_extent_with_release()
    }

    /// Drops empty trailing slabs from both the allocator and provider memory,
    /// returning the exact number of physical backing bytes released.
    pub(super) fn release_empty_tail_slabs(&mut self) -> u64 {
        let popped = self.compressed.allocator.pop_empty_tail_slabs();
        let mut released = 0u64;
        for _ in 0..popped {
            if let Some(mem) = self.compressed_slabs.pop() {
                released = released.saturating_add(mem.len() as u64);
                drop(mem);
            }
        }
        released
    }

    /// Returns one entry's backing storage and index metadata to the allocator.
    pub(super) fn release_entry_storage(&mut self, entry: crate::compressed_cache::CacheEntry) {
        let address = match &entry.representation {
            crate::compressed_cache::CacheRepresentation::Raw { address } => *address,
            crate::compressed_cache::CacheRepresentation::Compressed { address, .. } => *address,
        };
        if self.compressed.allocator.free(address).is_err() {
            self.compressed.note_decode_error();
        }
        self.compressed.allocator.release_entry_metadata();
    }

    /// Releases the coldest compressed extent and physically drops any trailing
    /// slabs whose occupancy reached zero.
    pub(super) fn evict_coldest_compressed_extent_with_release(&mut self) -> EvictionOutcome {
        let Some(index) = self
            .compressed
            .entries
            .iter()
            .enumerate()
            .min_by_key(|(_, entry)| entry.last_accessed)
            .map(|(i, _)| i)
        else {
            return EvictionOutcome::default();
        };
        let entry = self.compressed.entries.remove(index);
        self.release_entry_storage(entry);
        let physical_bytes_released = self.release_empty_tail_slabs();
        EvictionOutcome {
            logical_evicted: true,
            physical_bytes_released,
        }
    }

    /// Reclaims cache backing under external GPU memory pressure.
    ///
    /// Separates logical extent evictions from physically dropped backing
    /// allocations so retained slabs never inflate released-byte totals.
    pub(super) fn reclaim_under_host_pressure_accounting(&mut self) -> Result<u64, VramError> {
        let mut physical_released = 0u64;
        loop {
            let budget = self.provider.budget_snapshot()?;
            let reported_free = budget.available_bytes();
            let admissible = budget.can_admit(0);
            let free = if admissible { reported_free } else { 0 };
            let required_free = budget
                .required_free_bytes(self.config.reserve_floor_bytes, self.runtime_buffer_bytes);
            let recovery_free = required_free.max(RUNTIME_RECOVERY_BUFFER_BYTES);
            if free >= recovery_free {
                self.pressure_constrained = false;
            }
            if free >= required_free {
                break;
            }
            self.pressure_constrained = true;
            if !self.chunks.is_empty() {
                let outcome = self.evict_coldest_chunk_with_release();
                physical_released = physical_released.saturating_add(
                    super::reserve_mode::confirmed_physical_release(
                        outcome.logical_evicted,
                        outcome.physical_bytes_released,
                    ),
                );
                if outcome.logical_evicted {
                    continue;
                }
            }
            // A process-scoped codec can survive a dip in the admission cushion.
            if self.device_codec_reservation != 0 && self.slab_bridge.is_some() {
                let hard_abort_floor =
                    budget.required_free_bytes(self.config.reserve_floor_bytes, 0);
                if free < hard_abort_floor {
                    let worker_pid = std::process::id();
                    let observed_at_unix_ms = unix_time_ms();
                    let _ = writeln!(
                        std::io::stderr().lock(),
                        "[ramsharedd] GPU cache hard-reserve refusal worker_pid={worker_pid} observed_at_unix_ms={observed_at_unix_ms} budget_admissible={admissible} reported_free_bytes={reported_free} effective_free_bytes={free} hard_floor_bytes={hard_abort_floor}"
                    );
                    return Err(VramError::Busy);
                }
                break;
            }
            let outcome = self.evict_coldest_compressed_extent_with_release();
            physical_released =
                physical_released.saturating_add(super::reserve_mode::confirmed_physical_release(
                    outcome.logical_evicted,
                    outcome.physical_bytes_released,
                ));
            if !outcome.logical_evicted {
                // Drop idle codec workspace once all compressed extents are gone.
                if self.compressed.entries.is_empty()
                    && let Some(ws) = self.codec_workspace.take()
                {
                    physical_released = physical_released.saturating_add(ws.len() as u64);
                    drop(ws);
                    continue;
                }
                break;
            }
        }
        Ok(physical_released)
    }
}
