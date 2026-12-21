// SPDX-License-Identifier: MIT
// Copyright (c) 2024-2026 Emerson Busson. All rights reserved.
// Author: Emerson Busson
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-cli/src/customer/install_apply/drain_verification.rs

//! Signed input and quiescence checks around a privileged drain.

use super::super::install_fs::read_bounded_regular_at;
use super::super::transition_custody::open_directory_no_follow;
use super::MAX_PAYLOAD_MANIFEST_BYTES;
use std::ffi::OsStr;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::super::install_args::InstallRequest;
use super::super::install_drain::DrainInputs;
use super::super::install_fs::fs_error;
use super::super::install_transaction::{InstallEnvironment, resolve_bundle_dir};
use super::super::install_units::{UnitHost, check_slice_before_drain};
use super::super::package::{PayloadIdentity, PayloadManifest};
use super::super::package_selector::SinkWitness;
use super::super::package_source::stream::MemoryRequirement;
use super::super::package_trust::VerifiedSignature;
use super::super::transition::recovery_refusal;
use super::super::{CustomerError, CustomerReason, CustomerState};
use super::{
    PriorInstallState, VerifiedCandidate, inspect_prior_install_state, install_err,
    open_verified_candidate, recovery_err, validate_apply_inputs, verify_candidate_trust,
};
use crate::cascade::CascadeError;
use crate::cascade::cascade_io::predecessor_swap::observe::{
    PredecessorObservationError, revalidate_foreign_predecessor_baseline_system,
};
#[cfg(test)]
use crate::cascade::cascade_io::predecessor_swap::{ObservedSwapIdentity, partition};
use crate::cascade::cascade_io::predecessor_swap::{PinnedBaseline, Roles};
use crate::installed_image::{observe_installed_input_bundle_digest, sha256_reader};

pub(in crate::customer) fn verify_declared_payload_identity(
    bundle_dir: &Path,
    manifest_bytes: &[u8],
) -> Result<(), CustomerError> {
    let manifest = PayloadManifest::parse(manifest_bytes)?;
    let cli_bytes = std::fs::read(bundle_dir.join("bin/ramshared")).map_err(|_| {
        install_err(
            CustomerReason::IdentityChanged,
            "NBD_INSTALL_REASON=PAYLOAD_BINARY_UNREADABLE (bin/ramshared)",
        )
    })?;
    let daemon_bytes = std::fs::read(bundle_dir.join("bin/ramsharedd")).map_err(|_| {
        install_err(
            CustomerReason::IdentityChanged,
            "NBD_INSTALL_REASON=PAYLOAD_BINARY_UNREADABLE (bin/ramsharedd)",
        )
    })?;
    let cli_sha256 = sha256_reader(&mut cli_bytes.as_slice()).unwrap_or_default();
    let daemon_sha256 = sha256_reader(&mut daemon_bytes.as_slice()).unwrap_or_default();
    manifest.verify_member_bytes("ramshared", &cli_bytes)?;
    manifest.verify_member_bytes("ramsharedd", &daemon_bytes)?;
    manifest.verify_identity(&PayloadIdentity {
        architecture: manifest.architecture,
        product_version: manifest.product.version.clone(),
        cli_sha256,
        daemon_sha256,
    })
}

const STREAM_WORK_BYTES: u64 = 1024 * 1024;
const STREAM_GUEST_RESERVE_BYTES: u64 = 16 * 1024 * 1024;
const STREAM_HOST_RESERVE_BYTES: u64 = 16 * 1024 * 1024;
const STREAM_MAX_AGE_MS: u64 = 5_000;

pub(super) fn memory_policy() -> MemoryRequirement {
    MemoryRequirement {
        work_bytes: STREAM_WORK_BYTES,
        guest_reserve_bytes: STREAM_GUEST_RESERVE_BYTES,
        host_reserve_bytes: STREAM_HOST_RESERVE_BYTES,
        max_age_ms: STREAM_MAX_AGE_MS,
    }
}

pub(in crate::customer) fn map_predecessor_observation_error(
    error: PredecessorObservationError,
) -> CustomerError {
    match error {
        PredecessorObservationError::RuntimeEvidencePresent(detail)
        | PredecessorObservationError::ManagedOrGhostSwapPresent(detail) => fs_error(
            CustomerReason::ActiveSession,
            format!("NBD_INSTALL_REASON=MANAGED_LIFECYCLE_STILL_PRESENT ({detail})"),
            CustomerState::Active,
        ),
        PredecessorObservationError::BaselineDrift(detail) => fs_error(
            CustomerReason::IdentityChanged,
            format!("NBD_INSTALL_REASON=FOREIGN_BASELINE_INVALID ({detail})"),
            CustomerState::InstalledOff,
        ),
        PredecessorObservationError::UnverifiableIdentity(detail) => fs_error(
            CustomerReason::ObservationUnavailable,
            format!("NBD_INSTALL_REASON=FOREIGN_BASELINE_UNPROVED ({detail})"),
            CustomerState::UnknownBlocked,
        ),
    }
}

pub(super) fn read_prior_sink(prior_root: &Path) -> Result<Option<SinkWitness>, CustomerError> {
    let Some(dir) = open_directory_no_follow(prior_root, false)? else {
        return Ok(None);
    };
    let Some(bytes) = read_bounded_regular_at(
        &dir,
        OsStr::new("INSTALL_PROVENANCE.json"),
        MAX_PAYLOAD_MANIFEST_BYTES,
    ) else {
        return Ok(None);
    };
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Ok(None);
    };
    let Some(sink_path) = val
        .get("lower_sink")
        .and_then(|s| s.get("canonical_path"))
        .and_then(serde_json::Value::as_str)
    else {
        return Ok(None);
    };
    SinkWitness::observe(sink_path)
        .ok_or_else(|| {
            install_err(
                CustomerReason::IdentityChanged,
                "NBD_INSTALL_REASON=PRIOR_SINK_UNAVAILABLE",
            )
        })
        .map(Some)
}

pub(in crate::customer) fn verify_install(
    req: &InstallRequest,
    env: &InstallEnvironment,
    unit_host: &dyn UnitHost,
    preverified_sig: Option<VerifiedSignature>,
) -> Result<(VerifiedCandidate, Option<DrainInputs>), CustomerError> {
    let inputs = validate_apply_inputs(req)?;
    let candidate = open_verified_candidate(req, env, &inputs, preverified_sig)?;
    let prior = inspect_prior_install_state(
        req,
        env,
        &candidate.bundle_dir,
        &env.selector_path(),
        inputs.approved_ver,
    )?;
    if env.require_root && prior.prior_identity.is_some() {
        check_slice_before_drain(
            unit_host,
            &candidate.bundle_dir,
            prior.prior_root.as_deref(),
            &env.product_root,
            &env.systemd_dir,
            &req.legacy_unit_approvals,
        )?;
    }
    let drain = prior.prior_identity.map(|previous_directory| DrainInputs {
        previous_release: prior.old_release,
        previous_manifest: prior.old_hash,
        previous_directory,
        candidate_release: inputs.approved_ver.to_owned(),
        candidate_manifest: candidate.signature.manifest_sha256().to_owned(),
        sink_path: candidate.sink.binding().path.to_owned(),
        sink_identity: candidate.sink.binding().identity.to_owned(),
        posture: inputs.posture.as_status().to_owned(),
        no_activate: req.no_activate,
        no_enroll: req.no_enroll,
        enroll_default: req.enroll_default,
    });
    Ok((candidate, drain))
}

pub(in crate::customer) fn verify_committed_request(
    req: &InstallRequest,
    env: &InstallEnvironment,
    expected: &DrainInputs,
    preverified_sig: Option<&VerifiedSignature>,
) -> Result<crate::cascade::posture::Posture, CustomerError> {
    let input = validate_apply_inputs(req)?;
    if input.approved_ver != expected.candidate_release
        || input.approved_sha != expected.candidate_manifest
        || input.posture.as_status() != expected.posture
        || req.no_activate != expected.no_activate
        || req.no_enroll != expected.no_enroll
        || req.enroll_default != expected.enroll_default
    {
        return Err(recovery_refusal(
            "committed upgrade belongs to a different request",
        ));
    }
    let own_signature;
    let signature = match preverified_sig {
        Some(signature) => signature,
        None => {
            let bundle = resolve_bundle_dir(req.bundle_root.as_deref(), &env.default_bundle_root)?;
            own_signature = verify_candidate_trust(&bundle, req, env)?;
            &own_signature
        }
    };
    if signature.manifest_sha256() != expected.candidate_manifest
        || signature.revalidate().is_none()
    {
        return Err(recovery_refusal(
            "committed upgrade signature no longer matches",
        ));
    }
    let sink = SinkWitness::observe(input.lower_sink_raw)
        .ok_or_else(|| recovery_refusal("cannot verify committed upgrade sink"))?;
    if sink.binding().identity != expected.sink_identity {
        return Err(recovery_refusal("committed upgrade sink identity changed"));
    }
    Ok(input.posture)
}

pub(super) fn verify_quiesced_install(
    env: &InstallEnvironment,
    prior: &PriorInstallState,
    predecessor_baseline: Option<&PinnedBaseline>,
    check_units: impl FnOnce() -> Result<(), CustomerError>,
) -> Result<(), CustomerError> {
    if let Some(pinned) = predecessor_baseline {
        return verify_pinned_predecessor_quiescence(
            &env.selector_path(),
            prior,
            check_units,
            || revalidate_foreign_predecessor_baseline_system(pinned),
        );
    }
    verify_observed_quiescence(
        &env.selector_path(),
        prior,
        check_units,
        crate::cascade::evaluate_live_down_plan,
    )
}

fn verify_selector_unchanged(
    selector: &Path,
    prior: &PriorInstallState,
) -> Result<(), CustomerError> {
    let location = resolve_prior_identity(selector)?;
    if location.as_ref().map(|loc| loc.identity) != prior.prior_identity
        || (location.is_some()
            && observe_installed_input_bundle_digest(selector).as_deref()
                != Some(prior.old_hash.as_str()))
    {
        return Err(install_err(
            CustomerReason::IdentityChanged,
            "NBD_INSTALL_REASON=PRIOR_SELECTOR_CHANGED_DURING_DRAIN",
        ));
    }
    Ok(())
}

pub(crate) fn verify_pinned_predecessor_quiescence(
    selector: &Path,
    prior: &PriorInstallState,
    check_units: impl FnOnce() -> Result<(), CustomerError>,
    revalidate: impl FnOnce() -> Result<Roles, PredecessorObservationError>,
) -> Result<(), CustomerError> {
    check_units()?;
    verify_selector_unchanged(selector, prior)?;
    let roles = revalidate().map_err(map_predecessor_observation_error)?;
    if !roles.managed.is_empty() {
        return Err(fs_error(
            CustomerReason::ActiveSession,
            "NBD_INSTALL_REASON=MANAGED_LIFECYCLE_STILL_PRESENT",
            CustomerState::Active,
        ));
    }
    Ok(())
}

fn verify_observed_quiescence(
    selector: &Path,
    prior: &PriorInstallState,
    check_units: impl FnOnce() -> Result<(), CustomerError>,
    observe_lifecycle: impl FnOnce() -> Result<Option<(bool, String)>, CascadeError>,
) -> Result<(), CustomerError> {
    check_units()?;
    verify_selector_unchanged(selector, prior)?;
    match observe_lifecycle() {
        Ok(None) => {}
        Ok(Some(_)) => {
            return Err(fs_error(
                CustomerReason::ActiveSession,
                "NBD_INSTALL_REASON=MANAGED_LIFECYCLE_STILL_PRESENT",
                CustomerState::Active,
            ));
        }
        Err(error) => {
            return Err(fs_error(
                CustomerReason::ObservationUnavailable,
                format!("NBD_INSTALL_REASON=MANAGED_LIFECYCLE_UNPROVED ({error})"),
                CustomerState::UnknownBlocked,
            ));
        }
    }
    Ok(())
}

/// Typed quiescence witness distinguishing foreign predecessor baselines from active managed state.
#[cfg(test)]
pub(crate) fn verify_quiesced_install_with_predecessor(
    env: &InstallEnvironment,
    prior: &PriorInstallState,
    unit_host: &dyn UnitHost,
    allow_legacy_zram_predecessor: bool,
    live_swaps: Option<&[ObservedSwapIdentity]>,
    baseline: Option<&PinnedBaseline>,
    observe_drain: impl FnOnce() -> Result<Option<(bool, String)>, CascadeError>,
) -> Result<(), CustomerError> {
    let mut observe = Some(observe_drain);
    verify_quiesced_install_with_predecessor_dyn(
        env,
        prior,
        unit_host,
        allow_legacy_zram_predecessor,
        live_swaps,
        baseline,
        &mut || observe.take().map_or(Ok(None), |f| f()),
    )
}

#[cfg(test)]
fn verify_quiesced_install_with_predecessor_dyn(
    env: &InstallEnvironment,
    prior: &PriorInstallState,
    unit_host: &dyn UnitHost,
    allow_legacy_zram_predecessor: bool,
    live_swaps: Option<&[ObservedSwapIdentity]>,
    baseline: Option<&PinnedBaseline>,
    observe_drain: &mut dyn FnMut() -> Result<Option<(bool, String)>, CascadeError>,
) -> Result<(), CustomerError> {
    if allow_legacy_zram_predecessor {
        let (Some(live), Some(proof)) = (live_swaps, baseline) else {
            return Err(fs_error(
                CustomerReason::ObservationUnavailable,
                "NBD_INSTALL_REASON=FOREIGN_BASELINE_UNPROVED",
                CustomerState::UnknownBlocked,
            ));
        };
        let roles = partition(live, proof, true).map_err(|e| {
            fs_error(
                CustomerReason::IdentityChanged,
                format!("NBD_INSTALL_REASON=FOREIGN_BASELINE_INVALID ({e})"),
                CustomerState::InstalledOff,
            )
        })?;
        if !roles.managed.is_empty() {
            return Err(fs_error(
                CustomerReason::ActiveSession,
                "NBD_INSTALL_REASON=MANAGED_LIFECYCLE_STILL_PRESENT",
                CustomerState::Active,
            ));
        }
    }
    verify_observed_quiescence(
        &env.selector_path(),
        prior,
        || super::super::install_units::check_units_inactive_and_disabled(unit_host, false),
        observe_drain,
    )
}

pub(super) struct PriorLocation {
    pub(super) root: PathBuf,
    pub(super) identity: (u64, u64),
}

pub(super) fn resolve_prior_identity(
    selector: &Path,
) -> Result<Option<PriorLocation>, CustomerError> {
    match std::fs::symlink_metadata(selector) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(recovery_err(format!(
                "NBD_INSTALL_REASON=SELECTOR_UNAVAILABLE ({error})"
            )));
        }
    }
    let root = std::fs::canonicalize(selector)
        .map_err(|_| recovery_err("NBD_INSTALL_REASON=SELECTOR_TARGET_INVALID"))?;
    let meta = std::fs::symlink_metadata(&root)
        .ok()
        .filter(std::fs::Metadata::is_dir)
        .ok_or_else(|| recovery_err("NBD_INSTALL_REASON=PRIOR_RELEASE_INVALID"))?;
    Ok(Some(PriorLocation {
        root,
        identity: (meta.dev(), meta.ino()),
    }))
}

#[cfg(test)]
mod tests;
