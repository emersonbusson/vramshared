// Author: Emerson Busson
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-dxg/shaders/lz4_4k_cs50.hlsl
//
// HLSL cs_5_0 GPU Compute kernels for per-4KiB-page IEEE CRC32 + raw LZ4 block
// compression and decompression on DirectX 12 (WSL2 / AMD / Intel / NVIDIA).
//
// Wire contract (exact match with ramshared_vram::device_codec):
//   b0: uint page_count (1..=64)
//   t0: ByteAddressBuffer src_buf   (page_count * 4096 bytes)
//   u0: RWByteAddressBuffer dst_buf (page_count * 4096 bytes)
//   u1: RWByteAddressBuffer meta_buf (page_count * 16 bytes:
//       [0] = payload_len, [1] = ieee_crc32, [2] = encoding (1=Raw,2=Lz4), [3] = status (0=Ok,1=BadCrc,2=Corrupt))

cbuffer BatchParams : register(b0)
{
    uint g_page_count;
};

ByteAddressBuffer src_buf : register(t0);
RWByteAddressBuffer dst_buf : register(u0);
RWByteAddressBuffer meta_buf : register(u1);

static const uint PAGE_BYTES = 4096u;
static const uint PAGE_WORDS = 1024u;
static const uint MAX_COMPRESSED_LEN = 3584u;
static const uint MFLIMIT = 12u;
static const uint LAST_LITERALS = 5u;
static const uint ENCODING_RAW = 1u;
static const uint ENCODING_LZ4 = 2u;
static const uint STATUS_OK = 0u;
static const uint STATUS_BAD_CRC = 1u;
static const uint STATUS_CORRUPT = 2u;

groupshared uint s_in[1024];
groupshared uint s_out[1024];
groupshared uint s_ht[256];

uint read_in_u8(uint pos)
{
    return (s_in[pos >> 2u] >> ((pos & 3u) * 8u)) & 0xFFu;
}

uint read_out_u8(uint pos)
{
    return (s_out[pos >> 2u] >> ((pos & 3u) * 8u)) & 0xFFu;
}

void write_out_u8(uint pos, uint b)
{
    uint w = pos >> 2u;
    uint sh = (pos & 3u) * 8u;
    s_out[w] = (s_out[w] & ~(0xFFu << sh)) | ((b & 0xFFu) << sh);
}

uint read_in_u32(uint pos)
{
    return read_in_u8(pos)
         | (read_in_u8(pos + 1u) << 8u)
         | (read_in_u8(pos + 2u) << 16u)
         | (read_in_u8(pos + 3u) << 24u);
}

uint hash4(uint v)
{
    return ((v * 2654435761u) >> 24u) & 255u;
}

uint crc32_in(uint len)
{
    uint crc = 0xFFFFFFFFu;
    [loop]
    for (uint i = 0u; i < len; ++i)
    {
        crc ^= read_in_u8(i);
        [loop]
        for (uint b = 0u; b < 8u; ++b)
        {
            uint mask = 0u - (crc & 1u);
            crc = (crc >> 1u) ^ (0xEDB88320u & mask);
        }
    }
    return ~crc;
}

uint crc32_out(uint len)
{
    uint crc = 0xFFFFFFFFu;
    [loop]
    for (uint i = 0u; i < len; ++i)
    {
        crc ^= read_out_u8(i);
        [loop]
        for (uint b = 0u; b < 8u; ++b)
        {
            uint mask = 0u - (crc & 1u);
            crc = (crc >> 1u) ^ (0xEDB88320u & mask);
        }
    }
    return ~crc;
}

bool emit_len_ext(uint extra, inout uint op)
{
    uint rem = extra;
    [loop]
    while (rem >= 255u)
    {
        if (op >= MAX_COMPRESSED_LEN)
            return false;
        write_out_u8(op, 255u);
        op += 1u;
        rem -= 255u;
    }
    if (op >= MAX_COMPRESSED_LEN)
        return false;
    write_out_u8(op, rem);
    op += 1u;
    return true;
}

[numthreads(1, 1, 1)]
void ramshared_lz4_compress_cs(uint3 gid : SV_GroupID)
{
    uint page = gid.x;
    if (page >= g_page_count)
        return;

    uint base_byte = page * PAGE_BYTES;
    uint meta_off = page * 16u;

    [loop]
    for (uint i = 0u; i < PAGE_WORDS; ++i)
    {
        s_in[i] = src_buf.Load(base_byte + i * 4u);
        s_out[i] = 0u;
    }
    [loop]
    for (uint h = 0u; h < 256u; ++h)
    {
        s_ht[h] = 0xFFFFu;
    }

    uint anchor = 0u;
    uint ip = 0u;
    uint op = 0u;
    uint limit = PAGE_BYTES - MFLIMIT;
    uint match_limit = PAGE_BYTES - LAST_LITERALS;
    bool overflow = false;

    [loop]
    while (ip < limit)
    {
        uint v = read_in_u32(ip);
        uint h = hash4(v);
        uint ref_pos = s_ht[h];
        s_ht[h] = ip;

        if (ref_pos < ip && (ip - ref_pos) <= 65535u && read_in_u32(ref_pos) == v)
        {
            uint lit_len = ip - anchor;
            uint ml = 4u;
            [loop]
            while ((ip + ml) < match_limit && read_in_u8(ref_pos + ml) == read_in_u8(ip + ml))
            {
                ml += 1u;
            }
            uint m_extra = ml - 4u;
            uint tok = ((lit_len < 15u ? lit_len : 15u) << 4u)
                     | (m_extra < 15u ? m_extra : 15u);

            if (op >= MAX_COMPRESSED_LEN) { overflow = true; break; }
            write_out_u8(op, tok);
            op += 1u;

            if (lit_len >= 15u)
            {
                if (!emit_len_ext(lit_len - 15u, op)) { overflow = true; break; }
            }
            if ((op + lit_len + 2u) > MAX_COMPRESSED_LEN) { overflow = true; break; }
            [loop]
            for (uint k = 0u; k < lit_len; ++k)
            {
                write_out_u8(op, read_in_u8(anchor + k));
                op += 1u;
            }

            uint dist = ip - ref_pos;
            write_out_u8(op, dist & 0xFFu);
            write_out_u8(op + 1u, (dist >> 8u) & 0xFFu);
            op += 2u;

            if (m_extra >= 15u)
            {
                if (!emit_len_ext(m_extra - 15u, op)) { overflow = true; break; }
            }

            ip += ml;
            anchor = ip;
        }
        else
        {
            ip += 1u;
        }
    }

    if (!overflow)
    {
        uint tail = PAGE_BYTES - anchor;
        uint tok = (tail < 15u ? tail : 15u) << 4u;
        if (op >= MAX_COMPRESSED_LEN)
        {
            overflow = true;
        }
        else
        {
            write_out_u8(op, tok);
            op += 1u;
            if (tail >= 15u)
            {
                if (!emit_len_ext(tail - 15u, op))
                    overflow = true;
            }
            if (!overflow && (op + tail) <= MAX_COMPRESSED_LEN)
            {
                [loop]
                for (uint k = 0u; k < tail; ++k)
                {
                    write_out_u8(op, read_in_u8(anchor + k));
                    op += 1u;
                }
            }
            else
            {
                overflow = true;
            }
        }
    }

    if (!overflow && op > 0u && op <= MAX_COMPRESSED_LEN)
    {
        uint crc = crc32_out(op);
        uint words = (op + 3u) >> 2u;
        [loop]
        for (uint w = 0u; w < words; ++w)
        {
            dst_buf.Store(base_byte + w * 4u, s_out[w]);
        }
        meta_buf.Store(meta_off + 0u, op);
        meta_buf.Store(meta_off + 4u, crc);
        meta_buf.Store(meta_off + 8u, ENCODING_LZ4);
        meta_buf.Store(meta_off + 12u, STATUS_OK);
    }
    else
    {
        uint crc = crc32_in(PAGE_BYTES);
        [loop]
        for (uint w = 0u; w < PAGE_WORDS; ++w)
        {
            dst_buf.Store(base_byte + w * 4u, s_in[w]);
        }
        meta_buf.Store(meta_off + 0u, PAGE_BYTES);
        meta_buf.Store(meta_off + 4u, crc);
        meta_buf.Store(meta_off + 8u, ENCODING_RAW);
        meta_buf.Store(meta_off + 12u, STATUS_OK);
    }
}

[numthreads(1, 1, 1)]
void ramshared_lz4_decompress_cs(uint3 gid : SV_GroupID)
{
    uint page = gid.x;
    if (page >= g_page_count)
        return;

    uint base_byte = page * PAGE_BYTES;
    uint meta_off = page * 16u;
    uint src_len = meta_buf.Load(meta_off + 0u);
    uint expected_crc = meta_buf.Load(meta_off + 4u);
    uint encoding = meta_buf.Load(meta_off + 8u);

    if (src_len == 0u || src_len > PAGE_BYTES)
    {
        meta_buf.Store(meta_off + 12u, STATUS_CORRUPT);
        return;
    }

    uint in_words = (src_len + 3u) >> 2u;
    [loop]
    for (uint i = 0u; i < in_words; ++i)
    {
        s_in[i] = src_buf.Load(base_byte + i * 4u);
    }

    uint actual_crc = crc32_in(src_len);
    if (actual_crc != expected_crc)
    {
        meta_buf.Store(meta_off + 12u, STATUS_BAD_CRC);
        return;
    }

    if (encoding == ENCODING_RAW)
    {
        if (src_len != PAGE_BYTES)
        {
            meta_buf.Store(meta_off + 12u, STATUS_CORRUPT);
            return;
        }
        [loop]
        for (uint w = 0u; w < PAGE_WORDS; ++w)
        {
            dst_buf.Store(base_byte + w * 4u, s_in[w]);
        }
        meta_buf.Store(meta_off + 12u, STATUS_OK);
        return;
    }

    if (encoding != ENCODING_LZ4)
    {
        meta_buf.Store(meta_off + 12u, STATUS_CORRUPT);
        return;
    }

    [loop]
    for (uint z = 0u; z < PAGE_WORDS; ++z)
    {
        s_out[z] = 0u;
    }

    uint ip = 0u;
    uint op = 0u;
    bool corrupt = false;

    [loop]
    while (ip < src_len)
    {
        uint tok = read_in_u8(ip);
        ip += 1u;

        uint lit_len = tok >> 4u;
        if (lit_len == 15u)
        {
            [loop]
            while (true)
            {
                if (ip >= src_len) { corrupt = true; break; }
                uint ext = read_in_u8(ip);
                ip += 1u;
                lit_len += ext;
                if (ext != 255u) break;
            }
            if (corrupt) break;
        }

        if ((ip + lit_len) > src_len || (op + lit_len) > PAGE_BYTES)
        {
            corrupt = true;
            break;
        }
        [loop]
        for (uint k = 0u; k < lit_len; ++k)
        {
            write_out_u8(op, read_in_u8(ip));
            ip += 1u;
            op += 1u;
        }

        if (ip >= src_len)
            break;

        if ((ip + 2u) > src_len)
        {
            corrupt = true;
            break;
        }
        uint dist = read_in_u8(ip) | (read_in_u8(ip + 1u) << 8u);
        ip += 2u;
        if (dist == 0u || dist > op)
        {
            corrupt = true;
            break;
        }

        uint ml = (tok & 15u) + 4u;
        if ((tok & 15u) == 15u)
        {
            [loop]
            while (true)
            {
                if (ip >= src_len) { corrupt = true; break; }
                uint ext = read_in_u8(ip);
                ip += 1u;
                ml += ext;
                if (ext != 255u) break;
            }
            if (corrupt) break;
        }

        if ((op + ml) > PAGE_BYTES)
        {
            corrupt = true;
            break;
        }
        [loop]
        for (uint m = 0u; m < ml; ++m)
        {
            write_out_u8(op, read_out_u8(op - dist));
            op += 1u;
        }
    }

    if (corrupt || op != PAGE_BYTES)
    {
        meta_buf.Store(meta_off + 12u, STATUS_CORRUPT);
        return;
    }

    [loop]
    for (uint w = 0u; w < PAGE_WORDS; ++w)
    {
        dst_buf.Store(base_byte + w * 4u, s_out[w]);
    }
    meta_buf.Store(meta_off + 12u, STATUS_OK);
}
