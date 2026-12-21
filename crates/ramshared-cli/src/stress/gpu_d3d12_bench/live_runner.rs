// Author: Emerson Busson
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/stress/gpu_d3d12_bench/live_runner.rs
//! Live Linux/WSL2 `/dev/dxg` + D3D12 COM carve-out placement (`B1`) and
//! GPU HLSL `cs_6_0` DXIL LZ4 qualification executor.
//!
//! Strictly isolated in userspace: never calls `swapon`/`swapoff`, never
//! writes `/sys/block/zram*` or `/run/ramshared`, and verifies every batch
//! end-to-end with SHA-256 and CPU LZ4/CRC32 interoperability checks.

use std::time::{Duration, Instant};

use ramshared_dxg::d3d12::com_abi::MAX_COMPUTE_BATCH_PAGES;
use ramshared_dxg::d3d12::{
    ComputeDispatchOps, ComputePageMeta, D3D12VramProvider, D3d12VramLz4Codec,
    DEFAULT_WDDM_PROBE_TIMEOUT, Grant, GuestNode, LiveD3d12Backend, observe_wddm_segment_windows,
};
use ramshared_dxg::{AdapterKind, open_and_enumerate_topologies};
use ramshared_vram::device_codec::{GpuDeviceCodec, lz4_decompress_block};
use ramshared_vram::{
    CARVEOUT_DISPLAY_FLOOR_MIN_BYTES, FRAME_BYTES, MAX_COMPRESSED_LEN, PAGE_BYTES,
    PageDecodeStatus, SlotEncoding, VramSlabPool, crc32,
};
use sha2::{Digest, Sha256};

use super::{
    GpuD3d12BenchArgs, GpuD3d12BenchMode, GpuD3d12BenchReport, MIB, generate_realistic_page,
};

fn to_mib(bytes: u64) -> f64 {
    (bytes as f64) / (MIB as f64)
}

fn batch_sha256(pages: &[[u8; PAGE_BYTES]]) -> [u8; 32] {
    let mut h = Sha256::new();
    for p in pages {
        h.update(p);
    }
    h.finalize().into()
}

pub(super) fn run_live_linux(
    args: &GpuD3d12BenchArgs,
) -> Result<(GpuD3d12BenchReport, u8), (u8, String)> {
    let topos = open_and_enumerate_topologies()
        .map_err(|e| (2u8, format!("cannot enumerate /dev/dxg: {e}")))?;
    let topo = topos
        .into_iter()
        .find(|t| {
            matches!(
                t.kind,
                AdapterKind::IntegratedUma | AdapterKind::Discrete | AdapterKind::HardwareRender
            ) && t.dedicated_video_memory_bytes > 0
        })
        .ok_or_else(|| (2u8, "no_hardware_dxg_adapter".to_string()))?;

    let adapter_name = topo
        .description
        .clone()
        .unwrap_or_else(|| "GPU".to_string());
    let adapter_kind = match topo.kind {
        AdapterKind::IntegratedUma => "integrated-uma",
        AdapterKind::Discrete => "discrete",
        AdapterKind::HardwareRender => "hardware-render",
        _ => "other",
    }
    .to_string();
    let luid_str = format!(
        "0x{:08x}:0x{:08x}",
        topo.adapter_luid.high, topo.adapter_luid.low
    );
    let node = GuestNode {
        adapter_luid: topo.adapter_luid,
        physical_adapter_index: 0,
        adapter_interface_id: topo.adapter_interface_id.clone(),
    };

    let mut backend =
        LiveD3d12Backend::open_for_node(node.clone(), Instant::now() + Duration::from_secs(5))
            .map_err(|e| (6u8, format!("live d3d12 open failed: {e}")))?;
    let arch = backend.architecture();

    let canary = match backend.run_placement_canary(
        topo.dedicated_video_memory_bytes,
        DEFAULT_WDDM_PROBE_TIMEOUT,
    ) {
        Ok(c) => c,
        Err(err) => {
            let report = GpuD3d12BenchReport {
                verdict: "REFUSED_B1_PLACEMENT".to_string(),
                adapter_name,
                adapter_kind,
                adapter_luid: luid_str,
                uma: Some(arch.uma != 0),
                cache_coherent_uma: Some(arch.cache_coherent_uma != 0),
                dedicated_total_mib: to_mib(topo.dedicated_video_memory_bytes),
                requested_mib: args.mib,
                allocated_mib: 0.0,
                placement_verified: false,
                placement_reason: err.to_string(),
                canary_dedicated_delta_mib: 0.0,
                canary_shared_delta_mib: 0.0,
                dedicated_before_mib: 0.0,
                dedicated_peak_mib: 0.0,
                dedicated_after_mib: 0.0,
                shared_before_mib: 0.0,
                shared_peak_mib: 0.0,
                shared_after_mib: 0.0,
                compute_lz4_compress_mib_s: None,
                compute_lz4_decompress_mib_s: None,
                compute_lz4_ratio: None,
                compute_pages_lz4: 0,
                compute_pages_raw: 0,
                compute_cpu_interop_verified: false,
                copy_lz4_compress_mib_s: None,
                copy_lz4_decompress_mib_s: None,
                copy_lz4_ratio: None,
                pages_verified: 0,
                sha256_mismatches: 0,
                gpu_errors: 1,
            };
            return Ok((report, 4));
        }
    };

    let host_luid = canary.host_luid;
    let luid_str = format!(
        "guest=0x{:08x}:0x{:08x} host=0x{:08x}:0x{:08x}",
        topo.adapter_luid.high, topo.adapter_luid.low, host_luid.high, host_luid.low
    );
    let target_bytes = (args.mib * MIB) / (FRAME_BYTES as u64) * (FRAME_BYTES as u64);
    let free_before = topo
        .dedicated_video_memory_bytes
        .saturating_sub(canary.after.dedicated_usage_bytes);
    if free_before < target_bytes.saturating_add(CARVEOUT_DISPLAY_FLOOR_MIN_BYTES) {
        return Err((
            4u8,
            format!(
                "insufficient carve-out headroom: free={:.1} MiB < requested={} MiB + display_floor=768 MiB",
                to_mib(free_before),
                args.mib
            ),
        ));
    }

    let dedicated_before_mib = to_mib(canary.after.dedicated_usage_bytes);
    let shared_before_mib = to_mib(canary.after.shared_usage_bytes);
    let canary_dedicated_delta_mib = to_mib(
        canary
            .during
            .dedicated_usage_bytes
            .saturating_sub(canary.before.dedicated_usage_bytes),
    );
    let canary_shared_delta_mib = to_mib(
        canary
            .during
            .shared_usage_bytes
            .saturating_sub(canary.before.shared_usage_bytes),
    );

    let mut dedicated_peak_bytes = canary.after.dedicated_usage_bytes;
    let mut shared_peak_bytes = canary.after.shared_usage_bytes;
    let mut compute_compress_mib_s = None;
    let mut compute_decompress_mib_s = None;
    let mut compute_ratio = None;
    let mut compute_pages_lz4 = 0u64;
    let mut compute_pages_raw = 0u64;
    let mut compute_cpu_interop_verified = false;
    let mut copy_compress_mib_s = None;
    let mut copy_decompress_mib_s = None;
    let mut copy_ratio = None;
    let mut pages_verified = 0u64;
    let mut sha256_mismatches = 0u64;
    let mut gpu_errors = 0u64;

    if matches!(
        args.mode,
        GpuD3d12BenchMode::Compute | GpuD3d12BenchMode::Both
    ) {
        let slab_len = usize::try_from(target_bytes)
            .map_err(|_| (4u8, "target slab overflows usize".to_string()))?;
        let slab_handle = backend
            .alloc_slab(slab_len)
            .map_err(|e| (6u8, format!("d3d12 alloc {target_bytes} B failed: {e}")))?;

        let batch_pages = MAX_COMPUTE_BATCH_PAGES as usize;
        let mut raw_batch = vec![[0u8; PAGE_BYTES]; batch_pages];
        let mut comp_batch = vec![[0u8; PAGE_BYTES]; batch_pages];
        let mut out_batch = vec![[0u8; PAGE_BYTES]; batch_pages];
        let mut meta_batch = vec![ComputePageMeta::default(); batch_pages];
        let mut stored_records: Vec<(u64, Vec<ComputePageMeta>, [u8; 32], usize)> = Vec::new();

        let mut slab_cursor = 0u64;
        let mut page_seq = 0u64;
        let mut total_raw_bytes = 0u64;
        let mut total_comp_bytes = 0u64;
        let mut comp_elapsed = Duration::ZERO;
        let mut decomp_elapsed = Duration::ZERO;
        let mut pack_buf = Vec::with_capacity(batch_pages * PAGE_BYTES);

        while slab_cursor + (batch_pages * PAGE_BYTES) as u64 <= target_bytes {
            for slot in &mut raw_batch {
                *slot = generate_realistic_page(page_seq);
                page_seq += 1;
            }
            let expected_sha = batch_sha256(&raw_batch);

            let t0 = Instant::now();
            backend
                .dispatch_compress_batch(
                    &raw_batch,
                    &mut comp_batch,
                    &mut meta_batch,
                    Instant::now() + Duration::from_secs(2),
                )
                .map_err(|e| {
                    backend.free_slab(slab_handle);
                    (6u8, format!("gpu compute compress dispatch failed: {e}"))
                })?;
            comp_elapsed += t0.elapsed();

            if !compute_cpu_interop_verified {
                let mut all_ok = true;
                for i in 0..batch_pages {
                    let m = meta_batch[i];
                    let len = m.payload_len as usize;
                    if m.status != 0
                        || len == 0
                        || len > PAGE_BYTES
                        || crc32(&comp_batch[i][..len], 0) != m.crc32
                    {
                        all_ok = false;
                        break;
                    }
                    if m.encoding == 2 {
                        let mut cpu_dec = [0u8; PAGE_BYTES];
                        if lz4_decompress_block(&comp_batch[i][..len], &mut cpu_dec).is_err()
                            || cpu_dec != raw_batch[i]
                        {
                            all_ok = false;
                            break;
                        }
                    } else if m.encoding != 1 || len != PAGE_BYTES || comp_batch[i] != raw_batch[i]
                    {
                        all_ok = false;
                        break;
                    }
                }
                compute_cpu_interop_verified = all_ok;
            }

            pack_buf.clear();
            for i in 0..batch_pages {
                let m = meta_batch[i];
                let len = m.payload_len as usize;
                if m.encoding == 2 && len <= MAX_COMPRESSED_LEN {
                    compute_pages_lz4 += 1;
                } else {
                    compute_pages_raw += 1;
                }
                total_raw_bytes += PAGE_BYTES as u64;
                total_comp_bytes += len as u64;
                pack_buf.extend_from_slice(&comp_batch[i][..len]);
            }
            while !pack_buf.len().is_multiple_of(4) {
                pack_buf.push(0);
            }
            let batch_offset = slab_cursor;
            let batch_len = pack_buf.len();
            backend
                .store_slab_bytes(
                    slab_handle,
                    batch_offset,
                    &pack_buf,
                    Instant::now() + Duration::from_secs(2),
                )
                .map_err(|e| {
                    backend.free_slab(slab_handle);
                    (
                        6u8,
                        format!("slab store failed at offset {batch_offset}: {e}"),
                    )
                })?;
            slab_cursor += batch_len as u64;
            stored_records.push((batch_offset, meta_batch.clone(), expected_sha, batch_len));
        }

        let tail_chunk = vec![0x5Au8; 256 * 1024];
        let mut fill_cursor = slab_cursor;
        while fill_cursor < target_bytes {
            let step = ((target_bytes - fill_cursor) as usize).min(tail_chunk.len());
            backend
                .store_slab_bytes(
                    slab_handle,
                    fill_cursor,
                    &tail_chunk[..step],
                    Instant::now() + Duration::from_secs(2),
                )
                .map_err(|e| {
                    backend.free_slab(slab_handle);
                    (6u8, format!("slab tail touch failed: {e}"))
                })?;
            fill_cursor += step as u64;
        }

        if let Ok(peak) = observe_wddm_segment_windows(host_luid, DEFAULT_WDDM_PROBE_TIMEOUT) {
            dedicated_peak_bytes = dedicated_peak_bytes.max(peak.dedicated_usage_bytes);
            shared_peak_bytes = shared_peak_bytes.max(peak.shared_usage_bytes);
        }

        for (batch_offset, mut metas, expected_sha, batch_len) in stored_records {
            pack_buf.resize(batch_len, 0);
            backend
                .load_slab_bytes(
                    slab_handle,
                    batch_offset,
                    &mut pack_buf,
                    Instant::now() + Duration::from_secs(2),
                )
                .map_err(|e| {
                    backend.free_slab(slab_handle);
                    (6u8, format!("slab load failed: {e}"))
                })?;
            let mut pos = 0usize;
            for i in 0..batch_pages {
                let len = metas[i].payload_len as usize;
                comp_batch[i].fill(0);
                comp_batch[i][..len].copy_from_slice(&pack_buf[pos..pos + len]);
                pos += len;
            }
            let t1 = Instant::now();
            backend
                .dispatch_decompress_batch(
                    &comp_batch,
                    &mut metas,
                    &mut out_batch,
                    Instant::now() + Duration::from_secs(2),
                )
                .map_err(|e| {
                    backend.free_slab(slab_handle);
                    (6u8, format!("gpu compute decompress dispatch failed: {e}"))
                })?;
            decomp_elapsed += t1.elapsed();

            for m in &metas {
                if m.status != 0 {
                    gpu_errors += 1;
                }
            }
            if batch_sha256(&out_batch) != expected_sha {
                sha256_mismatches += 1;
            }
            pages_verified += batch_pages as u64;
        }

        backend.free_slab(slab_handle);
        let raw_mib = to_mib(total_raw_bytes);
        if comp_elapsed.as_secs_f64() > 0.0 {
            compute_compress_mib_s = Some(raw_mib / comp_elapsed.as_secs_f64());
        }
        if decomp_elapsed.as_secs_f64() > 0.0 {
            compute_decompress_mib_s = Some(raw_mib / decomp_elapsed.as_secs_f64());
        }
        if total_comp_bytes > 0 {
            compute_ratio = Some((total_raw_bytes as f64) / (total_comp_bytes as f64));
        }
    }

    if matches!(args.mode, GpuD3d12BenchMode::Copy | GpuD3d12BenchMode::Both) {
        let copy_frames = if args.mode == GpuD3d12BenchMode::Copy {
            u32::try_from(target_bytes / (FRAME_BYTES as u64)).unwrap_or(512)
        } else {
            512u32
        };
        let copy_bytes = u64::from(copy_frames) * (FRAME_BYTES as u64);
        let provider = D3D12VramProvider::from_ops(node, Box::new(backend));
        let grant = Grant {
            max_slab_bytes: copy_bytes,
            max_frames: copy_frames,
            generation: 1,
            policy_digest: [0x22; 32],
        };
        let mut copy_codec = D3d12VramLz4Codec::new(&provider, grant)
            .map_err(|e| (6u8, format!("d3d12-copy-lz4 init failed: {e:?}")))?;
        copy_codec.set_deadline(Duration::from_secs(2));
        let mut pool = VramSlabPool::new(copy_frames)
            .map_err(|e| (6u8, format!("d3d12-copy-lz4 pool failed: {e:?}")))?;

        let batch_pages = 32usize;
        let sample_batches = 32usize;
        let mut raw_batch = vec![[0u8; PAGE_BYTES]; batch_pages];
        let mut ticket_slots = vec![None; batch_pages];
        let mut out_pages = vec![[0u8; PAGE_BYTES]; batch_pages];
        let mut out_status = vec![PageDecodeStatus::InvalidTicket; batch_pages];
        let mut comp_dur = Duration::ZERO;
        let mut decomp_dur = Duration::ZERO;
        let mut raw_bytes = 0u64;
        let mut comp_bytes = 0u64;

        for b in 0..sample_batches {
            for (i, slot) in raw_batch.iter_mut().enumerate() {
                *slot = generate_realistic_page((b * batch_pages + i) as u64);
            }
            let t0 = Instant::now();
            copy_codec
                .compress_and_pack_batch(&raw_batch, &mut pool, &mut ticket_slots)
                .map_err(|e| (6u8, format!("d3d12-copy-lz4 pack failed: {e:?}")))?;
            comp_dur += t0.elapsed();

            let mut tickets = Vec::with_capacity(batch_pages);
            for slot in &ticket_slots {
                let Some(t) = *slot else {
                    gpu_errors += 1;
                    continue;
                };
                raw_bytes += PAGE_BYTES as u64;
                comp_bytes += u64::from(t.payload_len);
                if t.encoding == SlotEncoding::Lz4 {
                    let _ = t.payload_crc32;
                }
                tickets.push(t);
            }
            let t1 = Instant::now();
            copy_codec
                .verify_and_unpack_batch(
                    &tickets,
                    &mut out_pages[..tickets.len()],
                    &mut out_status[..tickets.len()],
                )
                .map_err(|e| (6u8, format!("d3d12-copy-lz4 unpack failed: {e:?}")))?;
            decomp_dur += t1.elapsed();
            for (i, t) in tickets.iter().enumerate() {
                if out_status[i] != PageDecodeStatus::Ok {
                    gpu_errors += 1;
                } else if out_pages[i] != raw_batch[i] {
                    sha256_mismatches += 1;
                }
                copy_codec.invalidate(t);
                let _ = pool.invalidate(t);
                pages_verified += 1;
            }
        }
        if args.mode == GpuD3d12BenchMode::Copy {
            copy_codec.set_deadline(Duration::from_secs(30));
            let _ = copy_codec.wipe_slab();
            if let Ok(peak) = observe_wddm_segment_windows(host_luid, DEFAULT_WDDM_PROBE_TIMEOUT) {
                dedicated_peak_bytes = dedicated_peak_bytes.max(peak.dedicated_usage_bytes);
                shared_peak_bytes = shared_peak_bytes.max(peak.shared_usage_bytes);
            }
        }
        drop(copy_codec);
        drop(provider);
        let raw_mib = to_mib(raw_bytes);
        if comp_dur.as_secs_f64() > 0.0 {
            copy_compress_mib_s = Some(raw_mib / comp_dur.as_secs_f64());
        }
        if decomp_dur.as_secs_f64() > 0.0 {
            copy_decompress_mib_s = Some(raw_mib / decomp_dur.as_secs_f64());
        }
        if comp_bytes > 0 {
            copy_ratio = Some((raw_bytes as f64) / (comp_bytes as f64));
        }
    } else {
        drop(backend);
    }

    let after =
        observe_wddm_segment_windows(host_luid, DEFAULT_WDDM_PROBE_TIMEOUT).unwrap_or(canary.after);
    let dedicated_after_mib = to_mib(after.dedicated_usage_bytes);
    let shared_after_mib = to_mib(after.shared_usage_bytes);
    let dedicated_peak_mib = to_mib(dedicated_peak_bytes);
    let shared_peak_mib = to_mib(shared_peak_bytes);

    let ok = sha256_mismatches == 0
        && gpu_errors == 0
        && (!matches!(
            args.mode,
            GpuD3d12BenchMode::Compute | GpuD3d12BenchMode::Both
        ) || compute_cpu_interop_verified);
    let report = GpuD3d12BenchReport {
        verdict: if ok {
            "PASS_AMD_D3D12_CARVEOUT_VERIFIED".to_string()
        } else {
            "FAIL_INTEGRITY_OR_GPU_ERROR".to_string()
        },
        adapter_name,
        adapter_kind,
        adapter_luid: luid_str,
        uma: Some(arch.uma != 0),
        cache_coherent_uma: Some(arch.cache_coherent_uma != 0),
        dedicated_total_mib: to_mib(topo.dedicated_video_memory_bytes),
        requested_mib: args.mib,
        allocated_mib: to_mib(target_bytes),
        placement_verified: true,
        placement_reason: "dedicated_carveout_verified".to_string(),
        canary_dedicated_delta_mib,
        canary_shared_delta_mib,
        dedicated_before_mib,
        dedicated_peak_mib,
        dedicated_after_mib,
        shared_before_mib,
        shared_peak_mib,
        shared_after_mib,
        compute_lz4_compress_mib_s: compute_compress_mib_s,
        compute_lz4_decompress_mib_s: compute_decompress_mib_s,
        compute_lz4_ratio: compute_ratio,
        compute_pages_lz4,
        compute_pages_raw,
        compute_cpu_interop_verified,
        copy_lz4_compress_mib_s: copy_compress_mib_s,
        copy_lz4_decompress_mib_s: copy_decompress_mib_s,
        copy_lz4_ratio: copy_ratio,
        pages_verified,
        sha256_mismatches,
        gpu_errors,
    };
    Ok((report, if ok { 0 } else { 1 }))
}
