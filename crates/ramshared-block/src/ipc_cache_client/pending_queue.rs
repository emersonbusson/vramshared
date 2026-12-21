// Author: Emerson Busson
// Email: emersonbusson@gmail.com
// GitHub: https://github.com/emersonbusson
// LinkedIn: https://www.linkedin.com/in/emersonbusson
// Source: https://github.com/emersonbusson/vramshared
// File: crates/ramshared-block/src/ipc_cache_client/pending_queue.rs
//! Bounded FIFO byte queue with head cursor for nonblocking IPC frame writes.
//!
//! Avoids quadratic `Vec::drain(..written)` shifts across short writes while
//! capping retained heap capacity after bursts drain or cancel.

use std::io::{self, ErrorKind, Write};
use std::ops::Index;
use std::ops::Range;

use super::MAX_PENDING_MUTATION_BYTES;

/// Compaction threshold before shifting remaining bytes back to index 0.
const COMPACT_MIN_HEAD_BYTES: usize = 64 * 1024;

/// Maximum buffer capacity retained once the queue becomes empty.
pub(super) const MAX_RETAINED_PENDING_CAPACITY: usize = 256 * 1024;

/// Result of a nonblocking drain attempt against a writer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DrainOutcome {
    /// All queued bytes were written; the stream is frame-aligned.
    Empty,
    /// The socket pushed back (`WouldBlock`/`TimedOut`) with bytes still queued.
    Pending,
}

/// Bounded FIFO buffer storing unwritten tail bytes of IPC mutation frames.
#[derive(Clone, Debug, Default)]
pub(super) struct PendingFrameQueue {
    buf: Vec<u8>,
    head: usize,
    #[cfg(test)]
    compactions: usize,
}

impl PendingFrameQueue {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn as_slice(&self) -> &[u8] {
        &self.buf[self.head..]
    }

    pub(super) fn len(&self) -> usize {
        self.buf.len().saturating_sub(self.head)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[cfg(test)]
    pub(super) fn capacity(&self) -> usize {
        self.buf.capacity()
    }

    #[cfg(test)]
    pub(super) fn compactions(&self) -> usize {
        self.compactions
    }

    pub(super) fn extend_from_slice(&mut self, bytes: &[u8]) {
        if self.head > 0 && self.buf.len().saturating_add(bytes.len()) > MAX_PENDING_MUTATION_BYTES
        {
            self.compact();
        }
        self.buf.extend_from_slice(bytes);
    }

    pub(super) fn advance(&mut self, written: usize) {
        self.head = self.head.saturating_add(written).min(self.buf.len());
        if self.head == self.buf.len() {
            self.clear();
        } else if self.head >= COMPACT_MIN_HEAD_BYTES
            && self.head.saturating_mul(2) >= self.buf.len()
        {
            self.compact();
        }
    }

    pub(super) fn clear(&mut self) {
        self.buf.clear();
        self.head = 0;
        if self.buf.capacity() > MAX_RETAINED_PENDING_CAPACITY {
            self.buf.shrink_to(MAX_RETAINED_PENDING_CAPACITY);
        }
    }

    fn compact(&mut self) {
        let remaining = self.len();
        if remaining == 0 {
            self.clear();
            return;
        }
        self.buf.copy_within(self.head.., 0);
        self.buf.truncate(remaining);
        self.head = 0;
        #[cfg(test)]
        {
            self.compactions = self.compactions.saturating_add(1);
        }
    }
}

impl Index<Range<usize>> for PendingFrameQueue {
    type Output = [u8];

    fn index(&self, range: Range<usize>) -> &Self::Output {
        &self.as_slice()[range]
    }
}

/// Drains as much of `pending` as `writer` accepts without blocking.
///
/// Explicitly distinguishes [`DrainOutcome::Empty`] from
/// [`DrainOutcome::Pending`] when the peer signals `WouldBlock` or `TimedOut`.
pub(super) fn drain_pending_writer<W: Write>(
    writer: &mut W,
    pending: &mut PendingFrameQueue,
) -> io::Result<DrainOutcome> {
    while !pending.is_empty() {
        match writer.write(pending.as_slice()) {
            Ok(0) => {
                return Err(io::Error::new(
                    ErrorKind::WriteZero,
                    "IPC stream made no progress",
                ));
            }
            Ok(written) => pending.advance(written),
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error)
                if error.kind() == ErrorKind::WouldBlock || error.kind() == ErrorKind::TimedOut =>
            {
                return Ok(DrainOutcome::Pending);
            }
            Err(error) => return Err(error),
        }
    }
    Ok(DrainOutcome::Empty)
}
