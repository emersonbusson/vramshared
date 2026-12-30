// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-block/src/dm_cache.rs
//! Device mapper cache channel. Callers own the verified endpoint, worker,
//! lease and origin identity. No disk descriptor or swap authority is needed.
use crate::{BoundedCache, CacheAdmission, CacheMutation, CacheRead};
use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

const SECTOR_BYTES: u64 = 512;
const PAGE_BYTES: usize = 4096;
const HEADER_BYTES: usize = 24;
const STORE: u64 = 1;
const LOOKUP: u64 = 2;
const HIT: u64 = 3;
const MISS: u64 = 4;
const REVOCATION_BUDGET: Duration = Duration::from_millis(4);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheEvent {
    Offered(CacheMutation),
    Replied(CacheRead),
    Idle(Result<u64, &'static str>),
    Expired,
    Revoked,
}

/// One bidirectional record endpoint. Keep decoding and lease enforcement
/// in one implementation across files, test transports and worker types.
pub trait CacheChannel: Read + Write {}
impl<T: Read + Write> CacheChannel for T {}

/// Serve a single frame from an already bound stream. A short read or write
/// is an invalid record, never a prefix to concatenate with another request.
pub fn serve_one(
    device: &mut dyn CacheChannel,
    capacity: u64,
    cache: &mut dyn BoundedCache,
    lease: &dyn CacheAdmission,
) -> io::Result<CacheEvent> {
    if capacity == 0 || !capacity.is_multiple_of(PAGE_BYTES as u64) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut buf = [0u8; HEADER_BYTES + PAGE_BYTES];
    match device.read(&mut buf) {
        // A quiet disk must not starve the isolated worker's heartbeat.
        // No origin read waits on this exchange.
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
            if lease.admit_cache().is_err() {
                if !lease.cache_revocation_pending() {
                    cache.disable_until(Instant::now() + REVOCATION_BUDGET);
                }
                return Ok(CacheEvent::Revoked);
            }
            let deadline = Instant::now() + crate::DEFAULT_READ_TIMEOUT;
            return Ok(CacheEvent::Idle(cache.refresh_until(deadline)));
        }
        Ok(n) if n == buf.len() => {}
        Ok(_) => return Err(io::ErrorKind::UnexpectedEof.into()),
        Err(e) => return Err(e),
    }
    let word = |i: usize| {
        let mut bytes = [0; 8];
        bytes.copy_from_slice(&buf[i..i + 8]);
        u64::from_le_bytes(bytes)
    };
    let id = word(0);
    let kind = word(16);
    let offset = word(8)
        .checked_mul(SECTOR_BYTES)
        .filter(|o| o.is_multiple_of(PAGE_BYTES as u64))
        .filter(|o| {
            capacity
                .checked_sub(*o)
                .is_some_and(|n| n >= PAGE_BYTES as u64)
        })
        .ok_or(io::ErrorKind::InvalidData)?;
    if id == 0 || !matches!(kind, STORE | LOOKUP) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if lease.admit_cache().is_err() {
        if !lease.cache_revocation_pending() {
            cache.disable_until(Instant::now() + REVOCATION_BUDGET);
        }
        return Ok(CacheEvent::Revoked);
    }
    let data = &mut buf[HEADER_BYTES..];
    if kind == STORE {
        let result = cache.update(offset, data);
        if lease.admit_cache().is_err() {
            cache.disable_until(Instant::now() + REVOCATION_BUDGET);
            return Ok(CacheEvent::Revoked);
        }
        return Ok(CacheEvent::Offered(result));
    }
    // The kernel falls back independently after 5 ms. Finish the one
    // outstanding IPC frame under the normal worker cap so scheduler
    // jitter does not destroy framing and permanently evict the worker.
    // A late reply is rejected by request ID and expiry in the driver.
    let result = cache.read_until(offset, data, Instant::now() + crate::DEFAULT_READ_TIMEOUT);
    if lease.admit_cache().is_err() {
        cache.disable_until(Instant::now() + REVOCATION_BUDGET);
        return Ok(CacheEvent::Revoked);
    }
    let reply = if result == CacheRead::Hit {
        HIT
    } else {
        data.fill(0);
        MISS
    };
    buf[16..HEADER_BYTES].copy_from_slice(&reply.to_le_bytes());
    match device.write(&buf) {
        Ok(n) if n == buf.len() => Ok(CacheEvent::Replied(result)),
        Ok(_) => Err(io::ErrorKind::WriteZero.into()),
        Err(e) if e.raw_os_error() == Some(rustix::io::Errno::STALE.raw_os_error()) => {
            Ok(CacheEvent::Expired)
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AllowCacheAdmission, BestEffortCache, CacheState, RefuseCacheAdmission};

    #[derive(Default)]
    struct Worker {
        value: Option<u8>,
    }

    impl BestEffortCache for Worker {
        fn read(&mut self, _: u64, dst: &mut [u8]) -> CacheRead {
            if let Some(b) = self.value {
                dst.fill(b);
                CacheRead::Hit
            } else {
                CacheRead::Miss
            }
        }
        fn update(&mut self, _: u64, data: &[u8]) -> CacheMutation {
            self.value = data.first().copied();
            CacheMutation::Accepted
        }
        fn promote(&mut self, o: u64, data: &[u8]) -> CacheMutation {
            self.update(o, data)
        }
        fn disable(&mut self) -> CacheMutation {
            self.value = None;
            CacheMutation::Accepted
        }
        fn state(&self) -> CacheState {
            CacheState::Active
        }
    }
    impl BoundedCache for Worker {
        fn read_until(&mut self, o: u64, dst: &mut [u8], _: Instant) -> CacheRead {
            self.read(o, dst)
        }
        fn disable_until(&mut self, _: Instant) -> CacheMutation {
            self.disable()
        }
        fn refresh_until(&mut self, _: Instant) -> Result<u64, &'static str> {
            Ok(0)
        }
    }

    fn request(kind: u64, sector: u64) -> io::Cursor<Vec<u8>> {
        let mut bytes = vec![0x5a; HEADER_BYTES + PAGE_BYTES];
        bytes[8..16].copy_from_slice(&sector.to_le_bytes());
        bytes[16..24].copy_from_slice(&kind.to_le_bytes());
        io::Cursor::new(bytes)
    }

    #[test]
    fn store_hit_miss_and_revocation() -> io::Result<()> {
        struct Pending;
        impl CacheAdmission for Pending {
            fn admit_cache(&self) -> Result<(), String> {
                Err("waiting for lease".into())
            }
            fn cache_revocation_pending(&self) -> bool {
                true
            }
        }
        let mut cache = Worker::default();
        let allow = AllowCacheAdmission;
        assert_eq!(
            serve_one(&mut request(STORE, 8), 8192, &mut cache, &allow)?,
            CacheEvent::Offered(CacheMutation::Accepted)
        );
        let mut pending = request(LOOKUP, 8);
        assert_eq!(
            serve_one(&mut pending, 8192, &mut cache, &Pending)?,
            CacheEvent::Revoked
        );
        assert_eq!(pending.get_ref().len(), HEADER_BYTES + PAGE_BYTES);
        let mut io = request(LOOKUP, 8);
        assert_eq!(
            serve_one(&mut io, 8192, &mut cache, &allow)?,
            CacheEvent::Replied(CacheRead::Hit)
        );
        let reply = &io.get_ref()[HEADER_BYTES + PAGE_BYTES..];
        assert_eq!(&reply[0..16], &io.get_ref()[0..16]);
        assert_eq!(&reply[16..24], &HIT.to_le_bytes());
        assert!(reply[24..].iter().all(|b| *b == 0x5a));
        assert_eq!(
            serve_one(
                &mut request(LOOKUP, 8),
                8192,
                &mut cache,
                &RefuseCacheAdmission
            )?,
            CacheEvent::Revoked
        );
        let mut io = request(LOOKUP, 8);
        assert_eq!(
            serve_one(&mut io, 8192, &mut cache, &allow)?,
            CacheEvent::Replied(CacheRead::Miss)
        );
        assert!(io.get_ref().ends_with(&[0; PAGE_BYTES]));
        Ok(())
    }

    #[test]
    fn malformed_records_do_not_reach_the_worker() {
        let mut worker = Worker::default();
        for mut io in [
            request(0, 0),
            request(HIT, 0),
            request(STORE, 1),
            request(STORE, u64::MAX),
            request(STORE, 16),
            io::Cursor::new(vec![1; 20]),
        ] {
            assert!(serve_one(&mut io, 8192, &mut worker, &AllowCacheAdmission).is_err());
        }
        assert_eq!(worker.value, None);
    }

    #[test]
    fn a_lease_lost_during_io_revokes_the_copy_and_suppresses_the_reply() -> io::Result<()> {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct Once(AtomicBool);
        impl CacheAdmission for Once {
            fn admit_cache(&self) -> Result<(), String> {
                self.0
                    .swap(false, Ordering::SeqCst)
                    .then_some(())
                    .ok_or_else(|| "revoked".into())
            }
        }
        for kind in [LOOKUP, STORE] {
            let mut cache = Worker { value: Some(9) };
            let mut io = request(kind, 0);
            let lease = Once(AtomicBool::new(true));
            assert_eq!(
                serve_one(&mut io, 4096, &mut cache, &lease)?,
                CacheEvent::Revoked
            );
            assert_eq!(io.get_ref().len(), HEADER_BYTES + PAGE_BYTES);
            assert_eq!(cache.value, None);
        }
        Ok(())
    }

    #[test]
    fn dm_channel_drains_late_frame_before_next_lookup() -> io::Result<()> {
        use crate::gpu_cache_worker::{
            FRAME_HEADER_LEN, FrameHeader, MSG_READ_REQ, MSG_READ_RESP, STATUS_OK,
        };
        use std::os::unix::net::UnixStream;

        let (client, mut peer) = UnixStream::pair()?;
        let worker = std::thread::spawn(move || -> io::Result<()> {
            for byte in [7, 9] {
                let mut header = [0; FRAME_HEADER_LEN];
                peer.read_exact(&mut header)?;
                let frame = FrameHeader::decode(&header).ok_or(io::ErrorKind::InvalidData)?;
                assert_eq!(frame.msg_type, MSG_READ_REQ);
                if byte == 7 {
                    std::thread::sleep(Duration::from_millis(15));
                }
                let reply = FrameHeader {
                    msg_type: MSG_READ_RESP,
                    status: STATUS_OK,
                    correlation_id: frame.correlation_id,
                    offset: frame.offset,
                    payload_len: PAGE_BYTES as u32,
                    aux: 64,
                };
                peer.write_all(&reply.encode())?;
                peer.write_all(&[byte; PAGE_BYTES])?;
            }
            Ok(())
        });
        let mut cache = crate::IpcCacheClient::new(client, Duration::from_millis(100), 1 << 20);
        for byte in [7, 9] {
            let mut device = request(LOOKUP, 0);
            let event = serve_one(&mut device, 4096, &mut cache, &AllowCacheAdmission)?;
            assert_eq!(event, CacheEvent::Replied(CacheRead::Hit));
            assert_eq!(cache.state(), CacheState::Active);
            assert_eq!(
                &device.get_ref()[HEADER_BYTES * 2 + PAGE_BYTES..],
                &[byte; PAGE_BYTES]
            );
        }
        worker.join().map_err(|_| io::ErrorKind::Other)?
    }

    #[test]
    fn transport_errors_never_join_two_records() {
        struct Device(i32);
        impl Read for Device {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                if self.0 < 0 {
                    return Err(io::Error::from_raw_os_error(-self.0));
                }
                request(LOOKUP, 0).read(out)
            }
        }
        impl Write for Device {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                if self.0 == 0 {
                    Ok(1)
                } else {
                    Err(io::Error::from_raw_os_error(self.0))
                }
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let attempt = |code, size| {
            serve_one(
                &mut Device(code),
                size,
                &mut Worker::default(),
                &AllowCacheAdmission,
            )
        };
        use rustix::io::Errno;
        let idle = -Errno::AGAIN.raw_os_error();
        assert_eq!(attempt(idle, 4096).ok(), Some(CacheEvent::Idle(Ok(0))));
        let mut worker = Worker { value: Some(7) };
        assert_eq!(
            serve_one(&mut Device(idle), 4096, &mut worker, &RefuseCacheAdmission).ok(),
            Some(CacheEvent::Revoked)
        );
        assert_eq!(worker.value, None);
        assert_eq!(
            attempt(Errno::STALE.raw_os_error(), 4096).ok(),
            Some(CacheEvent::Expired)
        );
        for code in [0, Errno::IO.raw_os_error(), -Errno::IO.raw_os_error()] {
            assert!(attempt(code, 4096).is_err());
        }
        assert!(attempt(0, 1).is_err());
    }
}
