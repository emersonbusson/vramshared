// Author: Emerson Busson
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-dxg/src/d3d12/provider.rs
//! Single-thread D3D12 copy-queue `VramProvider` and `VramMemory`.
//!
//! Enforces `!Send + !Sync`, fallible interior borrowing (`Busy` on re-entry),
//! `<= 256 KiB` DMA slices, a single non-restarting deadline across all slices
//! (including `zero`), removal-sentinel checking BEFORE fence value comparison,
//! and resource quarantine whenever completion or cleanup cannot be proven.

use std::cell::RefCell;
use std::marker::PhantomData;
use std::time::{Duration, Instant};

use ramshared_vram::{VramError, VramMemory, VramProvider};

use super::ffi::{D3d12BackendOps, FENCE_DEVICE_REMOVED_SENTINEL};
use super::{DeviceError, GuestNode};

/// Minimum default buffer alignment (`64 KiB`).
pub const MIN_ALLOC_ALIGNMENT_BYTES: usize = 64 * 1024;
/// Upload staging ceiling (`2 MiB`).
pub const STAGING_UPLOAD_BYTES: usize = 2 * 1024 * 1024;
/// Readback staging ceiling (`2 MiB`).
pub const STAGING_READBACK_BYTES: usize = 2 * 1024 * 1024;
/// Combined host staging ceiling (`4 MiB`).
pub const MAX_STAGING_TOTAL_BYTES: usize = STAGING_UPLOAD_BYTES + STAGING_READBACK_BYTES;
/// Maximum DMA transfer per copy slice (`256 KiB`).
pub const MAX_DMA_SLICE_BYTES: usize = 256 * 1024;
/// Maximum bounded in-flight request queue depth.
pub const MAX_INFLIGHT_QUEUE: usize = 8;
/// Default single non-restarting operation deadline (`120 ms`).
pub const DEFAULT_COPY_DEADLINE: Duration = Duration::from_millis(120);

/// Copy direction for [`D3D12VramProvider::copy`].
pub enum CopyDirection<'a> {
    Upload(&'a [u8]),
    Readback(&'a mut [u8]),
    Zero { len: usize },
}

/// Scoped DMA copy request against one allocated default buffer handle.
pub struct CopyRequest<'a> {
    pub handle: u64,
    pub buffer_len: usize,
    pub offset: u64,
    pub direction: CopyDirection<'a>,
}

static ZERO_DMA_SLICE: [u8; MAX_DMA_SLICE_BYTES] = [0u8; MAX_DMA_SLICE_BYTES];

struct ProviderInner {
    ops: Box<dyn D3d12BackendOps>,
    next_fence: u64,
    device_charged_bytes: u64,
    quarantined_bytes: u64,
    poisoned: bool,
}

/// Thread-local (`!Send + !Sync`) D3D12 copy-queue provider.
pub struct D3D12VramProvider {
    node: GuestNode,
    inner: RefCell<ProviderInner>,
    copy_deadline: Duration,
    _not_send_sync: PhantomData<*mut ()>,
}

impl D3D12VramProvider {
    pub fn from_ops(node: GuestNode, ops: Box<dyn D3d12BackendOps>) -> Self {
        let completed = ops.get_completed_fence();
        let (next_fence, poisoned) = if completed == FENCE_DEVICE_REMOVED_SENTINEL {
            (1, true)
        } else {
            match completed.checked_add(1) {
                Some(next) if next != FENCE_DEVICE_REMOVED_SENTINEL => (next, false),
                _ => (1, true),
            }
        };
        Self {
            node,
            inner: RefCell::new(ProviderInner {
                ops,
                next_fence,
                device_charged_bytes: 0,
                quarantined_bytes: 0,
                poisoned,
            }),
            copy_deadline: DEFAULT_COPY_DEADLINE,
            _not_send_sync: PhantomData,
        }
    }

    pub fn node(&self) -> &GuestNode {
        &self.node
    }

    pub fn set_copy_deadline(&mut self, deadline: Duration) {
        self.copy_deadline = deadline;
    }

    pub fn host_staging_bytes(&self) -> u64 {
        MAX_STAGING_TOTAL_BYTES as u64
    }

    pub fn device_charged_bytes(&self) -> u64 {
        self.inner
            .try_borrow()
            .map(|inner| inner.device_charged_bytes)
            .unwrap_or(0)
    }

    pub fn quarantined_bytes(&self) -> u64 {
        self.inner
            .try_borrow()
            .map(|inner| inner.quarantined_bytes)
            .unwrap_or(0)
    }

    pub fn is_poisoned(&self) -> bool {
        self.inner
            .try_borrow()
            .map(|inner| inner.poisoned)
            .unwrap_or(true)
    }

    /// Executes a sliced DMA copy (`<= 256 KiB` per slice) under one non-restarting deadline.
    pub fn copy(&self, request: CopyRequest<'_>, deadline: Instant) -> Result<(), DeviceError> {
        let mut inner = self.inner.try_borrow_mut().map_err(|_| DeviceError::Busy)?;
        if inner.poisoned {
            return Err(DeviceError::Quarantined);
        }
        let op_len = match &request.direction {
            CopyDirection::Upload(src) => src.len(),
            CopyDirection::Readback(dst) => dst.len(),
            CopyDirection::Zero { len } => *len,
        };
        validate_range(request.offset, op_len, request.buffer_len)?;
        if op_len == 0 {
            return Ok(());
        }
        match request.direction {
            CopyDirection::Upload(src) => {
                run_upload_slices(&mut inner, request.handle, request.offset, src, deadline)
            }
            CopyDirection::Readback(dst) => {
                run_readback_slices(&mut inner, request.handle, request.offset, dst, deadline)
            }
            CopyDirection::Zero { len } => {
                run_zero_slices(&mut inner, request.handle, request.offset, len, deadline)
            }
        }
    }

    fn release_buffer(&self, handle: u64, bytes: usize, quarantine_on_poison: bool) {
        let Ok(mut inner) = self.inner.try_borrow_mut() else {
            return;
        };
        let bytes_u64 = bytes as u64;
        if inner.poisoned && quarantine_on_poison {
            inner.quarantined_bytes = inner.quarantined_bytes.saturating_add(bytes_u64);
            return;
        }
        inner.ops.destroy_default_buffer(handle);
        inner.device_charged_bytes = inner.device_charged_bytes.saturating_sub(bytes_u64);
    }
}

impl VramProvider for D3D12VramProvider {
    type Mem<'p>
        = D3D12VramMemory<'p>
    where
        Self: 'p;

    fn alloc(&self, bytes: usize) -> Result<Self::Mem<'_>, VramError> {
        if bytes == 0 || !bytes.is_multiple_of(MIN_ALLOC_ALIGNMENT_BYTES) {
            return Err(VramError::InvalidAlignment);
        }
        let mut inner = self.inner.try_borrow_mut().map_err(|_| VramError::Busy)?;
        if inner.poisoned {
            return Err(VramError::from(DeviceError::Quarantined));
        }
        let handle = inner
            .ops
            .create_default_buffer(bytes)
            .map_err(VramError::from)?;
        inner.device_charged_bytes = inner.device_charged_bytes.saturating_add(bytes as u64);
        Ok(D3D12VramMemory {
            provider: self,
            handle,
            len: bytes,
            quarantined: false,
        })
    }

    fn mem_info(&self) -> Result<(u64, u64), VramError> {
        let inner = self.inner.try_borrow().map_err(|_| VramError::Busy)?;
        if inner.poisoned {
            return Err(VramError::from(DeviceError::Quarantined));
        }
        inner.ops.mem_info().map_err(VramError::from)
    }
}

/// Allocated default-heap VRAM buffer bound to one [`D3D12VramProvider`] (`!Send + !Sync`).
pub struct D3D12VramMemory<'p> {
    provider: &'p D3D12VramProvider,
    handle: u64,
    len: usize,
    quarantined: bool,
}

impl<'p> D3D12VramMemory<'p> {
    pub fn handle(&self) -> u64 {
        self.handle
    }

    pub fn is_quarantined(&self) -> bool {
        self.quarantined
    }

    pub fn read_at_with_deadline(
        &self,
        off: u64,
        dst: &mut [u8],
        deadline: Instant,
    ) -> Result<(), DeviceError> {
        if self.quarantined {
            return Err(DeviceError::Quarantined);
        }
        self.provider.copy(
            CopyRequest {
                handle: self.handle,
                buffer_len: self.len,
                offset: off,
                direction: CopyDirection::Readback(dst),
            },
            deadline,
        )
    }

    pub fn write_at_with_deadline(
        &self,
        off: u64,
        src: &[u8],
        deadline: Instant,
    ) -> Result<(), DeviceError> {
        if self.quarantined {
            return Err(DeviceError::Quarantined);
        }
        self.provider.copy(
            CopyRequest {
                handle: self.handle,
                buffer_len: self.len,
                offset: off,
                direction: CopyDirection::Upload(src),
            },
            deadline,
        )
    }

    /// Wipes the entire region under a single non-restarting deadline; quarantines on failure.
    pub fn zero_with_deadline(&mut self, deadline: Instant) -> Result<(), DeviceError> {
        if self.quarantined {
            return Err(DeviceError::Quarantined);
        }
        let result = self.provider.copy(
            CopyRequest {
                handle: self.handle,
                buffer_len: self.len,
                offset: 0,
                direction: CopyDirection::Zero { len: self.len },
            },
            deadline,
        );
        if result.is_err() {
            self.quarantined = true;
        }
        result
    }
}

impl VramMemory for D3D12VramMemory<'_> {
    fn len(&self) -> usize {
        self.len
    }

    fn zero(&mut self) -> Result<(), VramError> {
        let deadline = Instant::now() + self.provider.copy_deadline;
        self.zero_with_deadline(deadline).map_err(VramError::from)
    }

    fn read_at(&self, off: u64, dst: &mut [u8]) -> Result<(), VramError> {
        let deadline = Instant::now() + self.provider.copy_deadline;
        self.read_at_with_deadline(off, dst, deadline)
            .map_err(VramError::from)
    }

    fn write_at(&mut self, off: u64, src: &[u8]) -> Result<(), VramError> {
        let deadline = Instant::now() + self.provider.copy_deadline;
        self.write_at_with_deadline(off, src, deadline)
            .map_err(VramError::from)
    }
}

impl Drop for D3D12VramMemory<'_> {
    fn drop(&mut self) {
        self.provider.release_buffer(
            self.handle,
            self.len,
            self.quarantined || self.provider.is_poisoned(),
        );
    }
}

fn validate_range(offset: u64, len: usize, buffer_len: usize) -> Result<(), DeviceError> {
    let end = offset
        .checked_add(len as u64)
        .ok_or(DeviceError::InvalidRange)?;
    if end > buffer_len as u64 {
        return Err(DeviceError::InvalidRange);
    }
    Ok(())
}

fn next_fence(inner: &mut ProviderInner) -> Result<u64, DeviceError> {
    let val = inner.next_fence;
    if val == 0 || val == FENCE_DEVICE_REMOVED_SENTINEL {
        inner.poisoned = true;
        return Err(DeviceError::DeviceRemoved);
    }
    inner.next_fence = val.checked_add(1).ok_or_else(|| {
        inner.poisoned = true;
        DeviceError::DeviceRemoved
    })?;
    Ok(val)
}

fn wait_for_fence_and_reset(
    inner: &mut ProviderInner,
    target_fence: u64,
    deadline: Instant,
) -> Result<(), DeviceError> {
    let mut backoff = Duration::from_micros(25);
    loop {
        let completed = inner.ops.get_completed_fence();
        // CRITICAL: check device-loss sentinel BEFORE numeric fence comparison!
        if completed == FENCE_DEVICE_REMOVED_SENTINEL {
            inner.poisoned = true;
            return Err(DeviceError::DeviceRemoved);
        }
        if completed >= target_fence {
            break;
        }
        if Instant::now() >= deadline {
            // Never reset allocator or reuse staging until completion is proven.
            inner.poisoned = true;
            return Err(DeviceError::DeadlineExceeded);
        }
        std::thread::sleep(backoff.min(Duration::from_millis(1)));
        backoff = backoff.saturating_mul(2);
    }
    if let Err(err) = inner.ops.reset_command_allocator() {
        inner.poisoned = true;
        return Err(err);
    }
    Ok(())
}

fn submit_with_one_pre_submit_retry(
    inner: &mut ProviderInner,
    deadline: Instant,
    mut submit: impl FnMut(&mut dyn D3d12BackendOps, u64) -> Result<(), DeviceError>,
) -> Result<u64, DeviceError> {
    for attempt in 0..2 {
        if Instant::now() >= deadline {
            inner.poisoned = true;
            return Err(DeviceError::DeadlineExceeded);
        }
        let fence = next_fence(inner)?;
        match submit(inner.ops.as_mut(), fence) {
            Ok(()) => return Ok(fence),
            Err(DeviceError::TransientPreSubmit(_)) if attempt == 0 => continue,
            Err(err) => {
                inner.poisoned = true;
                return Err(err);
            }
        }
    }
    inner.poisoned = true;
    Err(DeviceError::DeadlineExceeded)
}

fn run_upload_slices(
    inner: &mut ProviderInner,
    handle: u64,
    mut offset: u64,
    src: &[u8],
    deadline: Instant,
) -> Result<(), DeviceError> {
    for chunk in src.chunks(MAX_DMA_SLICE_BYTES) {
        let fence = submit_with_one_pre_submit_retry(inner, deadline, |ops, f| {
            ops.submit_upload_slice(handle, offset, chunk, f)
        })?;
        wait_for_fence_and_reset(inner, fence, deadline)?;
        offset = offset
            .checked_add(chunk.len() as u64)
            .ok_or(DeviceError::InvalidRange)?;
    }
    Ok(())
}

fn run_readback_slices(
    inner: &mut ProviderInner,
    handle: u64,
    mut offset: u64,
    dst: &mut [u8],
    deadline: Instant,
) -> Result<(), DeviceError> {
    for chunk in dst.chunks_mut(MAX_DMA_SLICE_BYTES) {
        let len = chunk.len();
        let fence = submit_with_one_pre_submit_retry(inner, deadline, |ops, f| {
            ops.submit_readback_slice(handle, offset, len, f)
        })?;
        wait_for_fence_and_reset(inner, fence, deadline)?;
        if let Err(err) = inner.ops.copy_readback_bytes(chunk) {
            inner.poisoned = true;
            return Err(err);
        }
        offset = offset
            .checked_add(len as u64)
            .ok_or(DeviceError::InvalidRange)?;
    }
    Ok(())
}

fn run_zero_slices(
    inner: &mut ProviderInner,
    handle: u64,
    mut offset: u64,
    mut remaining: usize,
    deadline: Instant,
) -> Result<(), DeviceError> {
    while remaining > 0 {
        let slice_len = remaining.min(MAX_DMA_SLICE_BYTES);
        let slice = &ZERO_DMA_SLICE[..slice_len];
        let fence = submit_with_one_pre_submit_retry(inner, deadline, |ops, f| {
            ops.submit_upload_slice(handle, offset, slice, f)
        })?;
        wait_for_fence_and_reset(inner, fence, deadline)?;
        offset = offset
            .checked_add(slice_len as u64)
            .ok_or(DeviceError::InvalidRange)?;
        remaining -= slice_len;
    }
    Ok(())
}
