// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-wsl2d/src/pooled_cache.rs
//! Guest-side pooled cache session, origin exclusivity check, and bounded wire client.

pub mod connector;
pub mod profile;

use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, TryLockError};
use std::time::Instant;

use ramshared_block::isolated_origin::{
    POOLED_PAGE_BYTES, POOLED_STAGING_SLOTS, PooledCacheClient, PooledLookupReply,
    PooledReadTelemetry,
};
use ramshared_ipc::cache_wire::{
    CacheFrameBuffer, CacheFrameHeader, CacheOpcode, CacheScope, read_into, write_frame_with,
};
use serde::{Deserialize, Serialize};

use profile::{CacheProfile, CacheProfileSelection, ProfileError};

pub const VMADDR_CID_HOST: u32 = 2;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectiveCacheMode {
    Independent,
    PooledActive,
    PooledOriginOnly,
}

impl EffectiveCacheMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Independent => "independent",
            Self::PooledActive => "pooled_active",
            Self::PooledOriginOnly => "pooled_origin_only",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
pub struct PooledGuestStatus {
    pub configured_profile: CacheProfile,
    pub effective_mode: EffectiveCacheMode,
    pub reason: Option<String>,
    pub epoch: u64,
    pub generation_changes: u64,
    pub hits: u64,
    pub misses: u64,
    pub deadline_overruns: u64,
    pub peer_refusals: u64,
    pub origin_fallback_bytes: u64,
    #[serde(default)]
    pub quarantined_slots: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostBootstrapProof {
    pub host_cid: u32,
    pub scope: CacheScope,
    pub host_proof: [u8; 32],
    pub key: [u8; 32],
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GuestBootError {
    AliasedSwapBacking(String),
}

impl std::fmt::Display for GuestBootError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AliasedSwapBacking(id) => {
                write!(f, "refused aliased swap/origin backing identity: {id}")
            }
        }
    }
}
impl std::error::Error for GuestBootError {}

/// Verify that the guest's prepared origin identity does not alias any active swap or root disk.
pub fn verify_exclusive_origin(
    origin_identity: &str,
    active_swaps_and_roots: &[&str],
) -> Result<(), GuestBootError> {
    let trimmed = origin_identity.trim();
    if trimmed.is_empty() {
        return Err(GuestBootError::AliasedSwapBacking("empty".into()));
    }
    if active_swaps_and_roots
        .iter()
        .any(|entry| entry.trim().eq_ignore_ascii_case(trimmed))
    {
        return Err(GuestBootError::AliasedSwapBacking(trimmed.to_string()));
    }
    Ok(())
}

/// Guest pooled cache session owning boot-profile resolution, fencing, and status projection.
pub struct GuestCacheSession {
    configured_profile: CacheProfile,
    boot_profile: Option<profile::StagedCacheProfile>,
    binding: Mutex<GuestBinding>,
    peer_refusals: AtomicU64,
}

struct GuestBinding {
    mode: EffectiveCacheMode,
    reason: Option<String>,
    scope: Option<CacheScope>,
    closed: Arc<AtomicBool>,
    generation_changes: u64,
}

impl GuestBinding {
    fn live_scope(&self) -> Option<&CacheScope> {
        self.scope
            .as_ref()
            .filter(|_| !self.closed.load(Ordering::Acquire))
    }
}

impl GuestCacheSession {
    /// Resolve boot profile against exclusive origin and optional host bootstrap proof.
    pub fn from_boot_selection(
        selection: Result<CacheProfileSelection, ProfileError>,
        origin_identity: &str,
        active_swaps_and_roots: &[&str],
        host: Option<HostBootstrapProof>,
    ) -> Result<Self, GuestBootError> {
        let boot_profile = match &selection {
            Ok(CacheProfileSelection::Staged(doc)) if doc.profile == CacheProfile::Pooled => {
                Some(doc.clone())
            }
            _ => None,
        };
        let mut session =
            Self::resolve_selection(selection, origin_identity, active_swaps_and_roots, host)?;
        session.boot_profile = boot_profile;
        Ok(session)
    }

    fn resolve_selection(
        selection: Result<CacheProfileSelection, ProfileError>,
        origin_identity: &str,
        active_swaps_and_roots: &[&str],
        host: Option<HostBootstrapProof>,
    ) -> Result<Self, GuestBootError> {
        verify_exclusive_origin(origin_identity, active_swaps_and_roots)?;
        match selection {
            Err(err) => Ok(Self::new_inner(
                CacheProfile::Pooled,
                EffectiveCacheMode::PooledOriginOnly,
                Some(format!("malformed_profile:{err}")),
                None,
                0,
                1,
            )),
            Ok(CacheProfileSelection::DefaultIndependent) => Ok(Self::new_inner(
                CacheProfile::Independent,
                EffectiveCacheMode::Independent,
                None,
                None,
                0,
                0,
            )),
            Ok(CacheProfileSelection::Staged(doc)) if doc.profile == CacheProfile::Independent => {
                Ok(Self::new_inner(
                    CacheProfile::Independent,
                    EffectiveCacheMode::Independent,
                    None,
                    None,
                    0,
                    0,
                ))
            }
            Ok(CacheProfileSelection::Staged(_)) => match host {
                None => Ok(Self::new_inner(
                    CacheProfile::Pooled,
                    EffectiveCacheMode::PooledOriginOnly,
                    Some("host_cache_endpoint_absent".into()),
                    None,
                    0,
                    0,
                )),
                Some(proof) => {
                    if proof.host_cid != VMADDR_CID_HOST
                        || !proof.scope.verify_host_proof(&proof.key, &proof.host_proof)
                    {
                        return Ok(Self::new_inner(
                            CacheProfile::Pooled,
                            EffectiveCacheMode::PooledOriginOnly,
                            Some("host_proof_or_cid_refused".into()),
                            None,
                            0,
                            1,
                        ));
                    }
                    let epoch = proof.scope.epoch;
                    Ok(Self::new_inner(
                        CacheProfile::Pooled,
                        EffectiveCacheMode::PooledActive,
                        None,
                        Some(proof.scope),
                        epoch,
                        0,
                    ))
                }
            },
        }
    }

    fn new_inner(
        configured_profile: CacheProfile,
        effective_mode: EffectiveCacheMode,
        reason: Option<String>,
        scope: Option<CacheScope>,
        epoch: u64,
        peer_refusals: u64,
    ) -> Self {
        Self {
            configured_profile,
            boot_profile: None,
            binding: Mutex::new(GuestBinding {
                mode: effective_mode,
                reason,
                scope,
                closed: Arc::new(AtomicBool::new(false)),
                generation_changes: u64::from(epoch > 0),
            }),
            peer_refusals: AtomicU64::new(peer_refusals),
        }
    }

    /// Pass 2 contract requirement invariant: a Pooled guest NEVER launches an independent GPU worker.
    pub fn spawns_independent_worker(&self) -> bool {
        self.configured_profile == CacheProfile::Independent
    }

    pub fn active_epoch(&self) -> u64 {
        self.binding
            .lock()
            .ok()
            .and_then(|b| b.live_scope().map(|s| s.epoch))
            .unwrap_or(0)
    }

    pub fn scope(&self) -> Option<CacheScope> {
        self.binding.lock().ok()?.live_scope().cloned()
    }

    /// Verify a candidate without publishing a connection.
    pub fn accepts_rebound(&self, proof: &HostBootstrapProof) -> bool {
        if self.configured_profile != CacheProfile::Pooled || proof.scope.epoch == 0 {
            return false;
        }
        if proof.host_cid != VMADDR_CID_HOST
            || !proof.scope.verify_host_proof(&proof.key, &proof.host_proof)
        {
            self.peer_refusals.fetch_add(1, Ordering::AcqRel);
            return false;
        }
        true
    }

    fn activate_rebound(&self, scope: CacheScope, closed: Arc<AtomicBool>) -> bool {
        let Ok(mut binding) = self.binding.lock() else {
            return false;
        };
        if closed.load(Ordering::Acquire) {
            return false;
        }
        binding.scope = Some(scope);
        binding.closed = closed;
        binding.generation_changes = binding.generation_changes.saturating_add(1);
        binding.mode = EffectiveCacheMode::PooledActive;
        binding.reason = None;
        true
    }

    pub fn retire_to_origin_only(&self, reason: &str) {
        let Ok(mut binding) = self.binding.lock() else {
            return;
        };
        if binding.scope.take().is_some() {
            binding.generation_changes = binding.generation_changes.saturating_add(1);
        }
        if binding.mode == EffectiveCacheMode::PooledActive {
            binding.mode = EffectiveCacheMode::PooledOriginOnly;
        }
        binding.reason = Some(reason.to_string());
    }

    pub fn status(&self, telemetry: Option<PooledReadTelemetry>) -> PooledGuestStatus {
        let t = telemetry.unwrap_or_default();
        let (mut mode, mut reason, epoch, generation_changes) = self
            .binding
            .lock()
            .map(|b| {
                (
                    b.mode,
                    b.reason.clone(),
                    b.live_scope().map_or(0, |s| s.epoch),
                    b.generation_changes,
                )
            })
            .unwrap_or((EffectiveCacheMode::PooledOriginOnly, None, 0, 0));
        if mode == EffectiveCacheMode::PooledActive {
            if epoch == 0 {
                mode = EffectiveCacheMode::PooledOriginOnly;
                reason = Some("pooled_epoch_retired".into());
            } else if t.quarantined_slots >= POOLED_STAGING_SLOTS as u64 {
                mode = EffectiveCacheMode::PooledOriginOnly;
                reason = Some("lookup_slots_quarantined".into());
            }
        }
        PooledGuestStatus {
            configured_profile: self.configured_profile,
            effective_mode: mode,
            reason,
            epoch,
            generation_changes,
            hits: t.hits,
            misses: t.misses,
            deadline_overruns: t.deadline_overruns,
            peer_refusals: self.peer_refusals.load(Ordering::Acquire) + t.poison_retirements,
            origin_fallback_bytes: t.origin_fallback_bytes,
            quarantined_slots: t.quarantined_slots,
        }
    }
}

/// Bidirectional byte stream used by [`StreamPooledClient`].
pub trait CacheByteStream: Read + Write + Send {}
impl<T: Read + Write + Send> CacheByteStream for T {}

struct StreamClientInner {
    stream: Box<dyn CacheByteStream>,
    wbuf: CacheFrameBuffer,
    rbuf: CacheFrameBuffer,
    next_corr: u64,
}

/// Bounded wire client implementing [`PooledCacheClient`] over an authenticated stream.
pub struct StreamPooledClient {
    scope: CacheScope,
    closed: Arc<AtomicBool>,
    inner: Mutex<Option<StreamClientInner>>,
}

impl StreamPooledClient {
    pub fn new(scope: CacheScope, stream: impl CacheByteStream + 'static) -> Self {
        Self {
            scope,
            closed: Arc::new(AtomicBool::new(false)),
            inner: Mutex::new(Some(StreamClientInner {
                stream: Box::new(stream),
                wbuf: CacheFrameBuffer::new(),
                rbuf: CacheFrameBuffer::new(),
                next_corr: 1,
            })),
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn close_transport(&self) {
        self.closed.store(true, Ordering::Release);
        let mut guard = match self.inner.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(guard)) => guard.into_inner(),
            Err(TryLockError::WouldBlock) => return,
        };
        let transport = guard.take();
        drop(guard);
        drop(transport);
    }

    fn exchange<T>(
        &self,
        closed: T,
        busy: T,
        action: impl FnOnce(&mut StreamClientInner) -> T,
    ) -> T {
        if self.is_closed() {
            return closed;
        }
        let mut guard = match self.inner.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::WouldBlock) => return busy,
            Err(TryLockError::Poisoned(guard)) => {
                drop(guard);
                self.close_transport();
                return closed;
            }
        };
        let Some(inner) = guard.as_mut().filter(|_| !self.is_closed()) else {
            drop(guard);
            self.close_transport();
            return closed;
        };
        let response = action(inner);
        drop(guard);
        // The retiring owner may have found a bounded exchange in progress.
        // Its exact stream must still close once that exchange has settled.
        if self.is_closed() {
            self.close_transport();
            return closed;
        }
        response
    }
}

impl PooledCacheClient for StreamPooledClient {
    fn lookup_into(
        &self,
        epoch: u64,
        offset: u64,
        content_gen: u64,
        slot_gen: u64,
        deadline: Instant,
        dst: &mut [u8; POOLED_PAGE_BYTES],
    ) -> PooledLookupReply {
        self.exchange(
            PooledLookupReply::TransportError,
            PooledLookupReply::Busy,
            |inner| {
                if Instant::now() >= deadline {
                    return PooledLookupReply::Busy;
                }
                let corr = inner.next_corr;
                let Ok(req) =
                    CacheFrameHeader::new(CacheOpcode::Lookup, corr, epoch, offset, content_gen)
                else {
                    return PooledLookupReply::TransportError;
                };
                inner.next_corr = corr.saturating_add(1);
                if let Err(err) = write_frame_with(&mut inner.stream, &mut inner.wbuf, req, None) {
                    eprintln!("[ramsharedd] pooled lookup write failed: {err}");
                    self.closed.store(true, Ordering::Release);
                    return PooledLookupReply::TransportError;
                }
                let reply = match read_into(&mut inner.stream, &mut inner.rbuf) {
                    Ok(reply) => reply,
                    Err(err) => {
                        eprintln!("[ramsharedd] pooled lookup read failed: {err}");
                        self.closed.store(true, Ordering::Release);
                        return PooledLookupReply::TransportError;
                    }
                };
                if let Err(err) = self.scope.admit_reply(&req, &reply.header) {
                    eprintln!("[ramsharedd] pooled lookup reply refused: {err}");
                    self.closed.store(true, Ordering::Release);
                    return PooledLookupReply::TransportError;
                }
                match (reply.header.opcode, reply.page, reply.crc) {
                    (CacheOpcode::Hit, Some(page), Some(crc)) => {
                        dst.copy_from_slice(page);
                        PooledLookupReply::Hit {
                            epoch: reply.header.epoch,
                            slot_gen,
                            content_gen: reply.header.content_gen,
                            crc,
                        }
                    }
                    (CacheOpcode::Miss, _, _) => PooledLookupReply::Miss,
                    _ => PooledLookupReply::Busy,
                }
            },
        )
    }

    fn offer_copy(
        &self,
        epoch: u64,
        offset: u64,
        content_gen: u64,
        page: &[u8; POOLED_PAGE_BYTES],
        _crc: u32,
    ) -> bool {
        self.exchange(false, false, |inner| {
            let corr = inner.next_corr;
            let Ok(req) =
                CacheFrameHeader::new(CacheOpcode::Offer, corr, epoch, offset, content_gen)
            else {
                return false;
            };
            inner.next_corr = corr.saturating_add(1);
            if let Err(error) =
                write_frame_with(&mut inner.stream, &mut inner.wbuf, req, Some(page))
            {
                eprintln!("[ramsharedd] pooled offer write failed: {error}");
                self.closed.store(true, Ordering::Release);
                return false;
            }
            match read_into(&mut inner.stream, &mut inner.rbuf).and_then(|reply| {
                self.scope.admit_reply(&req, &reply.header)?;
                Ok(reply.header.opcode)
            }) {
                Ok(opcode) => opcode == CacheOpcode::Accepted,
                Err(error) => {
                    eprintln!("[ramsharedd] pooled offer failed: {error}");
                    self.closed.store(true, Ordering::Release);
                    false
                }
            }
        })
    }

    fn close_poisoned(&self, epoch: u64) {
        if epoch == self.scope.epoch {
            self.close_transport();
        }
    }

    fn is_transport_closed(&self) -> bool {
        self.is_closed()
    }
}
