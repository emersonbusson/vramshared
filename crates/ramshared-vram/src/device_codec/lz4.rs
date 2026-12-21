// SPDX-License-Identifier: GPL-2.0-only
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-vram/src/device_codec/lz4.rs
//! Deterministic raw LZ4 blocks with strict page-sized decode bounds.

use super::PAGE_BYTES;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Lz4DecodeError;

pub type Lz4DecodeResult = Result<(), Lz4DecodeError>;

/// Maximum output length accepted for compressed LZ4 blocks (`< 3072`).
pub const LZ4_MAX_ENCODED_BYTES: usize = 3071;

/// Allocation-free deterministic LZ4 block encoder writing into caller-owned
/// scratch buffers (`table` = 4096 entries, `dst` >= 3072 bytes).
///
/// Returns `None` when the encoded form is not strictly smaller than 3072 bytes
/// or would overflow `dst`.
pub fn lz4_compress_into(src: &[u8], table: &mut [usize; 4096], dst: &mut [u8]) -> Option<usize> {
    const HASH_LOG: u32 = 12;
    const MIN_MATCH: usize = 4;
    if src.len() < 13 || src.len() > PAGE_BYTES || dst.is_empty() {
        return None;
    }
    table.fill(0);
    let mut out_len = 0usize;
    let limit = dst.len().min(LZ4_MAX_ENCODED_BYTES);
    let mut anchor = 0usize;
    let mut pos = 0usize;
    while pos + 12 <= src.len() {
        let sequence = u32::from_le_bytes([src[pos], src[pos + 1], src[pos + 2], src[pos + 3]]);
        let hash = (sequence.wrapping_mul(2_654_435_761) >> (32 - HASH_LOG)) as usize;
        let candidate = table[hash];
        table[hash] = pos + 1;
        if candidate == 0 {
            pos += 1;
            continue;
        }
        let match_pos = candidate - 1;
        let offset = pos.saturating_sub(match_pos);
        if offset == 0
            || offset > u16::MAX as usize
            || src[match_pos..match_pos + MIN_MATCH] != src[pos..pos + MIN_MATCH]
        {
            pos += 1;
            continue;
        }
        let mut match_len = MIN_MATCH;
        while pos + match_len < src.len() - 5 && src[match_pos + match_len] == src[pos + match_len]
        {
            match_len += 1;
        }
        let literal_len = pos - anchor;
        out_len = emit_sequence_into(
            dst,
            out_len,
            limit,
            &src[anchor..pos],
            literal_len,
            match_len,
            offset,
        )?;
        pos += match_len;
        anchor = pos;
    }
    let literal_len = src.len() - anchor;
    out_len = emit_last_literals_into(dst, out_len, limit, &src[anchor..], literal_len)?;
    (out_len <= LZ4_MAX_ENCODED_BYTES).then_some(out_len)
}

/// Deterministic LZ4 block encoder. Returns `None` when the encoded form is
/// not smaller than the 3072-byte compression cutoff.
pub fn lz4_compress_block(src: &[u8]) -> Option<Vec<u8>> {
    let mut table = vec![0usize; 4096];
    let mut scratch = [0u8; PAGE_BYTES];
    let table_arr: &mut [usize; 4096] = table.as_mut_slice().try_into().ok()?;
    let len = lz4_compress_into(src, table_arr, &mut scratch)?;
    Some(scratch[..len].to_vec())
}

fn push_byte(dst: &mut [u8], pos: usize, limit: usize, byte: u8) -> Option<usize> {
    if pos >= limit {
        return None;
    }
    dst[pos] = byte;
    Some(pos + 1)
}

fn push_slice(dst: &mut [u8], pos: usize, limit: usize, src: &[u8]) -> Option<usize> {
    let end = pos.checked_add(src.len())?;
    if end > limit {
        return None;
    }
    dst[pos..end].copy_from_slice(src);
    Some(end)
}

fn emit_length_into(dst: &mut [u8], mut pos: usize, limit: usize, len: usize) -> Option<usize> {
    if len < 15 {
        return Some(pos);
    }
    let mut remaining = len - 15;
    while remaining >= 255 {
        pos = push_byte(dst, pos, limit, 255)?;
        remaining -= 255;
    }
    push_byte(dst, pos, limit, remaining as u8)
}

fn emit_sequence_into(
    dst: &mut [u8],
    mut pos: usize,
    limit: usize,
    literals: &[u8],
    literal_len: usize,
    match_len: usize,
    offset: usize,
) -> Option<usize> {
    let token = ((literal_len.min(15) as u8) << 4) | (match_len.saturating_sub(4).min(15) as u8);
    pos = push_byte(dst, pos, limit, token)?;
    pos = emit_length_into(dst, pos, limit, literal_len)?;
    pos = push_slice(dst, pos, limit, literals)?;
    pos = push_slice(dst, pos, limit, &(offset as u16).to_le_bytes())?;
    emit_length_into(dst, pos, limit, match_len - 4)
}

fn emit_last_literals_into(
    dst: &mut [u8],
    mut pos: usize,
    limit: usize,
    literals: &[u8],
    literal_len: usize,
) -> Option<usize> {
    pos = push_byte(dst, pos, limit, (literal_len.min(15) as u8) << 4)?;
    pos = emit_length_into(dst, pos, limit, literal_len)?;
    push_slice(dst, pos, limit, literals)
}

/// Strict LZ4 block decoder. The output must be exactly 4096 bytes.
pub fn lz4_decompress_block(src: &[u8], dst: &mut [u8; PAGE_BYTES]) -> Lz4DecodeResult {
    let mut si = 0usize;
    let mut di = 0usize;
    while si < src.len() {
        let token = src[si];
        si += 1;
        let mut literal_len = usize::from(token >> 4);
        if literal_len == 15 {
            loop {
                let byte = *src.get(si).ok_or(Lz4DecodeError)?;
                si += 1;
                literal_len = literal_len
                    .checked_add(usize::from(byte))
                    .ok_or(Lz4DecodeError)?;
                if byte != 255 {
                    break;
                }
            }
        }
        let literal_end = si.checked_add(literal_len).ok_or(Lz4DecodeError)?;
        let copy_end = di.checked_add(literal_len).ok_or(Lz4DecodeError)?;
        if literal_end > src.len() || copy_end > dst.len() {
            return Err(Lz4DecodeError);
        }
        dst[di..copy_end].copy_from_slice(&src[si..literal_end]);
        si = literal_end;
        di = copy_end;
        if si == src.len() {
            break;
        }
        if si + 2 > src.len() {
            return Err(Lz4DecodeError);
        }
        let offset = usize::from(u16::from_le_bytes([src[si], src[si + 1]]));
        si += 2;
        if offset == 0 || offset > di {
            return Err(Lz4DecodeError);
        }
        let mut match_len = usize::from(token & 0x0F) + 4;
        if token & 0x0F == 15 {
            loop {
                let byte = *src.get(si).ok_or(Lz4DecodeError)?;
                si += 1;
                match_len = match_len
                    .checked_add(usize::from(byte))
                    .ok_or(Lz4DecodeError)?;
                if byte != 255 {
                    break;
                }
            }
        }
        let match_end = di.checked_add(match_len).ok_or(Lz4DecodeError)?;
        if match_end > dst.len() {
            return Err(Lz4DecodeError);
        }
        for index in 0..match_len {
            dst[di + index] = dst[di - offset + index];
        }
        di = match_end;
    }
    if di == dst.len() {
        Ok(())
    } else {
        Err(Lz4DecodeError)
    }
}
