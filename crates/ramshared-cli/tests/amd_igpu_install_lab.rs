// SPDX-License-Identifier: MIT
// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/tests/amd_igpu_install_lab.rs
//! Read-only UMA refusal preflight. It cannot qualify occupied-host cache loss.
//!
//! Inert by default (`#[ignore]` + explicit `RAMSHARED_AMD_IGPU_LAB_OPT_IN=1` gate).
//! Never alters active host swap or applies memory pressure during routine `cargo test`.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use serde_json::{Value, json};

/// A blocked check exits 1. Missing fields, signals and unrelated backends
/// cannot serve as evidence that this machine refused an unqualified UMA tier.
fn unqualified_uma_refused(code: Option<i32>, report: &Value) -> bool {
    code == Some(1)
        && report["decision"] == "blocked"
        && report["surface"]["platform"] == "wsl2"
        && report["surface"]["gpu_backend"] == "d3d12"
        && report["gpu_provider"]["dxg_present"] == true
        && report["gpu_provider"]["status"] == "fail"
        && report["gpu_provider"]["detail"]
            .as_str()
            .is_some_and(|s| s.contains("integrated-uma"))
        && report.pointer("/capacity/effective_bytes") == Some(&Value::Null)
        && report["blockers"].as_array().is_some_and(|reasons| {
            reasons.iter().any(|r| {
                r.as_str().is_some_and(|s| {
                    s.contains("admitted_bytes=0") && s.contains("claims_physical_vram=false")
                })
            })
        })
}

#[test]
fn uma_preflight_requires_an_explicit_refusal_and_matching_exit_code() {
    let report = json!({
        "decision":"blocked",
        "surface":{"platform":"wsl2","gpu_backend":"d3d12"},
        "gpu_provider":{"status":"fail","dxg_present":true,"detail":"integrated-uma"},
        "capacity":{"effective_bytes":null},
        "blockers":["admitted_bytes=0 and claims_physical_vram=false"]
    });
    assert!(unqualified_uma_refused(Some(1), &report));
    for code in [None, Some(0), Some(2)] {
        assert!(!unqualified_uma_refused(code, &report));
    }
    for (key, value) in [
        ("capacity", json!({})),
        ("capacity", json!({"effective_bytes":4096})),
        ("surface", json!({"platform":"wsl2","gpu_backend":"vulkan"})),
        ("decision", json!("ready")),
        ("blockers", json!(["unrelated refusal"])),
        ("gpu_provider", Value::Null),
    ] {
        let mut invalid = report.clone();
        invalid[key] = value;
        assert!(!unqualified_uma_refused(Some(1), &invalid), "{key}");
    }
}

/// Read-only admission check. This cannot qualify cache loss or an occupied-host drill.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "opt-in installed WSL2 UMA refusal preflight only"]
fn installed_uma_preflight_refuses_unverified_placement() {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::process::Command;
    use std::time::Duration;
    assert_eq!(
        std::env::var("RAMSHARED_AMD_IGPU_LAB_OPT_IN").as_deref(),
        Ok("1")
    );
    let expected = std::env::var("RAMSHARED_INSTALLED_SHA256").expect("expected installed SHA-256");
    let mut image = std::fs::File::open("/usr/local/bin/ramshared").unwrap();
    let mut hash = Sha256::new();
    let metadata = image.metadata().unwrap();
    assert!(metadata.is_file() && metadata.len() <= 256 * 1024 * 1024);
    let mut remaining = metadata.len();
    let mut buf = [0; 65536];
    while remaining != 0 {
        let n = remaining.min(buf.len() as u64) as usize;
        image.read_exact(&mut buf[..n]).unwrap();
        hash.update(&buf[..n]);
        remaining -= n as u64;
    }
    assert_eq!(image.read(&mut buf[..1]).unwrap(), 0);
    let actual: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(actual, expected);
    let mut cmd = Command::new(format!("/proc/self/fd/{}", image.as_raw_fd()));
    cmd.args(["check", "--json"]);
    let output = ramshared_exec::run_capture_command_nonfatal(
        &mut cmd,
        "installed UMA preflight",
        Duration::from_secs(20),
        256 * 1024,
        |_| {},
    )
    .expect("bounded installed check");
    let report: Value = serde_json::from_slice(&output.stdout).expect("valid readiness JSON");
    assert!(unqualified_uma_refused(output.status.code(), &report));
}
