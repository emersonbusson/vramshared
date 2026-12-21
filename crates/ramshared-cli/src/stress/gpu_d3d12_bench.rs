// Author: Emerson Busson
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/stress/gpu_d3d12_bench.rs
//! Isolated non-swap-mutating AMD/WSL2 D3D12 carve-out placement (`B1`) and
//! GPU Compute Shader LZ4 qualification (`ramshared bench --gpu-d3d12`).
//!
//! Keeps pure CLI argument parsing, realistic-entropy 4 KiB page generation,
//! and JSON/TTY reporting separated from the live hardware executor in
//! `live_runner.rs`.

#[cfg(target_os = "linux")]
mod live_runner;

use std::io::Write;
use std::process::ExitCode;

use serde::Serialize;

#[cfg(target_os = "linux")]
pub(crate) const MIB: u64 = 1024 * 1024;
pub const MIN_GPU_D3D12_BENCH_MIB: u64 = 64;
pub const MAX_GPU_D3D12_BENCH_MIB: u64 = 512;
pub const DEFAULT_GPU_D3D12_BENCH_MIB: u64 = 500;
const PAGE_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuD3d12BenchMode {
    Compute,
    Copy,
    Both,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GpuD3d12BenchArgs {
    pub mib: u64,
    pub mode: GpuD3d12BenchMode,
    pub json: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct GpuD3d12BenchReport {
    pub verdict: String,
    pub adapter_name: String,
    pub adapter_kind: String,
    pub adapter_luid: String,
    pub uma: Option<bool>,
    pub cache_coherent_uma: Option<bool>,
    pub dedicated_total_mib: f64,
    pub requested_mib: u64,
    pub allocated_mib: f64,
    pub placement_verified: bool,
    pub placement_reason: String,
    pub canary_dedicated_delta_mib: f64,
    pub canary_shared_delta_mib: f64,
    pub dedicated_before_mib: f64,
    pub dedicated_peak_mib: f64,
    pub dedicated_after_mib: f64,
    pub shared_before_mib: f64,
    pub shared_peak_mib: f64,
    pub shared_after_mib: f64,
    pub compute_lz4_compress_mib_s: Option<f64>,
    pub compute_lz4_decompress_mib_s: Option<f64>,
    pub compute_lz4_ratio: Option<f64>,
    pub compute_pages_lz4: u64,
    pub compute_pages_raw: u64,
    pub compute_cpu_interop_verified: bool,
    pub copy_lz4_compress_mib_s: Option<f64>,
    pub copy_lz4_decompress_mib_s: Option<f64>,
    pub copy_lz4_ratio: Option<f64>,
    pub pages_verified: u64,
    pub sha256_mismatches: u64,
    pub gpu_errors: u64,
}

pub fn wants_gpu_d3d12(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "--gpu-d3d12")
}

pub fn parse_gpu_d3d12_args(args: &[String]) -> Result<GpuD3d12BenchArgs, String> {
    let mut saw_gpu = false;
    let mut mib = DEFAULT_GPU_D3D12_BENCH_MIB;
    let mut mode = GpuD3d12BenchMode::Both;
    let mut json = false;
    let mut i = 0;

    while i < args.len() {
        match args[i].as_str() {
            "--gpu-d3d12" => saw_gpu = true,
            "--json" => json = true,
            "--mib" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "--mib requires an integer in 64..=512".to_string())?;
                mib = raw.parse::<u64>().map_err(|_| {
                    "invalid --mib value (expected integer in 64..=512)".to_string()
                })?;
                if !(MIN_GPU_D3D12_BENCH_MIB..=MAX_GPU_D3D12_BENCH_MIB).contains(&mib) {
                    return Err(format!(
                        "--mib must be within {MIN_GPU_D3D12_BENCH_MIB}..={MAX_GPU_D3D12_BENCH_MIB} MiB (got {mib})"
                    ));
                }
            }
            "--mode" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or_else(|| "--mode requires one of compute|copy|both".to_string())?;
                mode = match raw.as_str() {
                    "compute" => GpuD3d12BenchMode::Compute,
                    "copy" => GpuD3d12BenchMode::Copy,
                    "both" => GpuD3d12BenchMode::Both,
                    other => {
                        return Err(format!(
                            "invalid --mode {other:?} (expected compute, copy, or both)"
                        ));
                    }
                };
            }
            other => {
                return Err(format!(
                    "--gpu-d3d12 cannot be combined with unsupported or swap-pressure option {other:?}"
                ));
            }
        }
        i += 1;
    }

    if !saw_gpu {
        return Err("--gpu-d3d12 flag missing".to_string());
    }
    Ok(GpuD3d12BenchArgs { mib, mode, json })
}

/// Deterministic realistic-entropy 4 KiB page generator:
/// 60% compressible structured payload, 25% medium hybrid, 15% incompressible.
pub fn generate_realistic_page(page_idx: u64) -> [u8; PAGE_BYTES] {
    let mut page = [0u8; PAGE_BYTES];
    let bucket = page_idx % 20;
    let mut rng = page_idx
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        .wrapping_add(0x517c_c1b7_2722_0a95);
    if bucket < 12 {
        let pattern = b"{\"tier\":\"d3d12-carveout\",\"codec\":\"lz4\",\"status\":\"ok\",\"pad\":\"AAAAAAAAAAAAAAAA\"}\n";
        let mut off = 0usize;
        while off < PAGE_BYTES {
            let take = (PAGE_BYTES - off).min(pattern.len());
            page[off..off + take].copy_from_slice(&pattern[..take]);
            off += take;
        }
        page[0..8].copy_from_slice(&page_idx.to_le_bytes());
    } else if bucket < 17 {
        let pattern = b"RAMSHARED_MEDIUM_ENTROPY_BLOCK__";
        for chunk in page[..PAGE_BYTES / 2].chunks_mut(pattern.len()) {
            chunk.copy_from_slice(&pattern[..chunk.len()]);
        }
        page[0..8].copy_from_slice(&page_idx.to_le_bytes());
        for b in &mut page[PAGE_BYTES / 2..] {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
            *b = (rng >> 56) as u8;
        }
    } else {
        for b in &mut page {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
            *b = (rng >> 56) as u8;
        }
    }
    page
}

pub fn format_report(report: &GpuD3d12BenchReport, json: bool) -> String {
    if json {
        return serde_json::to_string_pretty(report).unwrap_or_else(|_| "{}".to_string());
    }
    let mut out = String::new();
    out.push_str(&format!(
        "D3D12 GPU Carve-Out Qualification — verdict={}\n",
        report.verdict
    ));
    out.push_str(&format!(
        "  Adapter:   {} ({}, LUID {}, dedicated={:.1} MiB, UMA={:?}, coherent={:?})\n",
        report.adapter_name,
        report.adapter_kind,
        report.adapter_luid,
        report.dedicated_total_mib,
        report.uma,
        report.cache_coherent_uma
    ));
    out.push_str(&format!(
        "  Placement: verified={} ({}) | canary dedicated={:+.1} MiB, shared={:+.1} MiB\n",
        report.placement_verified,
        report.placement_reason,
        report.canary_dedicated_delta_mib,
        report.canary_shared_delta_mib
    ));
    out.push_str(&format!(
        "  WDDM VRAM: dedicated before={:.1} -> peak={:.1} -> after={:.1} MiB | shared before={:.1} -> peak={:.1} -> after={:.1} MiB\n",
        report.dedicated_before_mib,
        report.dedicated_peak_mib,
        report.dedicated_after_mib,
        report.shared_before_mib,
        report.shared_peak_mib,
        report.shared_after_mib
    ));
    if let (Some(c), Some(d), Some(r)) = (
        report.compute_lz4_compress_mib_s,
        report.compute_lz4_decompress_mib_s,
        report.compute_lz4_ratio,
    ) {
        out.push_str(&format!(
            "  GPU HLSL LZ4 (d3d12-compute-lz4): compress={c:.1} MiB/s, decompress={d:.1} MiB/s, ratio={r:.2}:1 (lz4={}, raw={}, cpu_interop={})\n",
            report.compute_pages_lz4,
            report.compute_pages_raw,
            report.compute_cpu_interop_verified
        ));
    }
    if let (Some(c), Some(d), Some(r)) = (
        report.copy_lz4_compress_mib_s,
        report.copy_lz4_decompress_mib_s,
        report.copy_lz4_ratio,
    ) {
        out.push_str(&format!(
            "  CPU LZ4 + DMA (d3d12-copy-lz4):   compress={c:.1} MiB/s, decompress={d:.1} MiB/s, ratio={r:.2}:1\n",
        ));
    }
    out.push_str(&format!(
        "  Integrity: allocated={:.1} MiB, pages_verified={}, sha256_mismatches={}, gpu_errors={}\n",
        report.allocated_mib, report.pages_verified, report.sha256_mismatches, report.gpu_errors
    ));
    out
}

pub fn dispatch(args: &[String], stdout: &mut dyn Write, stderr: &mut dyn Write) -> ExitCode {
    #[cfg(target_os = "linux")]
    {
        dispatch_with(args, stdout, stderr, live_runner::run_live_linux)
    }
    #[cfg(not(target_os = "linux"))]
    {
        dispatch_with(args, stdout, stderr, |_| {
            Err((
                2,
                "--gpu-d3d12 qualification requires Linux/WSL2 /dev/dxg".to_string(),
            ))
        })
    }
}

fn dispatch_with<F>(
    args: &[String],
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
    runner: F,
) -> ExitCode
where
    F: FnOnce(&GpuD3d12BenchArgs) -> Result<(GpuD3d12BenchReport, u8), (u8, String)>,
{
    let parsed = match parse_gpu_d3d12_args(args) {
        Ok(p) => p,
        Err(err) => {
            let _ = writeln!(stderr, "error: {err}");
            return ExitCode::from(2);
        }
    };
    match runner(&parsed) {
        Ok((report, exit_code)) => {
            let _ = writeln!(stdout, "{}", format_report(&report, parsed.json));
            ExitCode::from(exit_code)
        }
        Err((exit_code, msg)) => {
            let _ = writeln!(stderr, "error: {msg}");
            ExitCode::from(exit_code)
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|x| (*x).to_string()).collect()
    }

    #[test]
    fn parses_valid_args_refuses_out_of_range_or_mixed_swap_flags() {
        assert!(!wants_gpu_d3d12(&s(&["--cascade"])));
        assert!(wants_gpu_d3d12(&s(&["--gpu-d3d12"])));

        let def = parse_gpu_d3d12_args(&s(&["--gpu-d3d12"])).expect("default");
        assert_eq!(def.mib, DEFAULT_GPU_D3D12_BENCH_MIB);
        assert_eq!(def.mode, GpuD3d12BenchMode::Both);
        assert!(!def.json);

        let full = parse_gpu_d3d12_args(&s(&[
            "--gpu-d3d12",
            "--mib",
            "500",
            "--mode",
            "compute",
            "--json",
        ]))
        .expect("compute 500");
        assert_eq!(full.mib, 500);
        assert_eq!(full.mode, GpuD3d12BenchMode::Compute);
        assert!(full.json);

        let copy = parse_gpu_d3d12_args(&s(&["--gpu-d3d12", "--mib", "64", "--mode", "copy"]))
            .expect("copy 64");
        assert_eq!(copy.mib, 64);
        assert_eq!(copy.mode, GpuD3d12BenchMode::Copy);

        // Adverse controls (#13):
        for bad in [
            s(&["--mib", "500"]),
            s(&["--gpu-d3d12", "--mib"]),
            s(&["--gpu-d3d12", "--mib", "abc"]),
            s(&["--gpu-d3d12", "--mib", "32"]),
            s(&["--gpu-d3d12", "--mib", "600"]),
            s(&["--gpu-d3d12", "--mode"]),
            s(&["--gpu-d3d12", "--mode", "vulkan"]),
            s(&["--gpu-d3d12", "--cascade"]),
            s(&["--gpu-d3d12", "--battery"]),
        ] {
            assert!(
                parse_gpu_d3d12_args(&bad).is_err(),
                "must refuse invalid args {bad:?}"
            );
        }

        let p_comp = generate_realistic_page(0);
        let p_med = generate_realistic_page(12);
        let p_incomp = generate_realistic_page(19);
        assert_ne!(p_comp, p_med);
        assert_ne!(p_med, p_incomp);
        assert_ne!(generate_realistic_page(0), generate_realistic_page(1));

        let rep = GpuD3d12BenchReport {
            verdict: "PASS_AMD_D3D12_CARVEOUT_VERIFIED".into(),
            adapter_name: "AMD Radeon(TM) Graphics".into(),
            adapter_kind: "integrated-uma".into(),
            adapter_luid: "0x00000000:0x000110a0".into(),
            uma: Some(true),
            cache_coherent_uma: Some(true),
            dedicated_total_mib: 2031.8,
            requested_mib: 500,
            allocated_mib: 500.0,
            placement_verified: true,
            placement_reason: "dedicated_carveout_verified".into(),
            canary_dedicated_delta_mib: 16.0,
            canary_shared_delta_mib: 0.0,
            dedicated_before_mib: 737.0,
            dedicated_peak_mib: 1237.0,
            dedicated_after_mib: 738.0,
            shared_before_mib: 254.0,
            shared_peak_mib: 255.0,
            shared_after_mib: 254.0,
            compute_lz4_compress_mib_s: Some(420.0),
            compute_lz4_decompress_mib_s: Some(610.0),
            compute_lz4_ratio: Some(2.4),
            compute_pages_lz4: 1000,
            compute_pages_raw: 150,
            compute_cpu_interop_verified: true,
            copy_lz4_compress_mib_s: Some(310.0),
            copy_lz4_decompress_mib_s: Some(500.0),
            copy_lz4_ratio: Some(2.4),
            pages_verified: 1150,
            sha256_mismatches: 0,
            gpu_errors: 0,
        };
        let txt = format_report(&rep, false);
        assert!(txt.contains("d3d12-compute-lz4"));
        assert!(txt.contains("d3d12-copy-lz4"));
        let js = format_report(&rep, true);
        assert!(js.contains("\"placement_verified\": true"));

        let mut out = Vec::new();
        let mut err = Vec::new();
        assert_eq!(
            dispatch(&s(&["--gpu-d3d12", "--mib", "600"]), &mut out, &mut err),
            ExitCode::from(2)
        );
        assert!(String::from_utf8_lossy(&err).contains("64..=512"));

        out.clear();
        err.clear();
        let rep_clone = rep.clone();
        assert_eq!(
            dispatch_with(&s(&["--gpu-d3d12", "--json"]), &mut out, &mut err, |_| {
                Ok((rep_clone, 0))
            }),
            ExitCode::SUCCESS
        );
        assert!(String::from_utf8_lossy(&out).contains("PASS_AMD_D3D12_CARVEOUT_VERIFIED"));

        out.clear();
        err.clear();
        assert_eq!(
            dispatch_with(&s(&["--gpu-d3d12"]), &mut out, &mut err, |_| {
                Err((4, "refused".to_string()))
            }),
            ExitCode::from(4)
        );
        assert!(String::from_utf8_lossy(&err).contains("refused"));
    }
}
