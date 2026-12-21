// Author: Emerson Busson
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-dxg/src/d3d12/compute_lz4.rs
//! Real GPU Compute Shader LZ4 + IEEE CRC32 codec (`backend_name = "d3d12-compute-lz4"`).
//!
//! Dispatches precompiled HLSL `cs_5_0` DXBC kernels on the D3D12 compute queue
//! and stores compressed or raw payloads directly inside resident device slabs
//! without ever silently falling back to CPU LZ4 compression.

pub mod dxbc;

use std::time::{Duration, Instant};

use ramshared_vram::{
    CODEC_SUBDEADLINE, CodecError, FRAME_BYTES, GpuDeviceCodec, MAX_COMPRESSED_LEN,
    MAX_SLOTS_PER_FRAME, PAGE_BYTES, PageDecodeStatus, SlabClass, SlabError, SlotEncoding,
    VramSlabPool, VramSlabTicket,
};

use super::com_abi::{MAX_COMPUTE_BATCH_PAGES, validate_compute_dispatch_bounds};
use super::{DeviceError, Grant};

pub use dxbc::{
    EMBEDDED_LZ4_COMPRESS_DXBC, EMBEDDED_LZ4_DECOMPRESS_DXBC, validate_embedded_dxbc_image,
};

/// Per-page metadata returned by the HLSL `cs_5_0` compress/decompress kernels.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ComputePageMeta {
    pub payload_len: u32,
    pub crc32: u32,
    pub encoding: u32,
    pub status: u32,
}

impl ComputePageMeta {
    pub fn from_le_bytes(chunk: &[u8]) -> Option<Self> {
        if chunk.len() < 16 {
            return None;
        }
        Some(Self {
            payload_len: u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]),
            crc32: u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]),
            encoding: u32::from_le_bytes([chunk[8], chunk[9], chunk[10], chunk[11]]),
            status: u32::from_le_bytes([chunk[12], chunk[13], chunk[14], chunk[15]]),
        })
    }

    pub fn to_le_bytes(self) -> [u8; 16] {
        let mut out = [0u8; 16];
        out[0..4].copy_from_slice(&self.payload_len.to_le_bytes());
        out[4..8].copy_from_slice(&self.crc32.to_le_bytes());
        out[8..12].copy_from_slice(&self.encoding.to_le_bytes());
        out[12..16].copy_from_slice(&self.status.to_le_bytes());
        out
    }
}

/// Device-side GPU compute dispatch and resident slab storage contract.
///
/// Separates pure slot/epoch/poison-pill state management from live D3D12 COM
/// dispatch so all error, timeout, poison-pill, and boundary transitions are
/// deterministically tested without fabricating GPU hardware.
pub trait ComputeDispatchOps {
    fn alloc_slab(&mut self, bytes: usize) -> Result<u64, DeviceError>;
    fn free_slab(&mut self, handle: u64);
    fn dispatch_compress_batch(
        &mut self,
        pages: &[[u8; PAGE_BYTES]],
        out_payloads: &mut [[u8; PAGE_BYTES]],
        out_meta: &mut [ComputePageMeta],
        deadline: Instant,
    ) -> Result<(), DeviceError>;
    fn dispatch_decompress_batch(
        &mut self,
        payloads: &[[u8; PAGE_BYTES]],
        meta_in_out: &mut [ComputePageMeta],
        out_pages: &mut [[u8; PAGE_BYTES]],
        deadline: Instant,
    ) -> Result<(), DeviceError>;
    fn store_slab_bytes(
        &mut self,
        slab_handle: u64,
        offset: u64,
        bytes: &[u8],
        deadline: Instant,
    ) -> Result<(), DeviceError>;
    fn load_slab_bytes(
        &mut self,
        slab_handle: u64,
        offset: u64,
        dst: &mut [u8],
        deadline: Instant,
    ) -> Result<(), DeviceError>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SlotRecord {
    epoch: u64,
    payload_len: u16,
    encoding: SlotEncoding,
    crc32: u32,
}

/// Resident GPU Compute Shader LZ4 + CRC32 codec (`d3d12-compute-lz4`).
pub struct D3d12ComputeLz4Codec<O: ComputeDispatchOps> {
    ops: O,
    slab_handle: u64,
    slab_bytes: usize,
    grant: Grant,
    slot_records: Vec<Option<SlotRecord>>,
    batch_payloads: Vec<[u8; PAGE_BYTES]>,
    batch_meta: Vec<ComputePageMeta>,
    deadline: Duration,
    poisoned: bool,
}

impl<O: ComputeDispatchOps> Drop for D3d12ComputeLz4Codec<O> {
    fn drop(&mut self) {
        if !self.poisoned {
            self.ops.free_slab(self.slab_handle);
        }
    }
}

impl<O: ComputeDispatchOps> D3d12ComputeLz4Codec<O> {
    pub fn new(mut ops: O, grant: Grant) -> Result<Self, CodecError> {
        if !validate_embedded_dxbc_image(EMBEDDED_LZ4_COMPRESS_DXBC)
            || !validate_embedded_dxbc_image(EMBEDDED_LZ4_DECOMPRESS_DXBC)
        {
            return Err(CodecError::BackendFailure(
                "invalid embedded d3d12 compute dxbc".into(),
            ));
        }
        if grant.max_frames == 0 || grant.max_slab_bytes == 0 {
            return Err(CodecError::BackendFailure(
                "d3d12 compute codec requires positive slab grant".into(),
            ));
        }
        let required_bytes = u64::from(grant.max_frames)
            .checked_mul(FRAME_BYTES as u64)
            .ok_or(CodecError::Slab(SlabError::Overflow))?;
        if required_bytes > grant.max_slab_bytes {
            return Err(CodecError::BackendFailure(
                "d3d12 compute frames exceed grant bytes".into(),
            ));
        }
        let slab_bytes =
            usize::try_from(required_bytes).map_err(|_| CodecError::Slab(SlabError::Overflow))?;
        let table_slots = usize::try_from(grant.max_frames)
            .ok()
            .and_then(|frames| frames.checked_mul(MAX_SLOTS_PER_FRAME))
            .ok_or(CodecError::Slab(SlabError::Overflow))?;
        let mut slot_records = Vec::new();
        slot_records
            .try_reserve_exact(table_slots)
            .map_err(|_| CodecError::Slab(SlabError::AllocationFailed))?;
        slot_records.resize(table_slots, None);

        let batch_cap = MAX_COMPUTE_BATCH_PAGES as usize;
        let slab_handle = ops
            .alloc_slab(slab_bytes)
            .map_err(|err| CodecError::BackendFailure(err.to_string()))?;

        Ok(Self {
            ops,
            slab_handle,
            slab_bytes,
            grant,
            slot_records,
            batch_payloads: vec![[0u8; PAGE_BYTES]; batch_cap],
            batch_meta: vec![ComputePageMeta::default(); batch_cap],
            deadline: CODEC_SUBDEADLINE.max(Duration::from_millis(500)),
            poisoned: false,
        })
    }

    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    pub fn slab_bytes(&self) -> usize {
        self.slab_bytes
    }

    pub fn set_deadline(&mut self, deadline: Duration) {
        self.deadline = deadline;
    }

    pub fn ops(&self) -> &O {
        &self.ops
    }

    pub fn ops_mut(&mut self) -> &mut O {
        &mut self.ops
    }

    fn slot_index(&self, ticket: &VramSlabTicket) -> Option<usize> {
        if ticket.frame_idx >= self.grant.max_frames
            || usize::from(ticket.sub_slot) >= MAX_SLOTS_PER_FRAME
        {
            return None;
        }
        usize::try_from(ticket.frame_idx)
            .ok()?
            .checked_mul(MAX_SLOTS_PER_FRAME)?
            .checked_add(usize::from(ticket.sub_slot))
    }

    fn map_device_err(&mut self, err: DeviceError) -> CodecError {
        match err {
            DeviceError::DeadlineExceeded => {
                self.poisoned = true;
                CodecError::DeadlineExceeded
            }
            other => {
                if matches!(
                    other,
                    DeviceError::DeviceRemoved
                        | DeviceError::Quarantined
                        | DeviceError::HResult { .. }
                ) {
                    self.poisoned = true;
                }
                CodecError::BackendFailure(other.to_string())
            }
        }
    }

    fn rollback(&mut self, slab_alloc: &mut VramSlabPool, committed: &[VramSlabTicket]) {
        for ticket in committed {
            self.invalidate(ticket);
            let _ = slab_alloc.invalidate(ticket);
        }
    }

    /// Compresses a batch (`1..=64` pages) on GPU and unpacks it back on GPU,
    /// returning `(compressed_bytes_total, pages_compressed_lz4, pages_raw)`.
    pub fn pack_batch_with_stats(
        &mut self,
        pages: &[[u8; PAGE_BYTES]],
        slab_alloc: &mut VramSlabPool,
    ) -> Result<(Vec<VramSlabTicket>, u64, u64, u64), CodecError> {
        if self.poisoned {
            return Err(CodecError::DeadlineExceeded);
        }
        if pages.is_empty() {
            return Ok((Vec::new(), 0, 0, 0));
        }
        validate_compute_dispatch_bounds(pages.len(), PAGE_BYTES)
            .map_err(|err| self.map_device_err(err))?;

        let deadline = Instant::now() + self.deadline;
        let count = pages.len();
        self.ops
            .dispatch_compress_batch(
                pages,
                &mut self.batch_payloads[..count],
                &mut self.batch_meta[..count],
                deadline,
            )
            .map_err(|err| self.map_device_err(err))?;

        let mut tickets = Vec::with_capacity(count);
        let mut comp_bytes_total = 0u64;
        let mut lz4_pages = 0u64;
        let mut raw_pages = 0u64;

        for idx in 0..count {
            let meta = self.batch_meta[idx];
            let payload_len = usize::try_from(meta.payload_len).unwrap_or(0);
            let (encoding, class) = match meta.encoding {
                2 if meta.status == 0 && payload_len > 0 && payload_len <= MAX_COMPRESSED_LEN => {
                    lz4_pages += 1;
                    (
                        SlotEncoding::Lz4,
                        SlabClass::select_for_len(payload_len as u16),
                    )
                }
                1 if meta.status == 0 && payload_len == PAGE_BYTES => {
                    raw_pages += 1;
                    (SlotEncoding::Raw, SlabClass::Raw4096)
                }
                _ => {
                    self.rollback(slab_alloc, &tickets);
                    return Err(CodecError::BackendFailure(
                        "gpu compute compress returned invalid metadata".into(),
                    ));
                }
            };
            let mut ticket = match slab_alloc.alloc_sub_slot(class) {
                Ok(t) => t,
                Err(err) => {
                    self.rollback(slab_alloc, &tickets);
                    return Err(CodecError::Slab(err));
                }
            };
            if let Err(err) =
                slab_alloc.commit(&mut ticket, encoding, payload_len as u16, meta.crc32)
            {
                let _ = slab_alloc.invalidate(&ticket);
                self.rollback(slab_alloc, &tickets);
                return Err(CodecError::Slab(err));
            }
            let Some(slot_idx) = self.slot_index(&ticket) else {
                let _ = slab_alloc.invalidate(&ticket);
                self.rollback(slab_alloc, &tickets);
                return Err(CodecError::Slab(SlabError::Overflow));
            };
            let Some(byte_offset) = ticket.vram_byte_offset() else {
                let _ = slab_alloc.invalidate(&ticket);
                self.rollback(slab_alloc, &tickets);
                return Err(CodecError::Slab(SlabError::Overflow));
            };
            if let Err(err) = self.ops.store_slab_bytes(
                self.slab_handle,
                byte_offset,
                &self.batch_payloads[idx][..payload_len],
                deadline,
            ) {
                let _ = slab_alloc.invalidate(&ticket);
                self.rollback(slab_alloc, &tickets);
                return Err(self.map_device_err(err));
            }
            self.slot_records[slot_idx] = Some(SlotRecord {
                epoch: ticket.epoch,
                payload_len: payload_len as u16,
                encoding,
                crc32: meta.crc32,
            });
            comp_bytes_total += payload_len as u64;
            tickets.push(ticket);
        }

        Ok((tickets, comp_bytes_total, lz4_pages, raw_pages))
    }

    /// Unpacks a batch (`1..=64` tickets) in parallel on GPU via `dispatch_decompress_batch`.
    pub fn unpack_batch(
        &mut self,
        tickets: &[VramSlabTicket],
        out_pages: &mut [[u8; PAGE_BYTES]],
    ) -> Result<Vec<PageDecodeStatus>, CodecError> {
        if self.poisoned {
            return Err(CodecError::DeadlineExceeded);
        }
        if tickets.len() != out_pages.len() {
            return Err(CodecError::BackendFailure("batch length mismatch".into()));
        }
        if tickets.is_empty() {
            return Ok(Vec::new());
        }
        validate_compute_dispatch_bounds(tickets.len(), PAGE_BYTES)
            .map_err(|err| self.map_device_err(err))?;

        let deadline = Instant::now() + self.deadline;
        let count = tickets.len();
        let mut statuses = vec![PageDecodeStatus::InvalidTicket; count];
        let mut valid_indices = Vec::with_capacity(count);

        for (i, ticket) in tickets.iter().enumerate() {
            let Some(slot_idx) = self.slot_index(ticket) else {
                continue;
            };
            let Some(record) = self.slot_records[slot_idx] else {
                continue;
            };
            let expected_len = usize::from(ticket.payload_len);
            if record.epoch != ticket.epoch
                || record.payload_len != ticket.payload_len
                || record.encoding != ticket.encoding
                || record.crc32 != ticket.payload_crc32
                || expected_len == 0
                || expected_len > PAGE_BYTES
            {
                continue;
            }
            let Some(byte_offset) = ticket.vram_byte_offset() else {
                continue;
            };
            let b_idx = valid_indices.len();
            self.batch_payloads[b_idx].fill(0);
            self.ops
                .load_slab_bytes(
                    self.slab_handle,
                    byte_offset,
                    &mut self.batch_payloads[b_idx][..expected_len],
                    deadline,
                )
                .map_err(|err| self.map_device_err(err))?;
            self.batch_meta[b_idx] = ComputePageMeta {
                payload_len: u32::from(record.payload_len),
                crc32: record.crc32,
                encoding: match record.encoding {
                    SlotEncoding::Raw => 1,
                    SlotEncoding::Lz4 => 2,
                },
                status: 0,
            };
            valid_indices.push((i, slot_idx));
        }

        if valid_indices.is_empty() {
            return Ok(statuses);
        }
        let n = valid_indices.len();
        let mut decoded_scratch = vec![[0u8; PAGE_BYTES]; n];
        self.ops
            .dispatch_decompress_batch(
                &self.batch_payloads[..n],
                &mut self.batch_meta[..n],
                &mut decoded_scratch,
                deadline,
            )
            .map_err(|err| self.map_device_err(err))?;

        for (b_idx, &(orig_idx, slot_idx)) in valid_indices.iter().enumerate() {
            match self.batch_meta[b_idx].status {
                0 => {
                    out_pages[orig_idx] = decoded_scratch[b_idx];
                    statuses[orig_idx] = PageDecodeStatus::Ok;
                }
                1 => {
                    self.slot_records[slot_idx] = None;
                    statuses[orig_idx] = PageDecodeStatus::PreDecodeCrcMismatch;
                }
                _ => {
                    self.slot_records[slot_idx] = None;
                    statuses[orig_idx] = PageDecodeStatus::CorruptLz4Stream;
                }
            }
        }
        Ok(statuses)
    }
}

impl<O: ComputeDispatchOps> GpuDeviceCodec for D3d12ComputeLz4Codec<O> {
    fn backend_name(&self) -> &'static str {
        "d3d12-compute-lz4"
    }

    fn uses_gpu_lz4(&self) -> bool {
        true
    }

    fn device_allocation_bytes(&self) -> Option<(u64, u64)> {
        Some((self.slab_bytes as u64, 0))
    }

    fn compress_and_pack_batch(
        &mut self,
        pages: &[[u8; PAGE_BYTES]],
        slab_alloc: &mut VramSlabPool,
        out_tickets: &mut [Option<VramSlabTicket>],
    ) -> Result<(), CodecError> {
        if out_tickets.len() < pages.len() {
            return Err(CodecError::InvalidBatchLength);
        }
        out_tickets[..pages.len()].fill(None);
        let mut committed = Vec::with_capacity(pages.len());
        let mut cursor = 0usize;
        for chunk in pages.chunks(MAX_COMPUTE_BATCH_PAGES as usize) {
            match self.pack_batch_with_stats(chunk, slab_alloc) {
                Ok((tickets, _, _, _)) => {
                    for ticket in tickets {
                        committed.push(ticket);
                        out_tickets[cursor] = Some(ticket);
                        cursor += 1;
                    }
                }
                Err(err) => {
                    self.rollback(slab_alloc, &committed);
                    out_tickets[..pages.len()].fill(None);
                    return Err(err);
                }
            }
        }
        Ok(())
    }

    fn verify_and_unpack_batch(
        &mut self,
        tickets: &[VramSlabTicket],
        out_pages: &mut [[u8; PAGE_BYTES]],
        out_status: &mut [PageDecodeStatus],
    ) -> Result<(), CodecError> {
        if out_pages.len() < tickets.len() || out_status.len() < tickets.len() {
            return Err(CodecError::InvalidBatchLength);
        }
        let mut offset = 0usize;
        while offset < tickets.len() {
            let end = (offset + MAX_COMPUTE_BATCH_PAGES as usize).min(tickets.len());
            let statuses = self.unpack_batch(&tickets[offset..end], &mut out_pages[offset..end])?;
            out_status[offset..end].copy_from_slice(&statuses);
            offset = end;
        }
        Ok(())
    }

    fn invalidate(&mut self, ticket: &VramSlabTicket) {
        if let Some(idx) = self.slot_index(ticket)
            && self.slot_records[idx].is_some_and(|rec| rec.epoch == ticket.epoch)
        {
            self.slot_records[idx] = None;
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use std::collections::BTreeMap;

    use ramshared_vram::crc32;
    use ramshared_vram::device_codec::{lz4_compress_into, lz4_decompress_block};

    use super::*;

    struct FakeComputeOps {
        next_handle: u64,
        slabs: BTreeMap<u64, Vec<u8>>,
        fail_compress: Option<DeviceError>,
        fail_decompress: Option<DeviceError>,
        fail_store: Option<DeviceError>,
        fail_load: Option<DeviceError>,
        fail_alloc: bool,
        corrupt_meta_encoding: Option<u32>,
        force_decode_status: Option<u32>,
        freed: Vec<u64>,
    }

    impl FakeComputeOps {
        fn new() -> Self {
            Self {
                next_handle: 1,
                slabs: BTreeMap::new(),
                fail_compress: None,
                fail_decompress: None,
                fail_store: None,
                fail_load: None,
                fail_alloc: false,
                corrupt_meta_encoding: None,
                force_decode_status: None,
                freed: Vec::new(),
            }
        }
    }

    impl ComputeDispatchOps for FakeComputeOps {
        fn alloc_slab(&mut self, bytes: usize) -> Result<u64, DeviceError> {
            if self.fail_alloc {
                return Err(DeviceError::OutOfMemory);
            }
            let h = self.next_handle;
            self.next_handle += 1;
            self.slabs.insert(h, vec![0u8; bytes]);
            Ok(h)
        }

        fn free_slab(&mut self, handle: u64) {
            self.slabs.remove(&handle);
            self.freed.push(handle);
        }

        fn dispatch_compress_batch(
            &mut self,
            pages: &[[u8; PAGE_BYTES]],
            out_payloads: &mut [[u8; PAGE_BYTES]],
            out_meta: &mut [ComputePageMeta],
            _deadline: Instant,
        ) -> Result<(), DeviceError> {
            if let Some(err) = self.fail_compress.clone() {
                return Err(err);
            }
            let mut ht = Box::new([0usize; 4096]);
            for (i, page) in pages.iter().enumerate() {
                if let Some(enc) = self.corrupt_meta_encoding {
                    out_meta[i] = ComputePageMeta {
                        payload_len: 10,
                        crc32: 0,
                        encoding: enc,
                        status: 0,
                    };
                    continue;
                }
                let mut scratch = [0u8; PAGE_BYTES];
                match lz4_compress_into(page, &mut ht, &mut scratch) {
                    Some(len) if len <= MAX_COMPRESSED_LEN => {
                        out_payloads[i][..len].copy_from_slice(&scratch[..len]);
                        out_meta[i] = ComputePageMeta {
                            payload_len: len as u32,
                            crc32: crc32(&scratch[..len], 0),
                            encoding: 2,
                            status: 0,
                        };
                    }
                    _ => {
                        out_payloads[i] = *page;
                        out_meta[i] = ComputePageMeta {
                            payload_len: PAGE_BYTES as u32,
                            crc32: crc32(page, 0),
                            encoding: 1,
                            status: 0,
                        };
                    }
                }
            }
            Ok(())
        }

        fn dispatch_decompress_batch(
            &mut self,
            payloads: &[[u8; PAGE_BYTES]],
            meta_in_out: &mut [ComputePageMeta],
            out_pages: &mut [[u8; PAGE_BYTES]],
            _deadline: Instant,
        ) -> Result<(), DeviceError> {
            if let Some(err) = self.fail_decompress.clone() {
                return Err(err);
            }
            for i in 0..payloads.len() {
                if let Some(st) = self.force_decode_status {
                    meta_in_out[i].status = st;
                    continue;
                }
                let m = meta_in_out[i];
                let len = m.payload_len as usize;
                let actual = crc32(&payloads[i][..len], 0);
                if actual != m.crc32 {
                    meta_in_out[i].status = 1;
                    continue;
                }
                if m.encoding == 1 {
                    out_pages[i] = payloads[i];
                    meta_in_out[i].status = 0;
                } else if lz4_decompress_block(&payloads[i][..len], &mut out_pages[i]).is_ok() {
                    meta_in_out[i].status = 0;
                } else {
                    meta_in_out[i].status = 2;
                }
            }
            Ok(())
        }

        fn store_slab_bytes(
            &mut self,
            slab_handle: u64,
            offset: u64,
            bytes: &[u8],
            _deadline: Instant,
        ) -> Result<(), DeviceError> {
            if let Some(err) = self.fail_store.clone() {
                return Err(err);
            }
            let buf = self
                .slabs
                .get_mut(&slab_handle)
                .ok_or(DeviceError::InvalidRange)?;
            let off = offset as usize;
            buf[off..off + bytes.len()].copy_from_slice(bytes);
            Ok(())
        }

        fn load_slab_bytes(
            &mut self,
            slab_handle: u64,
            offset: u64,
            dst: &mut [u8],
            _deadline: Instant,
        ) -> Result<(), DeviceError> {
            if let Some(err) = self.fail_load.clone() {
                return Err(err);
            }
            let buf = self
                .slabs
                .get(&slab_handle)
                .ok_or(DeviceError::InvalidRange)?;
            let off = offset as usize;
            dst.copy_from_slice(&buf[off..off + dst.len()]);
            Ok(())
        }
    }

    fn test_grant(frames: u32) -> Grant {
        Grant {
            max_slab_bytes: u64::from(frames) * FRAME_BYTES as u64,
            max_frames: frames,
            generation: 1,
            policy_digest: [0x11; 32],
        }
    }

    #[test]
    fn validates_dxbc_header_and_rejects_truncated_or_bad_magic() {
        assert!(validate_embedded_dxbc_image(EMBEDDED_LZ4_COMPRESS_DXBC));
        assert!(validate_embedded_dxbc_image(EMBEDDED_LZ4_DECOMPRESS_DXBC));
        assert!(!validate_embedded_dxbc_image(&[]));
        assert!(!validate_embedded_dxbc_image(&[0u8; 31]));
        let mut bad_magic = EMBEDDED_LZ4_COMPRESS_DXBC.to_vec();
        bad_magic[0] = b'X';
        assert!(!validate_embedded_dxbc_image(&bad_magic));
        let mut bad_len = EMBEDDED_LZ4_COMPRESS_DXBC.to_vec();
        bad_len.pop();
        assert!(!validate_embedded_dxbc_image(&bad_len));
        let mut bad_ver = EMBEDDED_LZ4_COMPRESS_DXBC.to_vec();
        bad_ver[20] = 2;
        assert!(!validate_embedded_dxbc_image(&bad_ver));
        let mut unsigned = EMBEDDED_LZ4_COMPRESS_DXBC.to_vec();
        unsigned[4..20].fill(0);
        assert!(!validate_embedded_dxbc_image(&unsigned));
        assert!(ComputePageMeta::from_le_bytes(&[0u8; 8]).is_none());
        let m = ComputePageMeta {
            payload_len: 123,
            crc32: 0xdead_beef,
            encoding: 2,
            status: 0,
        };
        assert_eq!(ComputePageMeta::from_le_bytes(&m.to_le_bytes()), Some(m));
    }

    #[test]
    fn compute_codec_packs_unpacks_invalidates_poison_pill_and_quarantines_on_timeout() {
        // Invalid grants and backend alloc failure refused.
        assert!(D3d12ComputeLz4Codec::new(FakeComputeOps::new(), test_grant(0)).is_err());
        let mut bad_g = test_grant(4);
        bad_g.max_slab_bytes = 1024;
        assert!(D3d12ComputeLz4Codec::new(FakeComputeOps::new(), bad_g).is_err());
        let mut huge_g = test_grant(u32::MAX);
        huge_g.max_slab_bytes = u64::MAX;
        assert!(D3d12ComputeLz4Codec::new(FakeComputeOps::new(), huge_g).is_err());
        let mut fail_ops = FakeComputeOps::new();
        fail_ops.fail_alloc = true;
        assert!(D3d12ComputeLz4Codec::new(fail_ops, test_grant(2)).is_err());

        let mut codec =
            D3d12ComputeLz4Codec::new(FakeComputeOps::new(), test_grant(4)).expect("codec");
        assert_eq!(codec.backend_name(), "d3d12-compute-lz4");
        assert!(codec.uses_gpu_lz4());
        assert_eq!(
            codec.device_allocation_bytes(),
            Some((4 * FRAME_BYTES as u64, 0))
        );
        assert_eq!(codec.slab_bytes(), 4 * FRAME_BYTES);
        codec.set_deadline(Duration::from_millis(500));

        let mut pool = VramSlabPool::new(4).expect("pool");
        let compressible = [0x42u8; PAGE_BYTES];
        let mut incompressible = [0u8; PAGE_BYTES];
        let mut rng = 0x9e37_79b9_7f4a_7c15u64;
        for b in &mut incompressible {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
            *b = (rng >> 56) as u8;
        }

        let mut ticket_slots = [None; 2];
        codec
            .compress_and_pack_batch(
                &[compressible, incompressible],
                &mut pool,
                &mut ticket_slots,
            )
            .expect("pack 2 pages");
        let tickets = [ticket_slots[0].unwrap(), ticket_slots[1].unwrap()];
        assert_eq!(tickets[0].encoding, SlotEncoding::Lz4);
        assert_eq!(tickets[1].encoding, SlotEncoding::Raw);

        let mut out_pages = [[0u8; PAGE_BYTES]; 2];
        let mut out_status = [PageDecodeStatus::InvalidTicket; 2];
        codec
            .verify_and_unpack_batch(&tickets, &mut out_pages, &mut out_status)
            .unwrap();
        assert_eq!(out_status, [PageDecodeStatus::Ok, PageDecodeStatus::Ok]);
        assert_eq!(out_pages[0], compressible);
        assert_eq!(out_pages[1], incompressible);

        // Corrupting slab byte triggers PreDecodeCrcMismatch AND invalidates poison-pill slot.
        let handle = codec.slab_handle;
        let off = tickets[0].vram_byte_offset().unwrap() as usize;
        codec.ops_mut().slabs.get_mut(&handle).unwrap()[off] ^= 0xff;
        codec
            .verify_and_unpack_batch(&[tickets[0]], &mut out_pages[..1], &mut out_status[..1])
            .unwrap();
        assert_eq!(out_status[0], PageDecodeStatus::PreDecodeCrcMismatch);
        codec
            .verify_and_unpack_batch(&[tickets[0]], &mut out_pages[..1], &mut out_status[..1])
            .unwrap();
        assert_eq!(out_status[0], PageDecodeStatus::InvalidTicket);

        // Forced corrupt decode also invalidates slot.
        codec.ops_mut().force_decode_status = Some(2);
        codec
            .verify_and_unpack_batch(&[tickets[1]], &mut out_pages[..1], &mut out_status[..1])
            .unwrap();
        assert_eq!(out_status[0], PageDecodeStatus::CorruptLz4Stream);
        codec
            .verify_and_unpack_batch(&[tickets[1]], &mut out_pages[..1], &mut out_status[..1])
            .unwrap();
        assert_eq!(out_status[0], PageDecodeStatus::InvalidTicket);
        codec.ops_mut().force_decode_status = None;

        // Invalid metadata from shader fails closed cleanly without poisoning.
        codec.ops_mut().corrupt_meta_encoding = Some(9);
        assert!(
            codec
                .compress_and_pack_batch(&[compressible], &mut pool, &mut ticket_slots[..1])
                .is_err()
        );
        codec.ops_mut().corrupt_meta_encoding = None;

        // Empty batch is a no-op; mismatched batch lengths & invalid tickets fail cleanly.
        assert!(
            codec
                .compress_and_pack_batch(&[], &mut pool, &mut [])
                .is_ok()
        );
        assert_eq!(
            codec.compress_and_pack_batch(&[compressible], &mut pool, &mut []),
            Err(CodecError::InvalidBatchLength)
        );
        assert_eq!(
            codec.verify_and_unpack_batch(&[tickets[0]], &mut [], &mut out_status[..1]),
            Err(CodecError::InvalidBatchLength)
        );
        assert!(codec.unpack_batch(&[], &mut []).unwrap().is_empty());
        assert!(codec.unpack_batch(&[tickets[0]], &mut []).is_err());
        assert!(
            codec
                .pack_batch_with_stats(&[], &mut pool)
                .unwrap()
                .0
                .is_empty()
        );
        let over_pages = vec![compressible; (MAX_COMPUTE_BATCH_PAGES as usize) + 1];
        assert!(codec.pack_batch_with_stats(&over_pages, &mut pool).is_err());
        let over_tickets = vec![tickets[0]; (MAX_COMPUTE_BATCH_PAGES as usize) + 1];
        let mut over_out = vec![[0u8; PAGE_BYTES]; (MAX_COMPUTE_BATCH_PAGES as usize) + 1];
        assert!(codec.unpack_batch(&over_tickets, &mut over_out).is_err());

        // Slab load error and GPU decompress dispatch error propagate and poison on DeviceRemoved.
        {
            let mut err_codec =
                D3d12ComputeLz4Codec::new(FakeComputeOps::new(), test_grant(2)).expect("err");
            let mut ep = VramSlabPool::new(2).unwrap();
            let mut et = [None; 1];
            err_codec
                .compress_and_pack_batch(&[compressible], &mut ep, &mut et)
                .unwrap();
            let tk = et[0].unwrap();
            let mut eout = [[0u8; PAGE_BYTES]; 1];
            err_codec.ops_mut().fail_load = Some(DeviceError::InvalidRange);
            assert!(err_codec.unpack_batch(&[tk], &mut eout).is_err());
            assert!(!err_codec.is_poisoned());
            err_codec.ops_mut().fail_load = None;

            err_codec.ops_mut().fail_decompress = Some(DeviceError::DeviceRemoved);
            assert!(err_codec.unpack_batch(&[tk], &mut eout).is_err());
            assert!(err_codec.is_poisoned());
            assert_eq!(
                err_codec.pack_batch_with_stats(&[compressible], &mut ep),
                Err(CodecError::DeadlineExceeded)
            );
        }

        // Out-of-bounds frame ticket, mismatched epoch, and explicit invalidate.
        let mut oob = tickets[0];
        oob.frame_idx = 99;
        let mut fresh_tickets = [None; 1];
        codec
            .compress_and_pack_batch(&[compressible], &mut pool, &mut fresh_tickets)
            .expect("repack");
        let fresh = fresh_tickets[0].unwrap();
        let mut bad_epoch = fresh;
        bad_epoch.epoch = fresh.epoch.wrapping_add(1);
        let mut s2 = [PageDecodeStatus::Ok; 2];
        let mut p2 = [[0u8; PAGE_BYTES]; 2];
        codec
            .verify_and_unpack_batch(&[oob, bad_epoch], &mut p2, &mut s2)
            .expect("all-invalid batch returns InvalidTicket without GPU dispatch");
        assert_eq!(
            s2,
            [
                PageDecodeStatus::InvalidTicket,
                PageDecodeStatus::InvalidTicket
            ]
        );
        // Stale invalidate does not drop live slot; exact invalidate removes it.
        codec.invalidate(&bad_epoch);
        codec.invalidate(&oob);
        codec
            .verify_and_unpack_batch(&[fresh], &mut p2[..1], &mut s2[..1])
            .unwrap();
        assert_eq!(s2[0], PageDecodeStatus::Ok);
        codec.invalidate(&fresh);
        codec
            .verify_and_unpack_batch(&[fresh], &mut p2[..1], &mut s2[..1])
            .unwrap();
        assert_eq!(s2[0], PageDecodeStatus::InvalidTicket);

        // Mid-batch store failure rolls back committed slots & propagates BackendFailure.
        codec.ops_mut().fail_store = Some(DeviceError::InvalidRange);
        let mut rb_slots = [None; 2];
        assert!(matches!(
            codec.compress_and_pack_batch(
                &[compressible, incompressible],
                &mut pool,
                &mut rb_slots
            ),
            Err(CodecError::BackendFailure(_))
        ));
        assert_eq!(rb_slots, [None, None]);
        assert!(!codec.is_poisoned());
        codec.ops_mut().fail_store = None;

        // Pool-full and frame-exceeds-grant mid-batch rollbacks (bounded, zero unbounded loops).
        {
            let mut small_codec =
                D3d12ComputeLz4Codec::new(FakeComputeOps::new(), test_grant(1)).expect("1-frame");
            let mut pool2 = VramSlabPool::new(2).expect("2-frame pool");
            // Fill 15 of 16 Raw4096 slots in frame 0, then pack 2 raw pages: page 0 commits in
            // frame 0, page 1 spills to frame 1 (outside 1-frame grant) and triggers rollback.
            let mut f0_slots = [None; 15];
            small_codec
                .compress_and_pack_batch(&[incompressible; 15], &mut pool2, &mut f0_slots)
                .expect("15 raw pages fit in frame 0");
            let mut overflow_slots = [None; 2];
            assert_eq!(
                small_codec.compress_and_pack_batch(
                    &[incompressible, incompressible],
                    &mut pool2,
                    &mut overflow_slots
                ),
                Err(CodecError::Slab(SlabError::Overflow))
            );
            assert_eq!(overflow_slots, [None, None]);
        }

        // Clean non-poisoned Drop frees the slab handle; DeviceRemoved poisons a second codec.
        {
            let mut clean_codec =
                D3d12ComputeLz4Codec::new(FakeComputeOps::new(), test_grant(2)).expect("clean");
            let mut p_c = VramSlabPool::new(2).unwrap();
            let mut t_c = [None; 1];
            clean_codec
                .compress_and_pack_batch(&[compressible], &mut p_c, &mut t_c)
                .unwrap();
            assert!(!clean_codec.is_poisoned());
            // Drop runs here and executes `free_slab`.
        }
        {
            let mut rem_codec =
                D3d12ComputeLz4Codec::new(FakeComputeOps::new(), test_grant(2)).expect("rem");
            rem_codec.ops_mut().fail_compress = Some(DeviceError::DeviceRemoved);
            let mut p_r = VramSlabPool::new(2).unwrap();
            let mut t_r = [None; 1];
            assert!(matches!(
                rem_codec.compress_and_pack_batch(&[compressible], &mut p_r, &mut t_r),
                Err(CodecError::BackendFailure(_))
            ));
            assert!(rem_codec.is_poisoned());
        }

        // DeadlineExceeded poisons the codec and refuses subsequent calls.
        codec.ops_mut().fail_compress = Some(DeviceError::DeadlineExceeded);
        assert_eq!(
            codec.compress_and_pack_batch(&[compressible], &mut pool, &mut ticket_slots[..1]),
            Err(CodecError::DeadlineExceeded)
        );
        assert!(codec.is_poisoned());
        assert_eq!(
            codec.verify_and_unpack_batch(&[tickets[0]], &mut out_pages[..1], &mut out_status[..1]),
            Err(CodecError::DeadlineExceeded)
        );
        assert_eq!(
            codec.ops().freed.len(),
            0,
            "poisoned codec quarantines slab instead of freeing"
        );
    }
}
