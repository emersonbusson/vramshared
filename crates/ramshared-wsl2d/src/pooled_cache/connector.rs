// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-wsl2d/src/pooled_cache/connector.rs
//! Guest-side RSCP v1 bootstrap connector over `AF_VSOCK` to the Windows host authority.

use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ramshared_block::isolated_origin::{POOLED_STAGING_SLOTS, PooledReadState};
use ramshared_ipc::cache_wire::{
    CacheClientFinish, CacheClientHello, CacheGuestRole, CacheScope,
    origin_fingerprint_from_binding, read_host_challenge, write_client_finish, write_client_hello,
};
use ramshared_ipc::random_nonce;
use ramshared_ipc::vsock::{VsockStreamTrait, connect_vsock, linux_service_guid, listen_vsock};

use super::profile::{
    CacheProfile, CacheProfileSelection, ProfileError, StagedCacheProfile, load_boot_profile,
};
use super::{
    GuestBootError, GuestCacheSession, HostBootstrapProof, StreamPooledClient, VMADDR_CID_HOST,
    verify_exclusive_origin,
};

const MAX_KEY_FILE_BYTES: u64 = 256;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(3);
/// Hard socket timeout above the 2 ms contract requirement soft deadline so a single first-page
/// GPU warmup or CPU scheduling spike on a constrained guest triggers clean SSD
/// fallback via the `PooledReadState` deadline without prematurely tearing
/// down valid framing, while a truly stalled host still closes and retires within 20 ms.
const STEADY_SOCKET_TIMEOUT: Duration = Duration::from_millis(20);
/// Minimum cooldown between bounded pooled-cache reconnect attempts.
pub const POOLED_RECONNECT_COOLDOWN: Duration = Duration::from_secs(30);
const RECONNECT_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Load a 256-bit secret key without following symlinks and enforcing strict file mode.
pub fn read_pooled_key(path: &Path) -> Result<[u8; 32], String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| format!("open pooled key {}: {e}", path.display()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("stat pooled key {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err("pooled key is not a regular file".into());
    }
    if meta.mode() & 0o077 != 0 {
        return Err("pooled key must not be group- or world-accessible (require 0600)".into());
    }
    if meta.len() == 0 || meta.len() > MAX_KEY_FILE_BYTES {
        return Err("pooled key file length out of bounds".into());
    }
    let mut raw = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_KEY_FILE_BYTES)
        .read_to_end(&mut raw)
        .map_err(|e| format!("read pooled key: {e}"))?;
    parse_key_bytes(&raw)
}

/// Parse 32 raw bytes or 64 trimmed ASCII hex characters into a non-zero 256-bit key.
pub fn parse_key_bytes(raw: &[u8]) -> Result<[u8; 32], String> {
    let key = if raw.len() == 32 {
        let mut out = [0u8; 32];
        out.copy_from_slice(raw);
        out
    } else {
        let text = std::str::from_utf8(raw)
            .map_err(|_| "pooled key must be 32 raw bytes or 64 ASCII hex chars".to_string())?
            .trim();
        if text.len() != 64 {
            return Err("pooled key length is neither 32 raw bytes nor 64 hex chars".into());
        }
        let mut out = [0u8; 32];
        for (idx, chunk) in text.as_bytes().as_chunks::<2>().0.iter().enumerate() {
            let pair = std::str::from_utf8(chunk).map_err(|_| "invalid hex utf8".to_string())?;
            out[idx] = u8::from_str_radix(pair, 16)
                .map_err(|_| "invalid hex digit in pooled key".to_string())?;
        }
        out
    };
    if key == [0u8; 32] {
        return Err("all-zero pooled key is refused".into());
    }
    Ok(key)
}

fn require_deadlines(stream: &dyn VsockStreamTrait, timeout: Duration) -> Result<(), String> {
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| format!("pooled read timeout: {e}"))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|e| format!("pooled write timeout: {e}"))?;
    Ok(())
}

fn dial_host(is_wsl: bool, port: u32) -> Result<Box<dyn VsockStreamTrait>, String> {
    let stream = if is_wsl {
        listen_vsock(port, CONNECT_TIMEOUT)
    } else {
        connect_vsock(VMADDR_CID_HOST, port, CONNECT_TIMEOUT)
    };
    stream.map_err(|error| error.to_string())
}

enum ConnectFailure {
    Refused(String),
    Disconnected(String),
    Superseded,
}

impl From<String> for ConnectFailure {
    fn from(detail: String) -> Self {
        Self::Refused(detail)
    }
}

impl From<&str> for ConnectFailure {
    fn from(detail: &str) -> Self {
        Self::Refused(detail.to_owned())
    }
}

impl ConnectFailure {
    fn wire(stage: &str, error: ramshared_ipc::cache_wire::CacheWireError) -> Self {
        use ramshared_ipc::{FrameError, cache_wire::CacheWireError};
        let detail = format!("{stage}: {error}");
        match error {
            CacheWireError::Frame(FrameError::StreamIo(_) | FrameError::TruncatedFrame { .. }) => {
                Self::Disconnected(detail)
            }
            _ => Self::Refused(detail),
        }
    }

    fn detail(self) -> String {
        match self {
            Self::Refused(reason) | Self::Disconnected(reason) => reason,
            Self::Superseded => "reconnect_superseded".into(),
        }
    }
}

/// Execute the 3-message RSCP v1 mutual HMAC handshake on `stream` and wrap it for data I/O.
pub fn handshake_and_wrap<S: VsockStreamTrait + 'static>(
    stream: S,
    role: CacheGuestRole,
    data_port: u32,
    key: [u8; 32],
    origin_fingerprint: [u8; 32],
    extent_bytes: u64,
    guest_nonce: [u8; 32],
) -> Result<(HostBootstrapProof, StreamPooledClient), String> {
    authenticate_stream(
        stream,
        role,
        data_port,
        key,
        origin_fingerprint,
        extent_bytes,
        guest_nonce,
    )
    .map_err(ConnectFailure::detail)
}

fn authenticate_stream<S: VsockStreamTrait + 'static>(
    mut stream: S,
    role: CacheGuestRole,
    data_port: u32,
    key: [u8; 32],
    origin_fingerprint: [u8; 32],
    extent_bytes: u64,
    guest_nonce: [u8; 32],
) -> Result<(HostBootstrapProof, StreamPooledClient), ConnectFailure> {
    require_deadlines(&stream, HANDSHAKE_TIMEOUT)?;
    let hello = CacheClientHello {
        role,
        requested_epoch: 1,
        extent_bytes,
        origin_fingerprint,
        guest_nonce,
    };
    write_client_hello(&mut stream, &hello)
        .map_err(|e| ConnectFailure::wire("write client hello", e))?;
    let challenge = read_host_challenge(&mut stream)
        .map_err(|e| ConnectFailure::wire("read host challenge", e))?;
    if !challenge.accepted
        || challenge.epoch == 0
        || challenge.runtime_id == [0u8; 16]
        || challenge.host_nonce == [0u8; 32]
    {
        return Err("host refused pooled cache session".into());
    }
    let scope = CacheScope {
        role,
        runtime_id: challenge.runtime_id,
        service_guid: linux_service_guid(data_port),
        origin_fingerprint,
        epoch: challenge.epoch,
        extent_bytes,
        guest_nonce,
        host_nonce: challenge.host_nonce,
    };
    if !scope.verify_host_proof(&key, &challenge.host_proof) {
        return Err("host bootstrap HMAC proof mismatch".into());
    }
    let guest_proof = scope
        .guest_proof(&key)
        .map_err(|e| format!("guest_proof failed: {e}"))?;
    let finish_proof = scope
        .finish_proof(&key)
        .map_err(|e| format!("finish_proof failed: {e}"))?;
    write_client_finish(
        &mut stream,
        &CacheClientFinish {
            guest_proof,
            finish_proof,
        },
    )
    .map_err(|e| ConnectFailure::wire("write client finish", e))?;
    require_deadlines(&stream, STEADY_SOCKET_TIMEOUT)?;
    let proof = HostBootstrapProof {
        host_cid: VMADDR_CID_HOST,
        scope: scope.clone(),
        host_proof: challenge.host_proof,
        key,
    };
    Ok((proof, StreamPooledClient::new(scope, stream)))
}

/// Resolve the staged boot profile and, when `Pooled`, attempt live `AF_VSOCK` bootstrap.
///
/// Any host absence, key error, binding mismatch, or auth refusal falls back cleanly to
/// `PooledOriginOnly` while retaining the authoritative local origin.
pub fn connect_boot_pooled_session(
    profile_path: &Path,
    actual_origin_binding: &str,
    active_swaps_and_roots: &[&str],
    extent_bytes: u64,
) -> Result<(GuestCacheSession, Option<PooledReadState>), GuestBootError> {
    let selection = load_boot_profile(profile_path);
    let is_wsl = matches!(
        &selection,
        Ok(CacheProfileSelection::Staged(doc)) if doc.role == "wsl2"
    );
    connect_boot_pooled_with_dialer(
        selection,
        actual_origin_binding,
        active_swaps_and_roots,
        extent_bytes,
        |port| dial_host(is_wsl, port),
    )
}

/// Injectable dialer variant for hermetic unit and end-to-end stream testing.
pub fn connect_boot_pooled_with_dialer<S, D>(
    selection: Result<CacheProfileSelection, ProfileError>,
    actual_origin_binding: &str,
    active_swaps_and_roots: &[&str],
    extent_bytes: u64,
    dial: D,
) -> Result<(GuestCacheSession, Option<PooledReadState>), GuestBootError>
where
    S: VsockStreamTrait + 'static,
    D: FnOnce(u32) -> Result<S, String>,
{
    verify_exclusive_origin(actual_origin_binding, active_swaps_and_roots)?;
    let doc = match &selection {
        Ok(CacheProfileSelection::Staged(doc)) if doc.profile == CacheProfile::Pooled => {
            doc.clone()
        }
        _ => {
            let session = GuestCacheSession::from_boot_selection(
                selection,
                actual_origin_binding,
                active_swaps_and_roots,
                None,
            )?;
            return Ok((session, None));
        }
    };
    match attempt_pooled_connect(&doc, actual_origin_binding, extent_bytes, dial) {
        Ok((proof, client)) => {
            let epoch = proof.scope.epoch;
            let session = GuestCacheSession::from_boot_selection(
                selection,
                actual_origin_binding,
                active_swaps_and_roots,
                Some(proof),
            )?;
            if session.active_epoch() == epoch {
                // Both views observe retirement through the same stream flag.
                if let Ok(mut binding) = session.binding.lock() {
                    binding.closed = Arc::clone(&client.closed);
                }
                Ok((session, Some(PooledReadState::new(epoch, client))))
            } else {
                Ok((session, None))
            }
        }
        Err(failure) => {
            let mut session = GuestCacheSession::from_boot_selection(
                selection,
                actual_origin_binding,
                active_swaps_and_roots,
                None,
            )?;
            if matches!(failure, ConnectFailure::Refused(_)) {
                session.boot_profile = None;
            }
            session.retire_to_origin_only(&failure.detail());
            Ok((session, None))
        }
    }
}

fn attempt_pooled_connect<S, D>(
    doc: &StagedCacheProfile,
    actual_origin_binding: &str,
    extent_bytes: u64,
    dial: D,
) -> Result<(HostBootstrapProof, StreamPooledClient), ConnectFailure>
where
    S: VsockStreamTrait + 'static,
    D: FnOnce(u32) -> Result<S, String>,
{
    let role = doc.validate().map_err(|e| format!("profile_invalid:{e}"))?;
    if !doc
        .origin_binding
        .trim()
        .eq_ignore_ascii_case(actual_origin_binding.trim())
    {
        return Err("origin_binding_mismatch".into());
    }
    let key = read_pooled_key(Path::new(&doc.key_ref))?;
    let fp = origin_fingerprint_from_binding(actual_origin_binding)
        .map_err(|e| format!("origin_fingerprint:{e}"))?;
    let nonce = random_nonce().map_err(|e| format!("nonce:{e}"))?;
    let stream = dial(doc.data_port).map_err(ConnectFailure::Disconnected)?;
    authenticate_stream(stream, role, doc.data_port, key, fp, extent_bytes, nonce)
}

/// Attempt one bounded RSCP v1 reconnect and atomically rebind `pooled` + `session`.
pub fn try_reconnect_pooled_with_dialer<S, D>(
    selection: Result<CacheProfileSelection, ProfileError>,
    actual_origin_binding: &str,
    extent_bytes: u64,
    session: &GuestCacheSession,
    pooled: &PooledReadState,
    dial: D,
) -> Result<u64, String>
where
    S: VsockStreamTrait + 'static,
    D: FnOnce(u32) -> Result<S, String>,
{
    reconnect(
        selection,
        actual_origin_binding,
        extent_bytes,
        session,
        pooled,
        &Mutex::new(false),
        dial,
    )
    .map_err(ConnectFailure::detail)
}

fn reconnect<S, D>(
    selection: Result<CacheProfileSelection, ProfileError>,
    actual_origin_binding: &str,
    extent_bytes: u64,
    session: &GuestCacheSession,
    pooled: &PooledReadState,
    stopped: &Mutex<bool>,
    dial: D,
) -> Result<u64, ConnectFailure>
where
    S: VsockStreamTrait + 'static,
    D: FnOnce(u32) -> Result<S, String>,
{
    let doc = match selection {
        Ok(CacheProfileSelection::Staged(doc)) if doc.profile == CacheProfile::Pooled => doc,
        Ok(_) => return Err("profile_not_pooled".into()),
        Err(err) => return Err(format!("malformed_profile:{err}").into()),
    };
    if session.boot_profile.as_ref() != Some(&doc) {
        return Err("reconnect_profile_changed".into());
    }
    let expected = pooled
        .retired_incarnation()
        .ok_or(ConnectFailure::Superseded)?;
    let result = attempt_pooled_connect(&doc, actual_origin_binding, extent_bytes, dial);
    // Serialize final publication with shutdown, never with a network wait.
    let stopping = stopped.lock().unwrap_or_else(|poison| poison.into_inner());
    if *stopping {
        return Err(ConnectFailure::Superseded);
    }
    // A stale failure must not downgrade the session that won the race.
    if pooled.retired_incarnation() != Some(expected) {
        return Err(ConnectFailure::Superseded);
    }
    let (proof, client) = result?;
    let epoch = proof.scope.epoch;
    if !session.accepts_rebound(&proof) {
        return Err("reconnect_proof_refused".into());
    }
    let closed = Arc::clone(&client.closed);
    if !pooled.reconnect_if_unchanged(expected, epoch, client) {
        return Err(ConnectFailure::Superseded);
    }
    if !session.activate_rebound(proof.scope, closed) {
        return Err("reconnect_activation_refused".into());
    }
    Ok(epoch)
}

type GuestDialer = dyn FnMut(bool, u32) -> Result<Box<dyn VsockStreamTrait>, String> + Send;

/// Out-of-band bounded reconnect supervisor for a pooled guest session.
///
/// Never blocks NBD origin I/O; wakes immediately and joins on `Drop`.
pub struct PooledReconnectWorker {
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl PooledReconnectWorker {
    pub fn spawn(
        origin_binding: String,
        extent_bytes: u64,
        session: Arc<GuestCacheSession>,
        pooled: Arc<PooledReadState>,
    ) -> Self {
        Self::start_loop(
            origin_binding,
            extent_bytes,
            POOLED_RECONNECT_COOLDOWN,
            session,
            pooled,
            Box::new(dial_host),
        )
    }

    /// Prevent new publication, including an attempt already waiting on the peer.
    pub fn request_stop(&self) {
        let mut stopped = self
            .stop
            .0
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        *stopped = true;
        self.stop.1.notify_all();
    }

    pub fn spawn_with_dialer<S, D>(
        origin_binding: String,
        extent_bytes: u64,
        cooldown: Duration,
        session: Arc<GuestCacheSession>,
        pooled: Arc<PooledReadState>,
        mut dial: D,
    ) -> Self
    where
        S: VsockStreamTrait + 'static,
        D: FnMut(bool, u32) -> Result<S, String> + Send + 'static,
    {
        Self::start_loop(
            origin_binding,
            extent_bytes,
            cooldown,
            session,
            pooled,
            Box::new(move |is_wsl, port| {
                dial(is_wsl, port).map(|stream| Box::new(stream) as Box<dyn VsockStreamTrait>)
            }),
        )
    }

    fn start_loop(
        origin_binding: String,
        extent_bytes: u64,
        cooldown: Duration,
        session: Arc<GuestCacheSession>,
        pooled: Arc<PooledReadState>,
        mut dial: Box<GuestDialer>,
    ) -> Self {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let stop_bg = Arc::clone(&stop);
        let poll = RECONNECT_POLL_INTERVAL.min(cooldown.max(Duration::from_millis(5)));
        let thread = std::thread::Builder::new()
            .name("pooled-reconnect".into())
            .spawn(move || {
                let mut next_attempt = if pooled.active_epoch() == 0 {
                    Some(Instant::now() + cooldown)
                } else {
                    None
                };
                let mut last_logged: Option<String> = None;
                loop {
                    if wait_for_stop(&stop_bg, Duration::ZERO) {
                        break;
                    }
                    let tel = pooled.telemetry();
                    let all_quarantined = tel.quarantined_slots as usize >= POOLED_STAGING_SLOTS;
                    if all_quarantined && pooled.active_epoch() != 0 {
                        pooled.retire_epoch();
                        session.retire_to_origin_only("lookup_slots_quarantined");
                    }
                    if pooled.active_epoch() != 0 {
                        next_attempt = None;
                        if wait_for_stop(&stop_bg, poll) {
                            break;
                        }
                        continue;
                    }
                    if session.active_epoch() != 0 {
                        session.retire_to_origin_only("pooled_epoch_retired");
                    }
                    let deadline = *next_attempt.get_or_insert_with(|| Instant::now() + cooldown);
                    let now = Instant::now();
                    if now < deadline {
                        if wait_for_stop(&stop_bg, (deadline - now).min(poll)) {
                            break;
                        }
                        continue;
                    }
                    // A staged configuration belongs to the next boot.
                    let Some(doc) = session.boot_profile.clone() else {
                        break;
                    };
                    let selection = Ok(CacheProfileSelection::Staged(doc));
                    let is_wsl = matches!(
                        &selection,
                        Ok(CacheProfileSelection::Staged(doc)) if doc.role == "wsl2"
                    );
                    match reconnect(
                        selection,
                        &origin_binding,
                        extent_bytes,
                        &session,
                        &pooled,
                        &stop_bg.0,
                        |port| dial(is_wsl, port),
                    ) {
                        Ok(epoch) => {
                            eprintln!(
                                "[ramsharedd] pooled cache reconnected epoch={epoch} mode=pooled_active"
                            );
                            next_attempt = None;
                            last_logged = None;
                        }
                        Err(ConnectFailure::Superseded) => {
                            next_attempt = None;
                        }
                        Err(ConnectFailure::Refused(reason)) => {
                            session.retire_to_origin_only(&reason);
                            break;
                        }
                        Err(ConnectFailure::Disconnected(reason)) => {
                            session.retire_to_origin_only(&reason);
                            if last_logged.as_deref() != Some(reason.as_str()) {
                                eprintln!(
                                    "[ramsharedd] pooled cache reconnect deferred: {reason}"
                                );
                                last_logged = Some(reason);
                            }
                            next_attempt = Some(Instant::now() + cooldown);
                        }
                    }
                }
            })
            .ok();
        Self { stop, thread }
    }
}

fn wait_for_stop(stop: &(Mutex<bool>, Condvar), dur: Duration) -> bool {
    let Ok(guard) = stop.0.lock() else {
        return true;
    };
    if *guard {
        return true;
    }
    if dur.is_zero() {
        return false;
    }
    stop.1
        .wait_timeout(guard, dur)
        .map(|(g, _)| *g)
        .unwrap_or(true)
}

impl Drop for PooledReconnectWorker {
    fn drop(&mut self) {
        self.request_stop();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}
