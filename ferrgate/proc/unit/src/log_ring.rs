//! A bounded queue of complete JSON lines. Keep the bytes together for a
//! single write, with one timestamp and length per line in a second ring.

use alloc::collections::VecDeque;

/// Maximum time a log record stays in memory, in seconds.
pub const LOG_LIFETIME: u64 = 30 * 24 * 60 * 60;

/// The byte limit bounds payloads and the record limit bounds bookkeeping
/// even for a stream of very short lines.
#[derive(Default)]
pub struct LogRing<const BYTES: usize, const RECORDS: usize> {
    bytes: VecDeque<u8>,
    records: VecDeque<(u64, usize)>,
    lost: u64,
}

// Ordinary deque growth can double a non-power-of-two allocation past
// the limit. Request only the next size class up to the configured cap.
fn room<T>(ring: &mut VecDeque<T>, more: usize, limit: usize) -> bool {
    let needed = ring.len().saturating_add(more);
    if needed <= ring.capacity() {
        return true;
    }
    let size = needed
        .checked_next_power_of_two()
        .unwrap_or(limit)
        .min(limit);
    ring.try_reserve_exact(size.saturating_sub(ring.len()))
        .is_ok()
}

impl<const BYTES: usize, const RECORDS: usize> LogRing<BYTES, RECORDS> {
    /// Append a batch, discarding the oldest lines first. A partial or
    /// oversize line cannot displace any complete record.
    pub fn push(&mut self, batch: &[u8], now: u64) {
        self.expire(now);
        for line in batch.split_inclusive(|&byte| byte == b'\n') {
            if !line.ends_with(b"\n") || line.len() > BYTES || RECORDS == 0 {
                self.lost = self.lost.saturating_add(1);
                continue;
            }
            while self.records.len() >= RECORDS
                || self.bytes.len().saturating_add(line.len()) > BYTES
            {
                self.discard();
            }
            if !room(&mut self.bytes, line.len(), BYTES) || !room(&mut self.records, 1, RECORDS) {
                self.lost = self.lost.saturating_add(1);
                continue;
            }
            self.bytes.extend(line);
            self.records.push_back((now, line.len()));
        }
    }

    fn discard(&mut self) {
        if let Some((_, size)) = self.records.pop_front() {
            self.bytes.drain(..size);
            self.lost = self.lost.saturating_add(1);
        }
    }

    /// Drop old records even when no new lines arrive.
    pub fn expire(&mut self, now: u64) {
        while self
            .records
            .front()
            .is_some_and(|&(at, _)| now.saturating_sub(at) >= LOG_LIFETIME)
        {
            self.discard();
        }
    }

    /// Payload bytes awaiting delivery.
    #[must_use]
    pub fn queued(&self) -> usize {
        self.bytes.len()
    }

    /// Records discarded since the ring was created.
    #[must_use]
    pub const fn lost(&self) -> u64 {
        self.lost
    }

    /// Oldest first. A failed write can retry the same lines.
    pub fn lines(&mut self) -> &[u8] {
        self.bytes.make_contiguous()
    }

    /// Release the records after delivery and reuse the storage.
    pub fn delivered(&mut self) {
        self.records.clear();
        self.bytes.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_limits_keep_whole_recent_lines_and_a_retry_keeps_order() {
        let mut ring = LogRing::<8, 3>::default();
        ring.push(b"a\nb\nc\nd\n", 0);
        assert_eq!(ring.lines(), b"b\nc\nd\n");
        ring.push(b"long\n", 1);
        assert_eq!(ring.lines(), b"d\nlong\n");
        ring.push(b"oversized\npartial", 2);
        assert_eq!(ring.lines(), b"d\nlong\n");
        assert_eq!(ring.lost(), 5);
        ring.delivered();
        ring.push(b"new\n", 3);
        assert_eq!(ring.lines(), b"new\n");
        assert_eq!(ring.lost(), 5);
    }

    #[test]
    fn a_stalled_upload_stays_within_both_allocation_limits() {
        let mut ring = LogRing::<524_288, 8192>::default();
        let mut record = [b'x'; 101];
        record[100] = b'\n';
        for i in 0..100_000 {
            ring.push(&record, i);
        }
        assert_eq!(ring.queued(), 524_288 / 101 * 101);
        assert_eq!(ring.lost(), 100_000 - 524_288 / 101);
        assert!(
            ring.bytes.capacity() <= 524_288,
            "{}",
            ring.bytes.capacity()
        );
        assert!(ring.records.capacity() <= 8192);
        assert!(ring.lines().chunks(101).all(|line| line == record));
    }

    #[test]
    fn thirty_days_expires_only_the_lines_that_reached_that_age() {
        let mut ring = LogRing::<16, 4>::default();
        ring.push(b"old\n", 1);
        ring.push(b"new\n", 2);
        ring.expire(LOG_LIFETIME);
        assert_eq!(ring.lines(), b"old\nnew\n");
        ring.expire(LOG_LIFETIME + 1);
        assert_eq!(ring.lines(), b"new\n");
        ring.expire(LOG_LIFETIME + 2);
        assert_eq!((ring.queued(), ring.lost()), (0, 2));
    }
}
