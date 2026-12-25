// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-block/src/ipc_cache_client/operation_tests.rs
//! Shared-budget tests use real silent Unix peers and no GPU allocations.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use crate::BoundedCache;

#[test]
fn shared_read_deadline_does_not_multiply_silent_peer_waits() {
    let timeout = Duration::from_millis(30);
    let mut clients = Vec::new();
    let mut peers = Vec::new();
    for _ in 0..4 {
        let (client, peer) = UnixStream::pair().unwrap();
        clients.push(IpcCacheClient::new(client, timeout, 4096));
        peers.push(peer);
    }
    let started = Instant::now();
    let deadline = started + timeout;
    for client in &mut clients {
        assert_ne!(client.read_until(0, &mut [0; 4], deadline), CacheRead::Hit);
    }
    assert!(
        started.elapsed() < Duration::from_millis(90),
        "shared read deadline became one full timeout per silent peer"
    );
    assert_eq!(
        clients[1].state(),
        CacheState::Active,
        "an expired shared budget revoked an uncontacted peer"
    );
    drop(peers);
}

#[test]
fn expired_read_and_refresh_start_no_frames_or_peer_revocation() {
    use std::io::Read;
    let (client, mut peer) = UnixStream::pair().unwrap();
    let mut client = IpcCacheClient::new(client, Duration::from_millis(30), 4096);
    let expired = Instant::now();
    assert_eq!(client.read_until(0, &mut [0; 4], expired), CacheRead::Miss);
    assert!(client.refresh_until(expired).is_err());
    assert_eq!(client.state(), CacheState::Active);
    peer.set_nonblocking(true).unwrap();
    assert_eq!(
        peer.read(&mut [0; 32]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn expired_release_is_unconfirmed_and_never_replays_a_control_frame() {
    use std::io::Read;
    let (client, mut peer) = UnixStream::pair().unwrap();
    let mut client = IpcCacheClient::new(client, Duration::from_millis(30), 4096);
    assert_eq!(client.disable_until(Instant::now()), CacheMutation::Failed);
    assert_eq!(client.state(), CacheState::Stuck);
    assert_eq!(client.disable(), CacheMutation::Failed);
    peer.set_nonblocking(true).unwrap();
    assert_eq!(
        peer.read(&mut [0; 32]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn shared_refresh_deadline_preserves_uncontacted_peers() {
    let mut clients = Vec::new();
    let mut peers = Vec::new();
    for _ in 0..4 {
        let (client, peer) = UnixStream::pair().unwrap();
        clients.push(IpcCacheClient::new(client, Duration::from_millis(30), 4096));
        peers.push(peer);
    }
    let started = Instant::now();
    let deadline = started + Duration::from_millis(30);
    for client in &mut clients {
        assert!(client.refresh_until(deadline).is_err());
    }
    assert!(started.elapsed() < Duration::from_millis(90));
    assert_eq!(clients[1].state(), CacheState::Active);
    drop(peers);
}

#[test]
fn caller_cannot_extend_the_clients_local_read_timeout() {
    let (client, _peer) = UnixStream::pair().unwrap();
    let mut client = IpcCacheClient::new(client, Duration::from_millis(30), 4096);
    let started = Instant::now();
    assert_eq!(
        client.read_until(0, &mut [0; 4], started + Duration::from_secs(1)),
        CacheRead::Failed
    );
    assert!(started.elapsed() < Duration::from_millis(90));
}

/// Under continuous write mirrors, once `HEARTBEAT_FRESHNESS_URGENT` (1.5 s)
/// has elapsed since the last heartbeat, `update()` pauses write mirrors into
/// invalidations and `refresh_until()` issues a real `MSG_HEARTBEAT_REQ`
/// instead of starving past the 5 s `GPU_BUDGET_MAX_AGE_MS` gate.
#[test]
fn urgent_heartbeat_pauses_write_mirrors_and_refreshes_under_continuous_updates() {
    use std::io::{Read, Write};
    assert_eq!(HEARTBEAT_FRESHNESS_URGENT, Duration::from_millis(1_500));
    let (client_sock, mut peer) = UnixStream::pair().unwrap();
    let mut client = IpcCacheClient::new(client_sock, Duration::from_millis(200), 4096);
    client.last_heartbeat_at =
        Some(Instant::now() - HEARTBEAT_FRESHNESS_URGENT - Duration::from_millis(50));
    client.last_update_at = Some(Instant::now());
    client.last_mutation_at = Some(Instant::now());

    // Write mirror yields immediately to invalidation (`Skipped`) while heartbeat is urgent.
    assert_eq!(client.update(0, &[7u8; 4096]), CacheMutation::Skipped);
    let mut hdr_buf = [0u8; FRAME_HEADER_LEN];
    peer.read_exact(&mut hdr_buf).unwrap();
    let update_frame = FrameHeader::decode(&hdr_buf).unwrap();
    assert_eq!(
        update_frame.msg_type, MSG_INVALIDATE_REQ,
        "urgent heartbeat must convert write mirrors to lightweight invalidations"
    );

    // Peer thread answers the urgent heartbeat round-trip.
    let worker = std::thread::spawn(move || {
        let mut req_buf = [0u8; FRAME_HEADER_LEN];
        peer.read_exact(&mut req_buf).unwrap();
        let req = FrameHeader::decode(&req_buf).unwrap();
        assert_eq!(req.msg_type, MSG_HEARTBEAT_REQ);
        let resp = FrameHeader {
            msg_type: MSG_HEARTBEAT_RESP,
            status: STATUS_OK,
            correlation_id: req.correlation_id,
            offset: 4096,
            payload_len: 0,
            aux: 64,
        };
        peer.write_all(&resp.encode()).unwrap();
    });

    let refreshed = client
        .refresh_until(Instant::now() + Duration::from_millis(200))
        .expect("urgent heartbeat must complete under continuous write load");
    assert_eq!(refreshed, 64 * 1024);
    worker.join().unwrap();
}

/// Mid-frame stream integrity wins over urgency: an unwritten `pending_frame`
/// that cannot drain must never allow `MSG_HEARTBEAT_REQ` to interleave on the
/// wire.
#[test]
fn urgent_heartbeat_never_interleaves_mid_frame_pending_buffer() {
    use std::io::Read;
    let (client_sock, mut peer) = UnixStream::pair().unwrap();
    // Saturate the peer receive buffer so nonblocking pending drain stalls.
    client_sock.set_nonblocking(true).unwrap();
    let filler = vec![0xAAu8; 64 * 1024];
    while client_sock.try_clone().unwrap().write(&filler).is_ok() {}
    client_sock.set_nonblocking(false).unwrap();

    let mut client = IpcCacheClient::new(client_sock, Duration::from_millis(100), 4096);
    client.cached_bytes = 128 * 1024;
    client.cached_bytes_known = true;
    client.last_heartbeat_at =
        Some(Instant::now() - HEARTBEAT_FRESHNESS_URGENT - Duration::from_millis(50));
    client.pending_frame.extend_from_slice(&[0x55u8; 32]);

    // Returns last observed bytes without pushing a heartbeat frame mid-stream.
    let observed = client
        .refresh_until(Instant::now() + Duration::from_millis(100))
        .expect("stalled pending_frame falls back to observed bytes");
    assert_eq!(observed, 128 * 1024);
    assert_eq!(client.seq, 0, "must not allocate or send MSG_HEARTBEAT_REQ");
    let mut drain = [0u8; 16];
    let _ = peer.read(&mut drain);
}

#[test]
fn write_mirror_admits_bounded_byte_burst_before_pausing_for_reads() {
    use std::io::Read;
    let (client_sock, mut peer) = UnixStream::pair().unwrap();
    let drainer = std::thread::spawn(move || {
        let mut buf = [0u8; 64 * 1024];
        while let Ok(n) = peer.read(&mut buf) {
            if n == 0 {
                break;
            }
        }
    });
    let mut client = IpcCacheClient::new(client_sock, Duration::from_millis(200), 4096);
    let chunk = vec![0x33u8; MAX_MUTATION_FRAME_DATA_BYTES];
    let burst_frames = MAX_WRITE_MIRROR_BURST_BYTES / MAX_MUTATION_FRAME_DATA_BYTES;
    for i in 0..burst_frames {
        assert_eq!(
            client.update((i * MAX_MUTATION_FRAME_DATA_BYTES) as u64, &chunk),
            CacheMutation::Accepted,
            "write-mirror frame {i} inside 1 MiB burst must be admitted"
        );
    }
    // Next frame crosses MAX_WRITE_MIRROR_BURST_BYTES and pauses into invalidation.
    assert_eq!(
        client.update(
            (burst_frames * MAX_MUTATION_FRAME_DATA_BYTES) as u64,
            &chunk
        ),
        CacheMutation::Skipped
    );
    assert!(client.mirror_pause_until.is_some());
    // Clearing the unacked window resets the burst counter cleanly.
    client.mirror_pause_until = None;
    client.clear_unacked_mutation_window();
    assert_eq!(client.update(0, &chunk), CacheMutation::Accepted);
    drop(client);
    drainer.join().unwrap();
}
