// Author: Emerson Busson
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-dxg/src/d3d12/ffi.rs
//! Pinned WSL2 DXCore/D3D12 loader custody, verified COM ABI layouts, and backend ops.

use std::ffi::{CString, c_void};
use std::mem::{align_of, offset_of, size_of};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::ptr::NonNull;

use super::DeviceError;

/// `ID3D12Fence::GetCompletedValue` returns `u64::MAX` on device removal.
pub const FENCE_DEVICE_REMOVED_SENTINEL: u64 = u64::MAX;
pub const DXGI_ERROR_DEVICE_REMOVED: i32 = 0x887A_0005_u32 as i32;
pub const DXGI_ERROR_DEVICE_RESET: i32 = 0x887A_0007_u32 as i32;

pub const D3D12_HEAP_TYPE_DEFAULT: u32 = 1;
pub const D3D12_HEAP_TYPE_UPLOAD: u32 = 2;
pub const D3D12_HEAP_TYPE_READBACK: u32 = 3;
pub const D3D12_COMMAND_LIST_TYPE_COPY: u32 = 3;
pub const D3D12_RESIDENCY_PRIORITY_MINIMUM: u32 = 0x2800_0000;

/// Verified `IDXCoreAdapter` vtable slots on WSL2 `libdxcore.so`.
pub const DXCORE_ADAPTER_SLOT_RELEASE: usize = 2;
pub const DXCORE_ADAPTER_SLOT_IS_VALID: usize = 3;
pub const DXCORE_ADAPTER_SLOT_IS_PROP_SUPPORTED: usize = 5;
pub const DXCORE_ADAPTER_SLOT_GET_PROPERTY: usize = 6;
pub const DXCORE_ADAPTER_SLOT_GET_PROPERTY_SIZE: usize = 7;

#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct D3d12HeapProperties {
    pub heap_type: u32,
    pub cpu_page_property: u32,
    pub memory_pool_preference: u32,
    pub creation_node_mask: u32,
    pub visible_node_mask: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct D3d12CommandQueueDesc {
    pub queue_type: u32,
    pub priority: i32,
    pub flags: u32,
    pub node_mask: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct D3d12Range {
    pub begin: usize,
    pub end: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct D3d12ResourceDesc {
    pub dimension: u32,
    pub _pad0: u32,
    pub alignment: u64,
    pub width: u64,
    pub height: u32,
    pub depth_or_array_size: u16,
    pub mip_levels: u16,
    pub format: u32,
    pub sample_count: u32,
    pub sample_quality: u32,
    pub layout: u32,
    pub flags: u32,
    pub _pad1: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct D3d12FeatureDataArchitecture1 {
    pub node_index: u32,
    pub tile_based_renderer: i32,
    pub uma: i32,
    pub cache_coherent_uma: i32,
    pub isolated_mmu: i32,
}

// Compile-time COM ABI assertions verified for x86-64 WSL2 DirectX headers.
const _: () = {
    assert!(size_of::<Guid>() == 16 && align_of::<Guid>() == 4);
    assert!(size_of::<D3d12HeapProperties>() == 20 && align_of::<D3d12HeapProperties>() == 4);
    assert!(size_of::<D3d12CommandQueueDesc>() == 16 && align_of::<D3d12CommandQueueDesc>() == 4);
    assert!(size_of::<D3d12Range>() == 16 && align_of::<D3d12Range>() == 8);
    assert!(size_of::<D3d12ResourceDesc>() == 56 && align_of::<D3d12ResourceDesc>() == 8);
    assert!(offset_of!(D3d12ResourceDesc, width) == 16);
    assert!(offset_of!(D3d12ResourceDesc, flags) == 48);
    assert!(size_of::<D3d12FeatureDataArchitecture1>() == 20);
    assert!(offset_of!(D3d12FeatureDataArchitecture1, uma) == 8);
};

/// Maps a COM HRESULT into a bounded `DeviceError`, distinguishing device removal.
pub fn check_hresult(op: &'static str, hr: i32) -> Result<(), DeviceError> {
    if hr >= 0 {
        return Ok(());
    }
    if hr == DXGI_ERROR_DEVICE_REMOVED || hr == DXGI_ERROR_DEVICE_RESET {
        return Err(DeviceError::DeviceRemoved);
    }
    Err(DeviceError::HResult { op, hr })
}

/// Validates root ownership, exact file type, and cleared group/world write bits (`0o022`).
pub fn validate_custody_stat(stat: &libc::stat, expect_dir: bool) -> Result<(), DeviceError> {
    let ftype = stat.st_mode & libc::S_IFMT;
    let expected = if expect_dir {
        libc::S_IFDIR
    } else {
        libc::S_IFREG
    };
    if ftype != expected {
        return Err(DeviceError::BadLibraryCustody("unexpected_file_type"));
    }
    if stat.st_uid != 0 {
        return Err(DeviceError::BadLibraryCustody("non_root_owner"));
    }
    if (stat.st_mode & 0o022) != 0 {
        return Err(DeviceError::BadLibraryCustody("writable_permissions"));
    }
    Ok(())
}

/// Rejects dynamic-linker preload or library path injection before `dlopen`.
pub fn validate_loader_env<'a>(
    vars: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<(), DeviceError> {
    for (key, value) in vars {
        if matches!(key, "LD_PRELOAD" | "LD_LIBRARY_PATH" | "LD_AUDIT") && !value.is_empty() {
            return Err(DeviceError::BadLibraryCustody("tainted_loader_env"));
        }
    }
    Ok(())
}

/// Walks every path component from `/` using `O_NOFOLLOW | O_DIRECTORY` and verifies root custody.
pub fn open_trusted_dir(components: &[&str]) -> Result<OwnedFd, DeviceError> {
    // SAFETY: constant NUL-terminated path with `O_DIRECTORY | O_CLOEXEC`.
    let raw = unsafe {
        libc::open(
            c"/".as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if raw < 0 {
        return Err(DeviceError::Unavailable("open_root"));
    }
    // SAFETY: `raw` is a fresh open file descriptor owned by this function.
    let mut current = unsafe { OwnedFd::from_raw_fd(raw) };
    validate_fd_custody(&current, true)?;
    for component in components {
        if component.is_empty() || component.contains('/') || *component == ".." {
            return Err(DeviceError::BadLibraryCustody("invalid_component"));
        }
        let comp_c = CString::new(*component)
            .map_err(|_| DeviceError::BadLibraryCustody("component_nul"))?;
        // SAFETY: `current` is an open directory fd and `comp_c` is NUL-terminated.
        let next = unsafe {
            libc::openat(
                current.as_raw_fd(),
                comp_c.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if next < 0 {
            return Err(DeviceError::Unavailable("wsl_lib_dir_missing"));
        }
        // SAFETY: `next` is a valid fresh fd returned by `openat`.
        current = unsafe { OwnedFd::from_raw_fd(next) };
        validate_fd_custody(&current, true)?;
    }
    Ok(current)
}

/// Opens `/usr/lib/wsl/lib` with strict parent custody verification.
pub fn open_trusted_wsl_lib_dir() -> Result<OwnedFd, DeviceError> {
    open_trusted_dir(&["usr", "lib", "wsl", "lib"])
}

fn validate_fd_custody(fd: &OwnedFd, expect_dir: bool) -> Result<(), DeviceError> {
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` is a valid open descriptor and `stat` is writable.
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut stat) } != 0 {
        return Err(DeviceError::BadLibraryCustody("fstat_failed"));
    }
    validate_custody_stat(&stat, expect_dir)
}

fn open_pinned_library(root: &OwnedFd, name: &str) -> Result<OwnedFd, DeviceError> {
    let c_name = CString::new(name).map_err(|_| DeviceError::BadLibraryCustody("lib_name"))?;
    // SAFETY: `root` is a verified open directory fd and `O_NOFOLLOW` blocks symlinks.
    let raw = unsafe {
        libc::openat(
            root.as_raw_fd(),
            c_name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw < 0 {
        return Err(DeviceError::Unavailable("library_not_found"));
    }
    // SAFETY: `raw` is a fresh open descriptor owned by this function.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    validate_fd_custody(&fd, false)?;
    Ok(fd)
}

fn dlopen_pinned(fd: &OwnedFd) -> Result<NonNull<c_void>, DeviceError> {
    let path = CString::new(format!("/proc/self/fd/{}", fd.as_raw_fd()))
        .map_err(|_| DeviceError::BadLibraryCustody("fd_path"))?;
    // SAFETY: `/proc/self/fd/<fd>` pins the already-verified regular file with local immediate binding.
    let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    NonNull::new(handle).ok_or(DeviceError::Unavailable("dlopen_failed"))
}

fn lookup_symbol(
    handle: NonNull<c_void>,
    name: &'static str,
) -> Result<NonNull<c_void>, DeviceError> {
    let c_name = CString::new(name).map_err(|_| DeviceError::MissingSymbol(name))?;
    // SAFETY: `handle` is an active `dlopen` handle and `c_name` is NUL-terminated.
    let sym = unsafe { libc::dlsym(handle.as_ptr(), c_name.as_ptr()) };
    NonNull::new(sym).ok_or(DeviceError::MissingSymbol(name))
}

struct LibHandle(NonNull<c_void>);

impl Drop for LibHandle {
    fn drop(&mut self) {
        // SAFETY: handle was returned by `dlopen` and is owned uniquely by this guard.
        unsafe {
            libc::dlclose(self.0.as_ptr());
        }
    }
}

/// Loaded WSL2 DXCore + D3D12 handles with reverse-order `dlclose` teardown.
/// Field drop order in Rust is declaration order: `d3d12_handle` closes before `dxcore_handle`.
pub struct Bindings {
    _d3d12_handle: LibHandle,
    _dxcore_handle: LibHandle,
    pub dxcore_create_factory: NonNull<c_void>,
    pub d3d12_create_device: NonNull<c_void>,
    pub d3d12_serialize_root_signature: NonNull<c_void>,
}

/// Validates custody of `root` and its WSL libraries, then loads `DXCore` and `D3D12`.
pub fn load(root: &OwnedFd) -> Result<Bindings, DeviceError> {
    let entries: Vec<(&'static str, String)> = ["LD_PRELOAD", "LD_LIBRARY_PATH", "LD_AUDIT"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok().map(|v| (key, v)))
        .collect();
    load_with_env_entries(root, entries.iter().map(|(k, v)| (*k, v.as_str())))
}

pub(crate) fn load_with_env<'a>(
    root: &OwnedFd,
    vars: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<Bindings, DeviceError> {
    load_with_env_entries(root, vars)
}

fn load_with_env_entries<'a>(
    root: &OwnedFd,
    vars: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<Bindings, DeviceError> {
    validate_loader_env(vars)?;
    validate_fd_custody(root, true)?;
    let dxcore_fd = open_pinned_library(root, "libdxcore.so")?;
    let d3d12_fd = open_pinned_library(root, "libd3d12.so")?;
    let _ = open_pinned_library(root, "libd3d12core.so");
    let dxcore_handle = LibHandle(dlopen_pinned(&dxcore_fd)?);
    let d3d12_handle = LibHandle(dlopen_pinned(&d3d12_fd)?);
    let dxcore_create_factory = lookup_symbol(dxcore_handle.0, "DXCoreCreateAdapterFactory")?;
    let d3d12_create_device = lookup_symbol(d3d12_handle.0, "D3D12CreateDevice")?;
    let d3d12_serialize_root_signature =
        lookup_symbol(d3d12_handle.0, "D3D12SerializeRootSignature")?;
    Ok(Bindings {
        _d3d12_handle: d3d12_handle,
        _dxcore_handle: dxcore_handle,
        dxcore_create_factory,
        d3d12_create_device,
        d3d12_serialize_root_signature,
    })
}

/// Low-level copy-queue device operations boundary separating COM FFI from state/policy logic.
pub trait D3d12BackendOps {
    fn create_default_buffer(&mut self, bytes: usize) -> Result<u64, DeviceError>;
    fn destroy_default_buffer(&mut self, handle: u64);
    fn submit_upload_slice(
        &mut self,
        handle: u64,
        offset: u64,
        src: &[u8],
        fence_value: u64,
    ) -> Result<(), DeviceError>;
    fn submit_readback_slice(
        &mut self,
        handle: u64,
        offset: u64,
        len: usize,
        fence_value: u64,
    ) -> Result<(), DeviceError>;
    fn copy_readback_bytes(&mut self, dst: &mut [u8]) -> Result<(), DeviceError>;
    fn get_completed_fence(&self) -> u64;
    fn reset_command_allocator(&mut self) -> Result<(), DeviceError>;
    fn mem_info(&self) -> Result<(u64, u64), DeviceError>;
}
