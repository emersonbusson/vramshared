// SPDX-License-Identifier: MIT
// Copyright (c) 2024-2026 Emerson Busson. All rights reserved.
// Author: Emerson Busson
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/monitor/dashboard/tests.rs
//! Shared fixtures and test-suite composition for `monitor::dashboard`.
//!
//! Focused behavior suites live in `tests/*.rs` so every test module stays
//! well below the 1,000-line review budget while preserving all test paths.
#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use super::*;
use crate::monitor::model::{
    CgroupMemoryObservation, ControlPlaneObservation, HyperVBalloonObservation, MemoryObservation,
    MemoryScope, ProcessMemoryTotals, TierDeviceNames,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::{Map, json};

fn active_cache_observation() -> Observation {
    let status: Map<String, serde_json::Value> = serde_json::from_value(json!({
        "cache_state": "ACTIVE",
        "capacity": {
            "cache_target_kib": 33792u64,
            "logical_capacity_kib": 4194304u64,
            "vram_cached_kib": 0u64,
            "gpu_headroom_kib": 2786304u64
        },
        "cache_hits": 0u64,
        "cache_fallback_reads": 48u64,
        "origin_cache_io": {"cache_read_bytes": 0u64},
        "gpu_cache": {
            "schema_version": 1u8,
            "sampled_at_unix_ms": 1u64,
            "codec": {"capability": "raw_only", "state": "raw_only", "refusal_reason": "no-provider-codec"},
            "logical_cached_bytes": 466944u64,
            "physical_cache_slab_bytes": 0u64,
            "codec_workspace_bytes": 0u64,
            "compressed_payload_bytes": 0u64,
            "raw_payload_bytes": 0u64,
            "metadata_bytes": 0u64,
            "raw_bypass_bytes": 466944u64,
            "codec_integrity_errors": 0u64,
            "codec_decode_errors": 0u64,
            "codec_timeouts": 0u64
        },
        "tiers": {
            "zram": {"used_kib": 921600u64, "size_kib": 2097152u64},
            "disk": {"used_kib": 6600000u64, "size_kib": 8388608u64}
        },
        "protection_state": "READY",
        "origin_state": "READY",
        "overall_state": "GUARDED"
    }))
    .expect("status fixture");
    Observation {
        status: status.into_iter().collect(),
        epoch_ms: 1,
        sample_age_ms: 0,
        memory_scope: MemoryScope::Wsl2,
        mem: MemoryObservation {
            total_kib: Some(16 * 1024 * 1024),
            available_kib: Some(5 * 1024 * 1024),
            swap_total_kib: Some(14 * 1024 * 1024),
            swap_free_kib: Some(6 * 1024 * 1024),
            ..MemoryObservation::default()
        },
        cgroup_memory: CgroupMemoryObservation::default(),
        hyperv_balloon: HyperVBalloonObservation::default(),
        process_totals: ProcessMemoryTotals::default(),
        control_plane: ControlPlaneObservation {
            memory_psi_available: true,
            memory_psi_full_avg10: 0.07,
            memory_psi_some_avg10: 0.07,
            memory_psi_full_avg60: 0.04,
            memory_psi_full_avg300: 0.0,
            ..ControlPlaneObservation::default()
        },
        gpu: None,
        tier_devices: TierDeviceNames::default(),
        zram_cpu: None,
        operation_progress: None,
        top_processes: Vec::new(),
        errors: Vec::new(),
    }
}

fn metadata() -> DashboardMetadata {
    DashboardMetadata {
        version_line: "RamShared test".to_string(),
        running_line: String::new(),
        install_lines: Vec::new(),
        restart_executable: None,
        runtime_notice: None,
        update_notice: None,
        release_installed: true,
        detected_gpu: None,
        host_wddm_gpu: None,
    }
}

fn wddm_observation() -> Observation {
    let mut observation = active_cache_observation();
    observation.epoch_ms = 50_000;
    observation.gpu = Some(crate::monitor::model::GpuObservation {
        adapter: ramshared_vram::GpuAdapterIdentity {
            backend: "cuda".into(),
            key: format!("{:032x}", 10),
            luid: Some("00000000:00000010".into()),
            node_mask: Some(1),
        },
        source: ramshared_vram::GpuBudgetSource::DriverReported,
        sampled_at_unix_ms: 49_500,
        total_bytes: Some(1024),
        budget_bytes: 1024,
        used_bytes: 0,
        free_bytes: 1024,
        vram_reserve_enforced_mib: 0,
        vram_reserve_source: "sealed-manifest".into(),
        vram_reserve_sealed_min_mib: 0,
        vram_reserve_sealed_percent: 0,
        vram_reserve_runtime_buffer_mib: 0,
    });
    observation
        .status
        .insert("cache_state".into(), json!("OFF"));
    observation.status.insert(
        "host_gpu_activity".into(),
        json!({
            "valid_before_unix_ms": 51_000,
            "report": {
                "schema_version": 1, "source": "wddm_pdh", "sampled_at_unix_ms": 49_500,
                "interval_ms": 1_000, "adapters": [ {
                    "luid": "00000000:00000010", "physical_index": 0,
                    "engines": [
                        {"index": 0, "kind": "3D", "busy_pct": 12},
                        {"index": 2, "kind": "VideoEncode", "busy_pct": 40}
                    ]
                } ]
            }
        }),
    );
    observation
}

include!("tests/header_and_memory.rs");
include!("tests/gpu_and_wddm.rs");
include!("tests/zram_and_cache.rs");
