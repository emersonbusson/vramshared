// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-block/src/gpu_cache_worker/slab_pages.rs
//! Page-indexed normal I/O over the device slab codec.
use super::*;
use ramshared_vram::device_codec::{CodecError, MAX_BATCH_PAGES, PAGE_BYTES, PageDecodeStatus};

impl<'p, P: VramProvider + 'p> GpuCacheWorker<'p, P> {
    pub(super) fn prune_device_frames(&mut self, frames: &[u32]) {
        let mut invalidated_tickets = Vec::new();
        {
            let Some(bridge) = self.slab_bridge.as_ref() else {
                return;
            };
            for &frame in frames {
                let keys: Vec<_> = self
                    .slab_frame_pages
                    .range((frame, 0)..=(frame, u64::MAX))
                    .copied()
                    .collect();
                for (_, page) in keys {
                    if self
                        .slab_pages
                        .get(&page)
                        .is_some_and(|ticket| bridge.pool().lookup(ticket).is_err())
                        && let Some(ticket) = self.slab_pages.remove(&page)
                    {
                        self.slab_frame_pages.remove(&(frame, page));
                        invalidated_tickets.push(ticket);
                    }
                }
            }
        }
        if let Some(bridge) = self.slab_bridge.as_mut() {
            for ticket in &invalidated_tickets {
                bridge.invalidate_codec_ticket(ticket);
            }
        }
        self.sync_device_host_metadata();
    }

    fn sync_device_host_metadata(&self) {
        if let (Some(guard), Some(bridge)) = (&self.host_metadata_guard, &self.slab_bridge) {
            let live = super::host_budget::live_worker_metadata_bytes(
                bridge.pool(),
                self.slab_pages.len(),
                self.slab_frame_pages.len(),
            );
            let _ = guard.update_usage(live);
        }
    }

    fn ensure_device_host_metadata_room(&mut self, incoming_pages: usize) -> bool {
        let extra =
            (incoming_pages as u64).saturating_mul(super::host_budget::LIVE_PAGE_METADATA_BYTES);
        loop {
            let (limit, projected) = {
                let Some(guard) = &self.host_metadata_guard else {
                    return true;
                };
                let Some(bridge) = &self.slab_bridge else {
                    return false;
                };
                let live = super::host_budget::live_worker_metadata_bytes(
                    bridge.pool(),
                    self.slab_pages.len(),
                    self.slab_frame_pages.len(),
                );
                (guard.limit_bytes(), live.saturating_add(extra))
            };
            if projected <= limit
                && self
                    .host_metadata_guard
                    .as_ref()
                    .is_some_and(|guard| guard.update_usage(projected))
            {
                return true;
            }
            let evicted = self
                .slab_bridge
                .as_mut()
                .and_then(|bridge| bridge.evict_coldest_frame());
            let Some(frame) = evicted else {
                return false;
            };
            self.prune_device_frames(&[frame]);
        }
    }
    pub(super) fn invalidate_device_pages(&mut self, start: u64, end: u64) {
        if start >= end {
            return;
        }
        let first = start / PAGE_BYTES as u64;
        let last = (end - 1) / PAGE_BYTES as u64;
        let keys: Vec<_> = self
            .slab_pages
            .range(first..=last)
            .map(|(&key, _)| key)
            .collect();
        for key in keys {
            if let Some(ticket) = self.slab_pages.remove(&key) {
                self.slab_frame_pages.remove(&(ticket.frame_idx, key));
                if let Some(bridge) = self.slab_bridge.as_mut() {
                    bridge.invalidate_ticket(&ticket);
                }
            }
        }
    }

    pub(super) fn write_device_pages(&mut self, offset: u64, data: &[u8]) -> bool {
        if self.device_codec_reservation == 0
            || !offset.is_multiple_of(PAGE_BYTES as u64)
            || !data.len().is_multiple_of(PAGE_BYTES)
            || data.is_empty()
        {
            return false;
        }
        let Some(end) = offset.checked_add(data.len() as u64) else {
            return false;
        };
        let batch_pages = data.len() / PAGE_BYTES;
        if !self.ensure_device_host_metadata_room(batch_pages.min(MAX_BATCH_PAGES)) {
            self.invalidate_device_pages(offset, end);
            return false;
        }
        if self.slab_page_scratch.len() < MAX_BATCH_PAGES {
            self.slab_page_scratch
                .resize(MAX_BATCH_PAGES, [0u8; PAGE_BYTES]);
        }
        for (batch, bytes) in data.chunks(MAX_BATCH_PAGES * PAGE_BYTES).enumerate() {
            let chunk_pages = bytes.as_chunks::<PAGE_BYTES>().0;
            let count = chunk_pages.len();
            self.slab_page_scratch[..count].copy_from_slice(chunk_pages);
            let mut tickets = [None; MAX_BATCH_PAGES];
            let (result, frames) = {
                let Some(bridge) = self.slab_bridge.as_mut() else {
                    return false;
                };
                bridge.begin_eviction_observation();
                let result =
                    bridge.compress_batch(&self.slab_page_scratch[..count], &mut tickets[..count]);
                (result, bridge.finish_eviction_observation())
            };
            // Examine only pages belonging to frames evicted in this batch.
            // This also runs on failure, since a failed batch can evict an
            // earlier clean frame before rolling back its own allocations.
            self.prune_device_frames(&frames);
            let Some(bridge) = self.slab_bridge.as_mut() else {
                return false;
            };
            if result.is_err()
                || tickets[..count].iter().any(|ticket| {
                    ticket
                        .as_ref()
                        .is_none_or(|ticket| bridge.pool().lookup(ticket).is_err())
                })
            {
                for ticket in tickets[..count].iter().flatten() {
                    bridge.invalidate_ticket(ticket);
                }
                if matches!(result, Err(CodecError::DeadlineExceeded)) {
                    self.compressed.note_codec_timeout();
                    self.disabled = true;
                }
                self.invalidate_device_pages(offset, end);
                return false;
            }
            let base = offset / PAGE_BYTES as u64 + (batch * MAX_BATCH_PAGES) as u64;
            for (index, ticket) in tickets[..count].iter().enumerate() {
                if let Some(ticket) = *ticket {
                    let page = base + index as u64;
                    if let Some(previous) = self.slab_pages.insert(page, ticket) {
                        self.slab_frame_pages.remove(&(previous.frame_idx, page));
                    }
                    self.slab_frame_pages.insert((ticket.frame_idx, page));
                }
            }
            self.sync_device_host_metadata();
        }
        true
    }

    pub(super) fn read_device_pages(&mut self, offset: u64, len: usize) -> Option<Vec<u8>> {
        if self.device_codec_reservation == 0
            || !offset.is_multiple_of(PAGE_BYTES as u64)
            || !len.is_multiple_of(PAGE_BYTES)
            || len == 0
        {
            return None;
        }
        let mut out = vec![0u8; len];
        self.read_device_pages_into(offset, &mut out).then_some(out)
    }

    /// Reads device-compressed pages directly into caller-owned bounded storage
    /// using fixed stack scratch arrays per batch (no per-read ticket vector).
    pub(super) fn read_device_pages_into(&mut self, offset: u64, dst: &mut [u8]) -> bool {
        if self.device_codec_reservation == 0
            || !offset.is_multiple_of(PAGE_BYTES as u64)
            || !dst.len().is_multiple_of(PAGE_BYTES)
            || dst.is_empty()
        {
            return false;
        }
        let total_pages = dst.len() / PAGE_BYTES;
        let first = offset / PAGE_BYTES as u64;
        for i in 0..total_pages {
            if !self.slab_pages.contains_key(&(first + i as u64)) {
                return false;
            }
        }
        if self.slab_page_scratch.len() < MAX_BATCH_PAGES {
            self.slab_page_scratch
                .resize(MAX_BATCH_PAGES, [0u8; PAGE_BYTES]);
        }
        let mut written = 0usize;
        let mut batch_start = 0usize;
        while batch_start < total_pages {
            let count = (total_pages - batch_start).min(MAX_BATCH_PAGES);
            let mut batch_tickets = Vec::with_capacity(count);
            for i in 0..count {
                let page_key = first + (batch_start + i) as u64;
                let Some(ticket) = self.slab_pages.get(&page_key).copied() else {
                    return false;
                };
                batch_tickets.push(ticket);
            }
            let mut status = [PageDecodeStatus::InvalidTicket; MAX_BATCH_PAGES];
            let recover_res = {
                let Some(bridge) = self.slab_bridge.as_mut() else {
                    return false;
                };
                bridge.recover_batch(
                    &batch_tickets,
                    &mut self.slab_page_scratch[..count],
                    &mut status[..count],
                    |_| Err("origin fallback required".into()),
                )
            };
            if let Err(error) = recover_res {
                if let Some(bridge) = self.slab_bridge.as_ref() {
                    for (index, ticket) in batch_tickets.iter().enumerate() {
                        if bridge.pool().lookup(ticket).is_err() {
                            let page = first + (batch_start + index) as u64;
                            self.slab_pages.remove(&page);
                            self.slab_frame_pages.remove(&(ticket.frame_idx, page));
                        }
                    }
                }
                if matches!(error, CodecError::DeadlineExceeded) {
                    self.compressed.note_codec_timeout();
                    self.disabled = true;
                }
                return false;
            }
            if status[..count].iter().any(|s| *s != PageDecodeStatus::Ok) {
                return false;
            }
            for page in &self.slab_page_scratch[..count] {
                dst[written..written + PAGE_BYTES].copy_from_slice(page);
                written += PAGE_BYTES;
            }
            batch_start += count;
        }
        true
    }
}
