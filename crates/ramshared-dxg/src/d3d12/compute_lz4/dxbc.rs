// Author: Emerson Busson
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-dxg/src/d3d12/compute_lz4/dxbc.rs
//! Precompiled, signed HLSL `cs_6_0` DXIL (DXBC container) GPU compute shaders
//! for per-4KiB-page IEEE CRC32 + raw LZ4 block compression and decompression.

/// Minimum valid DXBC/DXIL container header size (magic + 16-byte hash + version + total_len + chunk_count).
pub const DXBC_MIN_HEADER_BYTES: usize = 32;
/// Maximum allowed embedded shader container size (`256 KiB`).
pub const DXBC_MAX_BLOB_BYTES: usize = 256 * 1024;

/// Compiled & signed (`cs_6_0` DXIL) from `crates/ramshared-dxg/shaders/lz4_4k_cs50.hlsl`
/// (`ramshared_lz4_compress_cs`).
pub const EMBEDDED_LZ4_COMPRESS_DXBC: &[u8] =
    include_bytes!("../../../shaders/lz4_4k_compress_cs60.dxil");

/// Compiled & signed (`cs_6_0` DXIL) from `crates/ramshared-dxg/shaders/lz4_4k_cs50.hlsl`
/// (`ramshared_lz4_decompress_cs`).
pub const EMBEDDED_LZ4_DECOMPRESS_DXBC: &[u8] =
    include_bytes!("../../../shaders/lz4_4k_decompress_cs60.dxil");

/// Validates a signed DXBC/DXIL container header (`"DXBC"` magic, non-zero
/// 16-byte signature digest, version `1`, exact total length matching
/// `blob.len()`, non-zero chunk count, and bounded size).
pub fn validate_embedded_dxbc_image(blob: &[u8]) -> bool {
    if blob.len() < DXBC_MIN_HEADER_BYTES || blob.len() > DXBC_MAX_BLOB_BYTES {
        return false;
    }
    if &blob[0..4] != b"DXBC" {
        return false;
    }
    if !blob[4..20].iter().any(|&b| b != 0) {
        return false;
    }
    let version = u32::from_le_bytes([blob[20], blob[21], blob[22], blob[23]]);
    let total_len = u32::from_le_bytes([blob[24], blob[25], blob[26], blob[27]]) as usize;
    let chunk_count = u32::from_le_bytes([blob[28], blob[29], blob[30], blob[31]]);
    version == 1 && total_len == blob.len() && chunk_count > 0
}
