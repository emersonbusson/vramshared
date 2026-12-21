// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/stress/campaign/linux/mapping.rs
//! The private anonymous test range that may be advised with MADV_PAGEOUT.

#![allow(
    unsafe_code,
    reason = "the exact owned page range is the only Linux FFI surface"
)]

use std::io;
use std::ptr::NonNull;

use super::{CHUNK, PAGE, fill_deterministic_compressible_page};

pub(super) fn uses_4k_pages() -> bool {
    // SAFETY: sysconf reads a process-independent constant and takes no pointer.
    unsafe { libc::sysconf(libc::_SC_PAGESIZE) == PAGE as libc::c_long }
}

pub(super) struct Mapping(NonNull<u8>);

impl Mapping {
    pub(super) fn new(index: usize) -> io::Result<Self> {
        // SAFETY: This creates an independent, read/write anonymous mapping of exactly CHUNK bytes.
        let addr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                CHUNK as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if addr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let Some(addr) = NonNull::new(addr.cast::<u8>()) else {
            // SAFETY: A successful zero-address mapping still belongs to this call.
            unsafe { libc::munmap(addr, CHUNK as usize) };
            return Err(io::Error::from_raw_os_error(libc::EFAULT));
        };
        let mapping = Self(addr);
        // SAFETY: The successful mapping is live and exclusively borrowed for initialization.
        let buffer = unsafe { std::slice::from_raw_parts_mut(addr.as_ptr(), CHUNK as usize) };
        for (page, bytes) in buffer.as_chunks_mut::<PAGE>().0.iter_mut().enumerate() {
            fill_deterministic_compressible_page(bytes, index, page);
        }
        Ok(mapping)
    }

    pub(super) fn bytes(&self) -> &[u8] {
        // SAFETY: The read-only borrow cannot outlive the initialized mapping.
        unsafe { std::slice::from_raw_parts(self.0.as_ptr(), CHUNK as usize) }
    }

    pub(super) fn pageout(&mut self) -> io::Result<u64> {
        // SAFETY: This bounded advice targets only this exclusively owned mapping.
        if unsafe { libc::madvise(self.0.as_ptr().cast(), CHUNK as usize, libc::MADV_PAGEOUT) } != 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut residency = [0u8; CHUNK as usize / PAGE];
        // SAFETY: The mapping is still live and residency holds one byte per 4 KiB page.
        if unsafe {
            libc::mincore(
                self.0.as_ptr().cast(),
                CHUNK as usize,
                residency.as_mut_ptr(),
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(residency.iter().filter(|flags| *flags & 1 == 0).count() as u64 * PAGE as u64)
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: This is the unique owner of the exact address and length returned by mmap.
        unsafe { libc::munmap(self.0.as_ptr().cast(), CHUNK as usize) };
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::super::verify_sampled_chunk_pages;
    use super::*;

    #[test]
    fn resident_mapping_preserves_every_page_identity() {
        if !uses_4k_pages() {
            return;
        }
        let index = 7;
        let mapping = Mapping::new(index).unwrap();
        let pages = CHUNK as usize / PAGE;
        assert_eq!(mapping.bytes().len(), CHUNK as usize);
        assert_eq!(
            verify_sampled_chunk_pages(mapping.bytes(), index, 1),
            (pages, 0)
        );
        assert_eq!(
            verify_sampled_chunk_pages(mapping.bytes(), index + 1, 1),
            (pages, pages)
        );
    }
}
