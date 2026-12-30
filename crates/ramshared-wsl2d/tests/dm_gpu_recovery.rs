// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-wsl2d/tests/dm_gpu_recovery.rs
//! Real isolated worker against disposable channel frames, without a disk.
#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use ramshared_block::dm_cache::{CacheEvent, serve_one};
use ramshared_block::ipc_cache_client::PacingPolicy;
use ramshared_block::{
    AllowCacheAdmission, BestEffortCache, CacheMutation, CacheRead, IpcCacheClient,
    RefuseCacheAdmission,
};
use std::io::{Cursor, Read};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const CAP: u64 = 16 * 1024 * 1024;
const PAGE: usize = 4096;
const HEADER: usize = 24;

struct Worker(Child);

impl Worker {
    fn stop(&mut self) {
        if self.0.try_wait().unwrap().is_none() {
            self.0.kill().unwrap();
        }
        let end = Instant::now() + Duration::from_secs(3);
        while self.0.try_wait().unwrap().is_none() {
            assert!(Instant::now() < end, "isolated worker did not exit");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Ok(None) = self.0.try_wait() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn spawn(daemon: &Path) -> (Worker, IpcCacheClient) {
    let (socket, child) = UnixStream::pair().unwrap();
    let mut command = Command::new(daemon);
    assert!(
        ramshared_dxg::interop::bind_session_relay(&mut command),
        "missing interactive relay"
    );
    let worker = Worker(
        command
            .args([
                "__gpu_worker",
                "--fd",
                "0",
                "--target-bytes",
                &CAP.to_string(),
                "--chunk-bytes",
                &CAP.to_string(),
                "--reserve-floor",
                "2147483648",
                "--compression",
            ])
            .stdin(Stdio::from(OwnedFd::from(child)))
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    assert_eq!(
        std::fs::read_link(format!("/proc/{}/exe", worker.0.id())).unwrap(),
        daemon
    );
    let client = IpcCacheClient::with_pacing(
        socket,
        Duration::from_secs(5),
        CAP,
        PacingPolicy::immediate(),
    );
    (worker, client)
}

fn frame(id: u64, kind: u64, byte: u8) -> Cursor<Vec<u8>> {
    let mut frame = vec![byte; HEADER + PAGE];
    frame[..8].copy_from_slice(&id.to_le_bytes());
    frame[8..16].copy_from_slice(&8_u64.to_le_bytes());
    frame[16..HEADER].copy_from_slice(&kind.to_le_bytes());
    Cursor::new(frame)
}

#[test]
#[ignore = "disposable WSL lab only, no installed release or existing workload"]
fn d3d12_worker_loss_and_cold_replacement() {
    // Running this against a workstation release previously coincided with
    // a fatal interop fault. Only exercise the daemon built with this test.
    assert_eq!(
        std::env::var("RAMSHARED_DISPOSABLE_WSL_LAB").as_deref(),
        Ok("1")
    );
    assert_eq!(
        std::fs::symlink_metadata("/opt/ramshared")
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::NotFound
    );
    let daemon = std::fs::canonicalize(env!("CARGO_BIN_EXE_ramsharedd")).unwrap();
    for (i, byte) in [0x65, 0xaa].into_iter().enumerate() {
        let (mut worker, mut client) = spawn(&daemon);
        let handshake = client.perform_handshake();
        let target = client.target_bytes();
        if handshake.is_err() || target == 0 {
            worker.stop();
            let mut log = String::new();
            worker
                .0
                .stderr
                .take()
                .unwrap()
                .take(4096)
                .read_to_string(&mut log)
                .unwrap();
            panic!("no GPU admission: {handshake:?} {log}");
        }
        assert!(target <= CAP);
        let serve = |record: &mut Cursor<Vec<u8>>, cache: &mut IpcCacheClient| {
            serve_one(record, CAP, cache, &AllowCacheAdmission).unwrap()
        };
        assert_eq!(
            serve(&mut frame(1, 2, 0), &mut client),
            CacheEvent::Replied(CacheRead::Miss)
        );
        assert_eq!(
            serve(&mut frame(2, 1, byte), &mut client),
            CacheEvent::Offered(CacheMutation::Accepted)
        );
        std::thread::sleep(Duration::from_millis(100));
        let mut read = frame(3, 2, 0);
        assert_eq!(
            serve(&mut read, &mut client),
            CacheEvent::Replied(CacheRead::Hit)
        );
        assert_eq!(&read.get_ref()[2 * HEADER + PAGE..], &[byte; PAGE]);
        if i == 1 {
            assert_eq!(
                serve_one(&mut frame(4, 2, 0), CAP, &mut client, &RefuseCacheAdmission).unwrap(),
                CacheEvent::Revoked
            );
        }
        worker.stop();
        if i == 0 {
            assert_eq!(
                serve(&mut frame(4, 2, 0), &mut client),
                CacheEvent::Replied(CacheRead::Failed)
            );
        }
        let mut log = String::new();
        worker
            .0
            .stderr
            .take()
            .unwrap()
            .take(4096)
            .read_to_string(&mut log)
            .unwrap();
        assert!(
            log.contains("d3d12_carveout_worker_launch"),
            "D3D12 placement was not confirmed"
        );
        eprintln!(
            "worker={} backend=d3d12 target_bytes={target} cold_miss=1 verified_bytes={PAGE}",
            i + 1
        );
    }
}
