// SPDX-License-Identifier: MIT
// Copyright (c) 2024-2026 Emerson Busson. All rights reserved.
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-block/src/gpu_cache_worker/compressed_codec/store.rs
//! Optional compressed extent index and fault/timeout triage counters.

use crate::compressed_cache::{CacheEntry, MAX_EXTENT_LEN, VramSpanAllocator};
use ramshared_vram::device_codec::CodecError;

pub(super) fn codec_error_text(error: &CodecError) -> String {
    match error {
        CodecError::BackendFailure(detail) => detail.clone(),
        other => format!("{other:?}"),
    }
}

/// Optional compressed extent index: empty when disabled; faults never touch raw.
pub(in crate::gpu_cache_worker) struct CompressedStore {
    pub(in crate::gpu_cache_worker) entries: Vec<CacheEntry>,
    pub(in crate::gpu_cache_worker) allocator: VramSpanAllocator,
    pub(super) max_entry_len: u64,
    generation: u64,
    pub(super) codec_faults: u64,
    pub(super) codec_integrity_errors: u64,
    pub(super) codec_decode_errors: u64,
    pub(super) codec_timeouts: u64,
    /// Non-zero count asserted by `worker_teardown_waits_for_codec_completion` before drop.
    pub(super) completed_ops: u64,
    /// Set while one codec operation is in flight.
    pub(super) in_flight: bool,
}

impl CompressedStore {
    pub(in crate::gpu_cache_worker) fn new(physical_target_bytes: u64) -> Self {
        Self {
            entries: Vec::new(),
            allocator: VramSpanAllocator::new(physical_target_bytes),
            max_entry_len: MAX_EXTENT_LEN as u64,
            generation: 0,
            codec_faults: 0,
            codec_integrity_errors: 0,
            codec_decode_errors: 0,
            codec_timeouts: 0,
            completed_ops: 0,
            in_flight: false,
        }
    }

    pub(super) fn next_generation(&mut self) -> u64 {
        self.generation = self.generation.saturating_add(1);
        self.generation
    }

    /// Record a codec-only fault. The raw cache keeps serving.
    ///
    /// The typed counters feed the telemetry envelope; `codec_faults`
    /// stays the aggregate so existing triage callers keep working.
    pub(super) fn note_codec_fault(&mut self) {
        self.codec_faults = self.codec_faults.saturating_add(1);
        self.in_flight = false;
    }

    /// Record a checksum refusal before decode.
    pub(super) fn note_integrity_error(&mut self) {
        self.codec_integrity_errors = self.codec_integrity_errors.saturating_add(1);
        self.note_codec_fault();
    }

    /// A decode/encode step failed without being a checksum or timeout.
    pub(in crate::gpu_cache_worker) fn note_decode_error(&mut self) {
        self.codec_decode_errors = self.codec_decode_errors.saturating_add(1);
        self.note_codec_fault();
    }

    /// Record a codec sub-deadline expiration.
    pub(in crate::gpu_cache_worker) fn note_codec_timeout(&mut self) {
        self.codec_timeouts = self.codec_timeouts.saturating_add(1);
        self.note_codec_fault();
    }

    pub(super) fn note_codec_completion(&mut self) {
        self.completed_ops = self.completed_ops.saturating_add(1);
        self.in_flight = false;
    }
}
