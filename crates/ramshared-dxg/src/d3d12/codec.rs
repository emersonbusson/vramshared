// Author: Emerson Busson
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-dxg/src/d3d12/codec.rs
//! Single-thread D3D12 VRAM storage + CPU LZ4 `GpuDeviceCodec`.
//!
//! Stores compressed or raw payloads strictly inside the allocated D3D12
//! default buffer (no host shadow payload), using preallocated fixed scratch
//! buffers (`<= 64 KiB`) and a fixed slot-epoch table.

use std::time::{Duration, Instant};

use ramshared_vram::device_codec::{lz4_compress_into, lz4_decompress_block};
use ramshared_vram::{
    CODEC_SUBDEADLINE, CodecError, FRAME_BYTES, GpuDeviceCodec, MAX_BATCH_PAGES,
    MAX_COMPRESSED_LEN, MAX_SLOTS_PER_FRAME, PAGE_BYTES, PageDecodeStatus, SlabClass, SlabError,
    SlotEncoding, VramMemory, VramProvider, VramSlabPool, VramSlabTicket, crc32,
};

use super::provider::{D3D12VramMemory, D3D12VramProvider};
use super::{DeviceError, Grant};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SlotRecord {
    epoch: u64,
    payload_len: u16,
}

/// CPU-LZ4 + D3D12 Copy-Queue VRAM codec (`backend_name = "d3d12-copy-lz4"`).
pub struct D3d12VramLz4Codec<'p> {
    slab: D3D12VramMemory<'p>,
    grant: Grant,
    lz4_table: Box<[usize; 4096]>,
    encode_scratch: [u8; PAGE_BYTES],
    read_scratch: [u8; PAGE_BYTES],
    slot_records: Vec<Option<SlotRecord>>,
    deadline: Duration,
    poisoned: bool,
}

impl<'p> D3d12VramLz4Codec<'p> {
    /// Allocates the device slab backing and fixed scratch tables under `grant`.
    pub fn new(provider: &'p D3D12VramProvider, grant: Grant) -> Result<Self, CodecError> {
        if grant.max_frames == 0 || grant.max_slab_bytes == 0 {
            return Err(CodecError::BackendFailure(
                "d3d12 codec requires positive slab grant".into(),
            ));
        }
        let required_bytes = u64::from(grant.max_frames)
            .checked_mul(FRAME_BYTES as u64)
            .ok_or(CodecError::Slab(SlabError::Overflow))?;
        if required_bytes > grant.max_slab_bytes {
            return Err(CodecError::BackendFailure(
                "d3d12 codec frames exceed grant bytes".into(),
            ));
        }
        let slab_len =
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
        let slab = provider
            .alloc(slab_len)
            .map_err(|err| CodecError::BackendFailure(err.to_string()))?;
        Ok(Self {
            slab,
            grant,
            lz4_table: Box::new([0usize; 4096]),
            encode_scratch: [0u8; PAGE_BYTES],
            read_scratch: [0u8; PAGE_BYTES],
            slot_records,
            deadline: CODEC_SUBDEADLINE,
            poisoned: false,
        })
    }

    pub fn grant(&self) -> Grant {
        self.grant
    }

    pub fn is_poisoned(&self) -> bool {
        self.poisoned || self.slab.is_quarantined()
    }

    pub fn set_deadline(&mut self, deadline: Duration) {
        self.deadline = deadline;
    }

    pub fn wipe_slab(&mut self) -> Result<(), DeviceError> {
        let deadline = Instant::now() + self.deadline;
        self.slot_records.fill(None);
        let res = self.slab.zero_with_deadline(deadline);
        if res.is_err() {
            self.poisoned = true;
        }
        res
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

    fn pack_one_page(
        &mut self,
        page: &[u8; PAGE_BYTES],
        slab_alloc: &mut VramSlabPool,
        deadline: Instant,
    ) -> Result<VramSlabTicket, CodecError> {
        if Instant::now() >= deadline {
            return Err(CodecError::DeadlineExceeded);
        }
        let (encoding, class, payload_len, payload_crc) =
            match lz4_compress_into(page, &mut self.lz4_table, &mut self.encode_scratch) {
                Some(len) if len <= MAX_COMPRESSED_LEN => (
                    SlotEncoding::Lz4,
                    SlabClass::select_for_len(len as u16),
                    len,
                    crc32(&self.encode_scratch[..len], 0),
                ),
                _ => (
                    SlotEncoding::Raw,
                    SlabClass::Raw4096,
                    PAGE_BYTES,
                    crc32(page, 0),
                ),
            };
        let mut ticket = slab_alloc.alloc_sub_slot(class).map_err(CodecError::Slab)?;
        let result = self.commit_and_upload_ticket(
            &mut ticket,
            page,
            encoding,
            payload_len,
            payload_crc,
            slab_alloc,
            deadline,
        );
        if result.is_err() {
            let _ = slab_alloc.invalidate(&ticket);
        }
        result.map(|()| ticket)
    }

    #[allow(clippy::too_many_arguments)]
    fn commit_and_upload_ticket(
        &mut self,
        ticket: &mut VramSlabTicket,
        page: &[u8; PAGE_BYTES],
        encoding: SlotEncoding,
        payload_len: usize,
        payload_crc: u32,
        slab_alloc: &mut VramSlabPool,
        deadline: Instant,
    ) -> Result<(), CodecError> {
        slab_alloc
            .commit(ticket, encoding, payload_len as u16, payload_crc)
            .map_err(CodecError::Slab)?;
        let slot_idx = self
            .slot_index(ticket)
            .ok_or_else(|| CodecError::BackendFailure("ticket frame exceeds d3d12 grant".into()))?;
        let offset = ticket
            .vram_byte_offset()
            .ok_or(CodecError::Slab(SlabError::Overflow))?;
        let payload_slice = if encoding == SlotEncoding::Lz4 {
            &self.encode_scratch[..payload_len]
        } else {
            page.as_slice()
        };
        if let Err(err) = self
            .slab
            .write_at_with_deadline(offset, payload_slice, deadline)
        {
            return Err(self.map_device_err(err));
        }
        self.slot_records[slot_idx] = Some(SlotRecord {
            epoch: ticket.epoch,
            payload_len: ticket.payload_len,
        });
        Ok(())
    }
}

impl GpuDeviceCodec for D3d12VramLz4Codec<'_> {
    fn backend_name(&self) -> &'static str {
        "d3d12-copy-lz4"
    }

    fn uses_gpu_lz4(&self) -> bool {
        false
    }

    fn device_allocation_bytes(&self) -> Option<(u64, u64)> {
        Some((self.slab.len() as u64, 0))
    }

    fn invalidate(&mut self, ticket: &VramSlabTicket) {
        let Some(idx) = self.slot_index(ticket) else {
            return;
        };
        if let Some(record) = self.slot_records.get(idx).and_then(|slot| *slot)
            && record.epoch == ticket.epoch
        {
            self.slot_records[idx] = None;
        }
    }

    fn compress_and_pack_batch(
        &mut self,
        pages: &[[u8; PAGE_BYTES]],
        slab_alloc: &mut VramSlabPool,
        out_tickets: &mut [Option<VramSlabTicket>],
    ) -> Result<(), CodecError> {
        if pages.len() > MAX_BATCH_PAGES || out_tickets.len() < pages.len() {
            return Err(CodecError::InvalidBatchLength);
        }
        if self.is_poisoned() {
            return Err(CodecError::BackendFailure("d3d12 codec poisoned".into()));
        }
        let deadline = Instant::now() + self.deadline;
        let mut committed = Vec::with_capacity(pages.len());
        out_tickets[..pages.len()].fill(None);

        for (index, page) in pages.iter().enumerate() {
            match self.pack_one_page(page, slab_alloc, deadline) {
                Ok(ticket) => {
                    committed.push(ticket);
                    out_tickets[index] = Some(ticket);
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
        if tickets.len() > MAX_BATCH_PAGES
            || out_pages.len() < tickets.len()
            || out_status.len() < tickets.len()
        {
            return Err(CodecError::InvalidBatchLength);
        }
        if self.is_poisoned() {
            return Err(CodecError::BackendFailure("d3d12 codec poisoned".into()));
        }
        let deadline = Instant::now() + self.deadline;

        for (index, ticket) in tickets.iter().enumerate() {
            if Instant::now() >= deadline {
                out_status[index] = PageDecodeStatus::SkippedOrIncompressible;
                return Err(CodecError::DeadlineExceeded);
            }
            let Some(slot_idx) = self.slot_index(ticket) else {
                out_status[index] = PageDecodeStatus::InvalidTicket;
                continue;
            };
            let Some(record) = self.slot_records[slot_idx] else {
                out_status[index] = PageDecodeStatus::InvalidTicket;
                continue;
            };
            if record.epoch != ticket.epoch || record.payload_len != ticket.payload_len {
                out_status[index] = PageDecodeStatus::InvalidTicket;
                continue;
            }
            let Some(offset) = ticket.vram_byte_offset() else {
                out_status[index] = PageDecodeStatus::InvalidTicket;
                continue;
            };
            let len = usize::from(ticket.payload_len);
            if len == 0 || len > PAGE_BYTES {
                self.invalidate(ticket);
                out_status[index] = PageDecodeStatus::InvalidTicket;
                continue;
            }
            if let Err(err) =
                self.slab
                    .read_at_with_deadline(offset, &mut self.read_scratch[..len], deadline)
            {
                return Err(self.map_device_err(err));
            }
            let payload = &self.read_scratch[..len];
            if crc32(payload, 0) != ticket.payload_crc32 {
                self.invalidate(ticket);
                out_status[index] = PageDecodeStatus::PreDecodeCrcMismatch;
                continue;
            }
            if ticket.encoding == SlotEncoding::Raw {
                if len != PAGE_BYTES {
                    self.invalidate(ticket);
                    out_status[index] = PageDecodeStatus::CorruptLz4Stream;
                    continue;
                }
                out_pages[index].copy_from_slice(payload);
                out_status[index] = PageDecodeStatus::Ok;
                continue;
            }
            match lz4_decompress_block(payload, &mut out_pages[index]) {
                Ok(()) => out_status[index] = PageDecodeStatus::Ok,
                Err(_) => {
                    self.invalidate(ticket);
                    out_status[index] = PageDecodeStatus::CorruptLz4Stream;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::os::fd::FromRawFd;
    use std::rc::Rc;

    use super::*;
    use crate::AdapterLuid;
    use crate::d3d12::ffi::{
        D3d12BackendOps, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
        FENCE_DEVICE_REMOVED_SENTINEL, check_hresult, load, open_trusted_dir,
        open_trusted_wsl_lib_dir, validate_custody_stat, validate_loader_env,
    };
    use crate::d3d12::provider::{
        CopyDirection, CopyRequest, MAX_DMA_SLICE_BYTES, MAX_STAGING_TOTAL_BYTES,
        MIN_ALLOC_ALIGNMENT_BYTES,
    };
    use crate::d3d12::{GuestNode, open};
    use ramshared_vram::VramError;

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum FaultMode {
        None,
        OnePreSubmitTransient,
        SignalFailure,
        DeviceRemovedSentinel,
        StallFence,
        FailSecondUpload,
        FailReset,
        CorruptReadbackByte,
        FailReadbackCopy,
        FailAlloc,
    }

    struct MockD3d12State {
        buffers: HashMap<u64, Vec<u8>>,
        next_handle: u64,
        last_readback: Vec<u8>,
        completed_fence: u64,
        slice_sizes: Vec<usize>,
        destroyed: Vec<u64>,
        reset_count: u64,
        uploads_seen: u64,
        fault: FaultMode,
        transient_injected: bool,
        reenter_hook: Option<Box<dyn FnMut()>>,
    }

    struct MockD3d12Ops {
        state: Rc<RefCell<MockD3d12State>>,
    }

    impl MockD3d12Ops {
        fn new() -> (Self, Rc<RefCell<MockD3d12State>>) {
            let state = Rc::new(RefCell::new(MockD3d12State {
                buffers: HashMap::new(),
                next_handle: 1,
                last_readback: Vec::new(),
                completed_fence: 0,
                slice_sizes: Vec::new(),
                destroyed: Vec::new(),
                reset_count: 0,
                uploads_seen: 0,
                fault: FaultMode::None,
                transient_injected: false,
                reenter_hook: None,
            }));
            (
                Self {
                    state: Rc::clone(&state),
                },
                state,
            )
        }
    }

    impl D3d12BackendOps for MockD3d12Ops {
        fn create_default_buffer(&mut self, bytes: usize) -> Result<u64, DeviceError> {
            let mut st = self.state.borrow_mut();
            if st.fault == FaultMode::FailAlloc {
                return Err(DeviceError::OutOfMemory);
            }
            let handle = st.next_handle;
            st.next_handle += 1;
            st.buffers.insert(handle, vec![0u8; bytes]);
            Ok(handle)
        }

        fn destroy_default_buffer(&mut self, handle: u64) {
            let mut st = self.state.borrow_mut();
            st.buffers.remove(&handle);
            st.destroyed.push(handle);
        }

        fn submit_upload_slice(
            &mut self,
            handle: u64,
            offset: u64,
            src: &[u8],
            fence_value: u64,
        ) -> Result<(), DeviceError> {
            let mut st = self.state.borrow_mut();
            st.uploads_seen += 1;
            if st.fault == FaultMode::OnePreSubmitTransient && !st.transient_injected {
                st.transient_injected = true;
                return Err(DeviceError::TransientPreSubmit("queue_busy_once"));
            }
            if st.fault == FaultMode::FailSecondUpload && st.uploads_seen >= 2 {
                return Err(DeviceError::HResult {
                    op: "ExecuteCommandLists",
                    hr: -1,
                });
            }
            if st.fault == FaultMode::SignalFailure {
                return Err(DeviceError::HResult {
                    op: "Signal",
                    hr: -2147467259,
                });
            }
            st.slice_sizes.push(src.len());
            let buf = st
                .buffers
                .get_mut(&handle)
                .ok_or(DeviceError::InvalidRange)?;
            let start = offset as usize;
            buf[start..start + src.len()].copy_from_slice(src);
            if st.fault != FaultMode::StallFence {
                st.completed_fence = fence_value;
            }
            Ok(())
        }

        fn submit_readback_slice(
            &mut self,
            handle: u64,
            offset: u64,
            len: usize,
            fence_value: u64,
        ) -> Result<(), DeviceError> {
            let hook = self.state.borrow_mut().reenter_hook.take();
            if let Some(mut cb) = hook {
                cb();
            }
            let mut st = self.state.borrow_mut();
            st.slice_sizes.push(len);
            let start = offset as usize;
            let data = st.buffers.get(&handle).ok_or(DeviceError::InvalidRange)?
                [start..start + len]
                .to_vec();
            st.last_readback = data;
            if st.fault == FaultMode::CorruptReadbackByte && !st.last_readback.is_empty() {
                st.last_readback[0] ^= 0xFF;
            }
            if st.fault != FaultMode::StallFence {
                st.completed_fence = fence_value;
            }
            Ok(())
        }

        fn copy_readback_bytes(&mut self, dst: &mut [u8]) -> Result<(), DeviceError> {
            let st = self.state.borrow();
            if st.fault == FaultMode::FailReadbackCopy || st.last_readback.len() != dst.len() {
                return Err(DeviceError::InvalidRange);
            }
            dst.copy_from_slice(&st.last_readback);
            Ok(())
        }

        fn get_completed_fence(&self) -> u64 {
            let st = self.state.borrow();
            if st.fault == FaultMode::DeviceRemovedSentinel {
                return FENCE_DEVICE_REMOVED_SENTINEL;
            }
            st.completed_fence
        }

        fn reset_command_allocator(&mut self) -> Result<(), DeviceError> {
            let mut st = self.state.borrow_mut();
            if st.fault == FaultMode::FailReset {
                return Err(DeviceError::DeviceRemoved);
            }
            st.reset_count += 1;
            Ok(())
        }

        fn mem_info(&self) -> Result<(u64, u64), DeviceError> {
            Ok((512 * 1024 * 1024, 2 * 1024 * 1024 * 1024))
        }
    }

    fn test_node() -> GuestNode {
        GuestNode {
            adapter_luid: AdapterLuid {
                high: 0,
                low: 0x0024_2adb,
            },
            physical_adapter_index: 0,
            adapter_interface_id: Some(r"\\?\PCI#VEN_1002&DEV_1638#test".into()),
        }
    }

    fn test_grant(max_frames: u32) -> Grant {
        Grant {
            max_slab_bytes: u64::from(max_frames) * FRAME_BYTES as u64,
            max_frames,
            generation: 7,
            policy_digest: [0xA5; 32],
        }
    }

    #[test]
    fn d3d12_provider_and_lz4_codec_store_in_vram_slice_dma_and_poison_fail_closed() {
        // 1. FFI custody, loader env, HRESULT classification, and fail-closed live open.
        assert!(check_hresult("ok", 0).is_ok());
        assert_eq!(
            check_hresult("rm", DXGI_ERROR_DEVICE_REMOVED),
            Err(DeviceError::DeviceRemoved)
        );
        assert_eq!(
            check_hresult("rst", DXGI_ERROR_DEVICE_RESET),
            Err(DeviceError::DeviceRemoved)
        );
        assert!(matches!(
            check_hresult("fail", -1),
            Err(DeviceError::HResult { op: "fail", hr: -1 })
        ));
        assert!(validate_loader_env([("PATH", "/usr/bin")]).is_ok());
        for bad_var in ["LD_PRELOAD", "LD_LIBRARY_PATH", "LD_AUDIT"] {
            assert_eq!(
                validate_loader_env([(bad_var, "/tmp/evil.so")]),
                Err(DeviceError::BadLibraryCustody("tainted_loader_env"))
            );
        }
        // Validate custody stat checks (writable mode, non-root uid, symlink/wrong type).
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        st.st_mode = libc::S_IFREG | 0o555;
        st.st_uid = 0;
        assert!(validate_custody_stat(&st, false).is_ok());
        assert_eq!(
            validate_custody_stat(&st, true),
            Err(DeviceError::BadLibraryCustody("unexpected_file_type"))
        );
        st.st_uid = 1000;
        assert_eq!(
            validate_custody_stat(&st, false),
            Err(DeviceError::BadLibraryCustody("non_root_owner"))
        );
        st.st_uid = 0;
        st.st_mode = libc::S_IFREG | 0o775;
        assert_eq!(
            validate_custody_stat(&st, false),
            Err(DeviceError::BadLibraryCustody("writable_permissions"))
        );
        assert_eq!(
            open_trusted_dir(&[".."]).err(),
            Some(DeviceError::BadLibraryCustody("invalid_component"))
        );
        assert!(open_trusted_dir(&["definitely_missing_dir_ramshared"]).is_err());

        // Reject writable /tmp directory as library root (tested with clean env so custody fires).
        let tmp_raw = unsafe {
            libc::open(
                c"/tmp".as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        assert!(tmp_raw >= 0);
        let tmp_fd = unsafe { std::os::fd::OwnedFd::from_raw_fd(tmp_raw) };
        assert!(matches!(
            load(&tmp_fd),
            Err(DeviceError::BadLibraryCustody(_))
        ));
        assert!(matches!(
            crate::d3d12::ffi::load_with_env(&tmp_fd, std::iter::empty()),
            Err(DeviceError::BadLibraryCustody(_))
        ));

        // Invalid node, expired deadline, and live WSL2 custody-checked fail-closed open.
        let zero_node = GuestNode {
            adapter_luid: AdapterLuid { high: 0, low: 0 },
            physical_adapter_index: 0,
            adapter_interface_id: None,
        };
        assert_eq!(
            open(zero_node, Instant::now() + Duration::from_secs(1)).err(),
            Some(DeviceError::InvalidRange)
        );
        assert_eq!(
            open(test_node(), Instant::now() - Duration::from_millis(1)).err(),
            Some(DeviceError::DeadlineExceeded)
        );
        if let Ok(wsl_root) = open_trusted_wsl_lib_dir() {
            // Live pinned dlopen + symbol resolution + reverse dlclose against real WSL2 libraries!
            let bindings = crate::d3d12::ffi::load_with_env(&wsl_root, std::iter::empty())
                .expect("pinned WSL2 DXCore/D3D12 load must succeed under clean env");
            drop(bindings);
            // Public `open` fails closed either due to host authority absence or cargo's LD_LIBRARY_PATH.
            let open_err = open(test_node(), Instant::now() + Duration::from_secs(2)).err();
            assert!(
                matches!(
                    open_err,
                    Some(
                        DeviceError::Unavailable("host_placement_authority_absent")
                            | DeviceError::BadLibraryCustody("tainted_loader_env")
                    )
                ),
                "unexpected open error: {open_err:?}"
            );
        }

        // 2. Default resource allocation, <= 256 KiB DMA slicing, pre-submit retry, and FIFO drop.
        let (ops, state) = MockD3d12Ops::new();
        let provider = D3D12VramProvider::from_ops(test_node(), Box::new(ops));
        assert_eq!(
            provider.host_staging_bytes(),
            MAX_STAGING_TOTAL_BYTES as u64
        );
        assert_eq!(provider.node().physical_adapter_index, 0);
        assert!(provider.mem_info().is_ok());
        assert!(matches!(
            provider.alloc(0),
            Err(VramError::InvalidAlignment)
        ));
        assert!(matches!(
            provider.alloc(MIN_ALLOC_ALIGNMENT_BYTES + 1),
            Err(VramError::InvalidAlignment)
        ));

        {
            let mut mem_a = provider.alloc(768 * 1024).unwrap();
            let mem_b = provider.alloc(MIN_ALLOC_ALIGNMENT_BYTES).unwrap();
            assert_eq!(
                provider.device_charged_bytes(),
                (768 * 1024 + MIN_ALLOC_ALIGNMENT_BYTES) as u64
            );
            state.borrow_mut().fault = FaultMode::OnePreSubmitTransient;
            let payload: Vec<u8> = (0..(600 * 1024)).map(|i| (i % 251) as u8).collect();
            mem_a.write_at(0, &payload).unwrap();
            assert!(state.borrow().transient_injected);
            assert!(
                state
                    .borrow()
                    .slice_sizes
                    .iter()
                    .all(|&sz| sz <= MAX_DMA_SLICE_BYTES)
            );
            assert!(state.borrow().slice_sizes.len() >= 3);
            let mut readback = vec![0u8; payload.len()];
            mem_a.read_at(0, &mut readback).unwrap();
            assert_eq!(readback, payload);

            // Re-entry while RefCell is mutably borrowed returns Busy without panic.
            let p_ptr: *const D3D12VramProvider = &provider;
            let handle_a = mem_a.handle();
            let len_a = mem_a.len();
            let busy_seen = Rc::new(RefCell::new(false));
            let busy_flag = Rc::clone(&busy_seen);
            state.borrow_mut().reenter_hook = Some(Box::new(move || {
                // SAFETY: `provider` lives on this same stack frame and thread.
                let res = unsafe {
                    (*p_ptr).copy(
                        CopyRequest {
                            handle: handle_a,
                            buffer_len: len_a,
                            offset: 0,
                            direction: CopyDirection::Upload(&[1, 2, 3, 4]),
                        },
                        Instant::now() + Duration::from_millis(50),
                    )
                };
                if res == Err(DeviceError::Busy) {
                    *busy_flag.borrow_mut() = true;
                }
            }));
            let mut probe = [0u8; 16];
            mem_a.read_at(0, &mut probe).unwrap();
            assert!(
                *busy_seen.borrow(),
                "re-entry must return DeviceError::Busy"
            );

            // Zero wipe clears backing cleanly under one deadline.
            mem_a.zero().unwrap();
            mem_a.read_at(0, &mut readback).unwrap();
            assert!(readback.iter().all(|&b| b == 0));

            // Out-of-range check.
            assert!(mem_a.write_at(mem_a.len() as u64, &[1]).is_err());

            // Reverse/FIFO drop order verified via destroyed handle vector.
            drop(mem_b);
            drop(mem_a);
        }
        assert_eq!(provider.device_charged_bytes(), 0);
        assert_eq!(state.borrow().destroyed, vec![2, 1]);

        // 3. Codec round-trip inside VRAM, honest metadata, CRC/LZ4 corruption, stale ticket safety.
        let (ops_c, state_c) = MockD3d12Ops::new();
        let provider_c = D3D12VramProvider::from_ops(test_node(), Box::new(ops_c));
        let mut pool = VramSlabPool::new(4).unwrap();
        let mut codec = D3d12VramLz4Codec::new(&provider_c, test_grant(4)).unwrap();
        assert_eq!(codec.backend_name(), "d3d12-copy-lz4");
        assert!(!codec.uses_gpu_lz4());
        assert_eq!(
            codec.device_allocation_bytes(),
            Some((4 * FRAME_BYTES as u64, 0))
        );
        assert_eq!(codec.grant().generation, 7);

        let compressible = [0x42u8; PAGE_BYTES];
        let mut high_entropy = [0u8; PAGE_BYTES];
        let mut rng = 0x5A17_D312u32;
        for b in &mut high_entropy {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            *b = rng as u8;
        }
        let mut tickets = [None; 2];
        codec
            .compress_and_pack_batch(&[compressible, high_entropy], &mut pool, &mut tickets)
            .unwrap();
        let t0 = tickets[0].unwrap();
        let t1 = tickets[1].unwrap();
        assert_eq!(t0.encoding, SlotEncoding::Lz4);
        assert_eq!(t1.encoding, SlotEncoding::Raw);

        let mut unpacked = [[0u8; PAGE_BYTES]; 2];
        let mut statuses = [PageDecodeStatus::SkippedOrIncompressible; 2];
        codec
            .verify_and_unpack_batch(&[t0, t1], &mut unpacked, &mut statuses)
            .unwrap();
        assert_eq!(statuses, [PageDecodeStatus::Ok, PageDecodeStatus::Ok]);
        assert_eq!(unpacked[0], compressible);
        assert_eq!(unpacked[1], high_entropy);

        // Stale ticket cannot invalidate a newer slot in the same position.
        let mut stale_t0 = t0;
        stale_t0.epoch = t0.epoch.wrapping_sub(1);
        codec.invalidate(&stale_t0);
        codec
            .verify_and_unpack_batch(&[stale_t0, t0], &mut unpacked, &mut statuses)
            .unwrap();
        assert_eq!(statuses[0], PageDecodeStatus::InvalidTicket);
        assert_eq!(statuses[1], PageDecodeStatus::Ok);

        // PreDecodeCrcMismatch invalidates ONLY the corrupted ticket.
        state_c.borrow_mut().fault = FaultMode::CorruptReadbackByte;
        codec
            .verify_and_unpack_batch(&[t0], &mut unpacked[..1], &mut statuses[..1])
            .unwrap();
        assert_eq!(statuses[0], PageDecodeStatus::PreDecodeCrcMismatch);
        state_c.borrow_mut().fault = FaultMode::None;
        codec
            .verify_and_unpack_batch(&[t0], &mut unpacked[..1], &mut statuses[..1])
            .unwrap();
        assert_eq!(statuses[0], PageDecodeStatus::InvalidTicket);
        assert!(pool.invalidate(&t0));

        // Partial batch failure rolls back tentative tickets cleanly.
        let before_pages = pool.logical_pages_cached();
        state_c.borrow_mut().uploads_seen = 0;
        state_c.borrow_mut().fault = FaultMode::FailSecondUpload;
        let mut partial = [None; 2];
        let err = codec
            .compress_and_pack_batch(&[compressible, high_entropy], &mut pool, &mut partial)
            .unwrap_err();
        assert!(matches!(err, CodecError::BackendFailure(_)));
        assert_eq!(partial, [None, None]);
        assert_eq!(pool.logical_pages_cached(), before_pages);
        assert!(codec.is_poisoned());

        // 4. DeviceRemoved sentinel (u64::MAX) checked BEFORE >= fence_value + quarantine!
        let (ops_rm, state_rm) = MockD3d12Ops::new();
        let provider_rm = D3D12VramProvider::from_ops(test_node(), Box::new(ops_rm));
        let mut mem_rm = provider_rm.alloc(MIN_ALLOC_ALIGNMENT_BYTES).unwrap();
        state_rm.borrow_mut().fault = FaultMode::DeviceRemovedSentinel;
        let rm_err = mem_rm.write_at(0, &[9u8; 4096]).unwrap_err();
        assert!(rm_err.to_string().contains("device removed"));
        assert!(provider_rm.is_poisoned());
        assert_eq!(
            state_rm.borrow().reset_count,
            0,
            "allocator must never reset after device removal"
        );
        drop(mem_rm);
        assert_eq!(
            provider_rm.quarantined_bytes(),
            MIN_ALLOC_ALIGNMENT_BYTES as u64,
            "unfinished/poisoned charge must stay quarantined"
        );

        // 5. Stalled driver on zero() hits single deadline without resetting allocator & quarantines.
        let (ops_st, state_st) = MockD3d12Ops::new();
        let mut provider_st = D3D12VramProvider::from_ops(test_node(), Box::new(ops_st));
        provider_st.set_copy_deadline(Duration::from_millis(5));
        let mut mem_st = provider_st.alloc(MIN_ALLOC_ALIGNMENT_BYTES).unwrap();
        state_st.borrow_mut().fault = FaultMode::StallFence;
        let wipe_err = mem_st.zero().unwrap_err();
        assert!(wipe_err.to_string().contains("deadline exceeded"));
        assert!(mem_st.is_quarantined());
        assert!(mem_st.read_at(0, &mut [0u8; 4]).is_err());
        assert!(mem_st.write_at(0, &[0u8; 4]).is_err());
        assert!(mem_st.zero().is_err());
        assert_eq!(state_st.borrow().reset_count, 0);
        drop(mem_st);
        assert_eq!(
            provider_st.quarantined_bytes(),
            MIN_ALLOC_ALIGNMENT_BYTES as u64
        );

        // 6. Signal failure, reset failure, readback copy failure, and full codec error/rollback branches.
        for mode in [FaultMode::SignalFailure, FaultMode::FailReset] {
            let (ops_f, state_f) = MockD3d12Ops::new();
            let provider_f = D3D12VramProvider::from_ops(test_node(), Box::new(ops_f));
            let mut mem_f = provider_f.alloc(MIN_ALLOC_ALIGNMENT_BYTES).unwrap();
            state_f.borrow_mut().fault = mode;
            assert!(mem_f.write_at(0, &[1u8; 64]).is_err());
            assert!(provider_f.is_poisoned());
            assert!(provider_f.mem_info().is_err());
            assert!(mem_f.read_at(0, &mut [0u8; 64]).is_err());
            assert!(mem_f.zero().is_err());
            assert!(provider_f.alloc(MIN_ALLOC_ALIGNMENT_BYTES).is_err());
        }
        // Readback copy failure, invalid ranges, and expired pre-submit deadline.
        {
            let (ops_r, state_r) = MockD3d12Ops::new();
            let provider_r = D3D12VramProvider::from_ops(test_node(), Box::new(ops_r));
            let mut mem_r = provider_r.alloc(MIN_ALLOC_ALIGNMENT_BYTES).unwrap();
            assert!(mem_r.write_at(u64::MAX, &[1u8; 4]).is_err());
            assert!(
                mem_r
                    .read_at(MIN_ALLOC_ALIGNMENT_BYTES as u64, &mut [0u8; 4])
                    .is_err()
            );
            assert!(mem_r.write_at(0, &[]).is_ok());
            assert!(mem_r.read_at(0, &mut []).is_ok());
            state_r.borrow_mut().fault = FaultMode::FailReadbackCopy;
            assert!(mem_r.read_at(0, &mut [0u8; 64]).is_err());
            assert!(provider_r.is_poisoned());
            // Expired pre-submit deadline hits submit_with_one_pre_submit_retry deadline guard.
            let (ops_exp, _) = MockD3d12Ops::new();
            let provider_exp = D3D12VramProvider::from_ops(test_node(), Box::new(ops_exp));
            let mem_exp = provider_exp.alloc(MIN_ALLOC_ALIGNMENT_BYTES).unwrap();
            assert!(
                mem_exp
                    .write_at_with_deadline(
                        0,
                        &[1u8; 64],
                        Instant::now() - Duration::from_millis(1)
                    )
                    .is_err()
            );
            assert!(provider_exp.is_poisoned());
            // Codec StallFence deadline maps DeviceError::DeadlineExceeded -> CodecError::DeadlineExceeded,
            // and full 1-frame pool triggers alloc_sub_slot rollback.
            let (ops_dl, state_dl) = MockD3d12Ops::new();
            let provider_dl = D3D12VramProvider::from_ops(test_node(), Box::new(ops_dl));
            let mut codec_dl = D3d12VramLz4Codec::new(
                &provider_dl,
                Grant {
                    max_frames: 1,
                    max_slab_bytes: FRAME_BYTES as u64,
                    generation: 1,
                    policy_digest: [0x11; 32],
                },
            )
            .unwrap();
            let mut pool_two = VramSlabPool::new(2).unwrap();
            let mut out_full = [None; 1];
            // Fill frame 0 (16 Raw4096 slots) so the 17th allocation lands on frame_idx=1 (> grant.max_frames=1)!
            for _ in 0..16 {
                let _ = pool_two.alloc_sub_slot(SlabClass::Raw4096).unwrap();
            }
            assert!(matches!(
                codec_dl.compress_and_pack_batch(&[high_entropy], &mut pool_two, &mut out_full),
                Err(CodecError::BackendFailure(_))
            ));
            let mut pool_dl = VramSlabPool::new(1).unwrap();
            codec_dl.set_deadline(Duration::from_millis(5));
            state_dl.borrow_mut().fault = FaultMode::StallFence;
            assert!(matches!(
                codec_dl.compress_and_pack_batch(&[compressible], &mut pool_dl, &mut out_full),
                Err(CodecError::DeadlineExceeded)
            ));
        }
        // Codec constructor errors, deadline expiry, wipe_slab, rollback on slab full,
        // corrupt LZ4 with valid CRC, raw length mismatch, and out-of-range ticket handling.
        {
            let (ops_k, state_k) = MockD3d12Ops::new();
            let provider_k = D3D12VramProvider::from_ops(test_node(), Box::new(ops_k));
            assert!(
                D3d12VramLz4Codec::new(
                    &provider_k,
                    Grant {
                        max_frames: 0,
                        max_slab_bytes: 0,
                        generation: 1,
                        policy_digest: [0x11; 32],
                    }
                )
                .is_err()
            );
            assert!(
                D3d12VramLz4Codec::new(
                    &provider_k,
                    Grant {
                        max_frames: 2,
                        max_slab_bytes: 1024,
                        generation: 1,
                        policy_digest: [0x11; 32],
                    }
                )
                .is_err()
            );
            state_k.borrow_mut().fault = FaultMode::FailAlloc;
            assert!(
                D3d12VramLz4Codec::new(
                    &provider_k,
                    Grant {
                        max_frames: 1,
                        max_slab_bytes: FRAME_BYTES as u64,
                        generation: 1,
                        policy_digest: [0x11; 32],
                    }
                )
                .is_err()
            );
            state_k.borrow_mut().fault = FaultMode::None;

            let mut codec_k = D3d12VramLz4Codec::new(
                &provider_k,
                Grant {
                    max_frames: 1,
                    max_slab_bytes: FRAME_BYTES as u64,
                    generation: 1,
                    policy_digest: [0x11; 32],
                },
            )
            .unwrap();
            let mut pool_k = VramSlabPool::new(1).unwrap();
            let mut out_t = [None; 1];
            let mut out_p = [[0u8; PAGE_BYTES]; 1];
            let mut out_s = [PageDecodeStatus::InvalidTicket; 1];
            assert!(matches!(
                codec_k.compress_and_pack_batch(
                    &[compressible, high_entropy],
                    &mut pool_k,
                    &mut out_t
                ),
                Err(CodecError::InvalidBatchLength)
            ));
            assert!(matches!(
                codec_k.verify_and_unpack_batch(&[t0, t0], &mut out_p, &mut out_s),
                Err(CodecError::InvalidBatchLength)
            ));
            // Deadline zero expires before first page on compress and unpack.
            codec_k.set_deadline(Duration::ZERO);
            assert!(matches!(
                codec_k.compress_and_pack_batch(&[compressible], &mut pool_k, &mut out_t),
                Err(CodecError::DeadlineExceeded)
            ));
            assert!(matches!(
                codec_k.verify_and_unpack_batch(&[t0], &mut out_p, &mut out_s),
                Err(CodecError::DeadlineExceeded)
            ));
            codec_k.set_deadline(Duration::from_millis(500));
            // Pack one compressible page, then corrupt device buffer to valid-CRC garbage LZ4.
            codec_k
                .compress_and_pack_batch(&[compressible], &mut pool_k, &mut out_t)
                .unwrap();
            let tk = out_t[0].unwrap();
            let mut bad_lz4 = [0xFFu8; 64];
            bad_lz4[0] = 0xF0; // malformed LZ4 token
            let bad_crc = ramshared_vram::crc32(&bad_lz4, 0);
            let off = tk.vram_byte_offset().unwrap() as usize;
            {
                let mut st = state_k.borrow_mut();
                let buf = st.buffers.values_mut().next().unwrap();
                buf[off..off + bad_lz4.len()].copy_from_slice(&bad_lz4);
            }
            let mut forged = tk;
            forged.payload_len = bad_lz4.len() as u16;
            forged.payload_crc32 = bad_crc;
            let tk_idx = codec_k.slot_index(&tk).unwrap();
            codec_k.slot_records[tk_idx] = Some(SlotRecord {
                epoch: forged.epoch,
                payload_len: forged.payload_len,
            });
            codec_k
                .verify_and_unpack_batch(&[forged], &mut out_p, &mut out_s)
                .unwrap();
            assert_eq!(out_s[0], PageDecodeStatus::CorruptLz4Stream);

            // Raw ticket with len != PAGE_BYTES -> CorruptLz4Stream; len == 0 -> InvalidTicket;
            // out-of-range frame_idx -> InvalidTicket and invalidate() no-op.
            let mut raw_short = forged;
            raw_short.encoding = SlotEncoding::Raw;
            codec_k.slot_records[tk_idx] = Some(SlotRecord {
                epoch: raw_short.epoch,
                payload_len: raw_short.payload_len,
            });
            codec_k
                .verify_and_unpack_batch(&[raw_short], &mut out_p, &mut out_s)
                .unwrap();
            assert_eq!(out_s[0], PageDecodeStatus::CorruptLz4Stream);

            let mut zero_len = tk;
            zero_len.payload_len = 0;
            codec_k.slot_records[tk_idx] = Some(SlotRecord {
                epoch: zero_len.epoch,
                payload_len: 0,
            });
            codec_k
                .verify_and_unpack_batch(&[zero_len], &mut out_p, &mut out_s)
                .unwrap();
            assert_eq!(out_s[0], PageDecodeStatus::InvalidTicket);

            let mut oob = tk;
            oob.frame_idx = 99;
            codec_k.invalidate(&oob);
            codec_k
                .verify_and_unpack_batch(&[oob], &mut out_p, &mut out_s)
                .unwrap();
            assert_eq!(out_s[0], PageDecodeStatus::InvalidTicket);

            // Slab full rollback + frame_idx > grant rollback + wipe_slab success & failure.
            let mut huge_pool = VramSlabPool::new(2).unwrap();
            let mut filler = Vec::new();
            for _ in 0..16 {
                if let Ok(t) = huge_pool.alloc_sub_slot(SlabClass::Raw4096) {
                    filler.push(t);
                }
            }
            let mut out2 = [None; 2];
            let _ = codec_k.compress_and_pack_batch(
                &[high_entropy, high_entropy],
                &mut huge_pool,
                &mut out2,
            );
            assert!(codec_k.wipe_slab().is_ok());

            // Readback device failure + wipe failure poison codec -> subsequent calls refused.
            codec_k
                .compress_and_pack_batch(&[compressible], &mut pool_k, &mut out_t)
                .unwrap();
            let tk2 = out_t[0].unwrap();
            state_k.borrow_mut().fault = FaultMode::FailReadbackCopy;
            assert!(
                codec_k
                    .verify_and_unpack_batch(&[tk2], &mut out_p, &mut out_s)
                    .is_err()
            );
            assert!(codec_k.wipe_slab().is_err());
            assert!(codec_k.is_poisoned());
            assert!(
                codec_k
                    .compress_and_pack_batch(&[compressible], &mut pool_k, &mut out_t)
                    .is_err()
            );
            assert!(
                codec_k
                    .verify_and_unpack_batch(&[tk2], &mut out_p, &mut out_s)
                    .is_err()
            );
        }
        // FFI bad component NUL, missing library in empty trusted root, and load() loader env path.
        assert!(open_trusted_dir(&["bad\0name"]).is_err());
        assert!(open_trusted_dir(&["nonexistent_wsl_dir_xyz"]).is_err());
        if let Ok(usr_dir) = open_trusted_dir(&["usr"]) {
            // `/usr` does not contain `libdxcore.so` -> exercises open_pinned_library NotFound + load()!
            let _ = load(&usr_dir);
            assert!(crate::d3d12::ffi::load_with_env(&usr_dir, std::iter::empty()).is_err());
        }
        for e in [
            DeviceError::Unavailable("x"),
            DeviceError::BadLibraryCustody("x"),
            DeviceError::MissingSymbol("x"),
            DeviceError::AbiMismatch("x"),
            DeviceError::DeviceRemoved,
            DeviceError::DeadlineExceeded,
            DeviceError::Busy,
            DeviceError::InvalidRange,
            DeviceError::InvalidAlignment,
            DeviceError::OutOfMemory,
            DeviceError::Quarantined,
            DeviceError::TransientPreSubmit("x"),
            DeviceError::HResult { op: "x", hr: -1 },
        ] {
            assert!(!e.to_string().is_empty());
            let _ = VramError::from(e);
        }

        // Regression test: pre-advanced completed fence (e.g. after a 16 MiB canary) must start
        // strictly above `completed_fence`, and a device-removed sentinel must poison immediately.
        let (ops_adv, state_adv) = MockD3d12Ops::new();
        state_adv.borrow_mut().completed_fence = 64;
        let provider_adv = D3D12VramProvider::from_ops(test_node(), Box::new(ops_adv));
        assert!(!provider_adv.is_poisoned());
        {
            let mut mem_adv = provider_adv.alloc(MIN_ALLOC_ALIGNMENT_BYTES).unwrap();
            mem_adv.write_at(0, &[0xAB; 16]).unwrap();
            assert_eq!(state_adv.borrow().completed_fence, 65);
        }
        let (ops_rem, state_rem) = MockD3d12Ops::new();
        state_rem.borrow_mut().fault = FaultMode::DeviceRemovedSentinel;
        let provider_rem = D3D12VramProvider::from_ops(test_node(), Box::new(ops_rem));
        assert!(provider_rem.is_poisoned());
    }
}
