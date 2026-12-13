//! Ordered delivery within one bounded QUIC receive window (RFC 9000
//! §§2.2, 4.5, 19.6, 19.8). Use a separate buffer for each stream and
//! each CRYPTO encryption level. The connection accounts for increases
//! in [`Buffer::highest`] across streams, including RESET_STREAM sizes.

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::ops::Range;

/// The reason an insertion failed. No failure advances the read position.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    /// The end exceeds the configured credit or the QUIC offset space.
    Limit,
    /// More than sixteen disjoint gaps within the received extent.
    Gaps,
    /// A FIN changes the size or a byte lies beyond it.
    FinalSize,
    /// Different bytes at the same offset, even after delivery.
    Conflict,
    /// An allocation failed.
    Exhausted,
}

/// Sorted, nonempty, nonadjacent runs. Keeping the delivered prefix lets
/// us compare retransmissions exactly. No gap consumes payload storage.
#[derive(Debug, Default)]
struct Run {
    start: usize,
    bytes: VecDeque<u8>,
}

impl Run {
    fn end(&self) -> usize {
        self.start.saturating_add(self.bytes.len())
    }

    fn check(&self, start: usize, data: &[u8]) -> Result<(), Error> {
        let skip = start.saturating_sub(self.start);
        let incoming = data
            .get(self.start.saturating_sub(start)..)
            .ok_or(Error::Conflict)?;
        let overlap = incoming.len().min(self.bytes.len().saturating_sub(skip));
        if !self
            .bytes
            .iter()
            .skip(skip)
            .take(overlap)
            .eq(incoming.iter().take(overlap))
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    // Merge the new bytes and any following runs they bridge into this
    // run. Only the last run can extend past the incoming bytes.
    fn merge(&mut self, start: usize, data: &[u8], following: &[Run]) -> Result<(), Error> {
        let left = self.start.min(start);
        let end = start.saturating_add(data.len());
        let right = end.max(following.last().unwrap_or(self).end());
        let more = right.saturating_sub(left).saturating_sub(self.bytes.len());
        self.bytes.try_reserve(more).map_err(|_| Error::Exhausted)?;

        let skip = self.end().saturating_sub(start);
        for &byte in data.iter().take(self.start.saturating_sub(start)).rev() {
            self.bytes.push_front(byte);
        }
        self.start = left;
        self.bytes.extend(data.iter().skip(skip).copied());
        if let Some(last) = following.last() {
            self.bytes.extend(
                last.bytes
                    .iter()
                    .skip(end.saturating_sub(last.start))
                    .copied(),
            );
        }
        Ok(())
    }
}

/// A single fixed absolute credit limit. There are at most seventeen
/// runs (the prefix plus one run following each gap).
#[derive(Debug)]
pub struct Buffer {
    limit: usize,
    runs: Vec<Run>,
    highest: usize,
    final_size: Option<usize>,
}

impl Buffer {
    /// Start empty. No allocation depends on the limit.
    #[must_use]
    pub const fn new(limit: usize) -> Self {
        Self {
            limit,
            runs: Vec::new(),
            highest: 0,
            final_size: None,
        }
    }

    /// The largest exclusive offset observed, including empty frames.
    #[must_use]
    pub fn highest(&self) -> u64 {
        self.highest as u64
    }

    /// True only when a final size is known and every byte was delivered.
    #[must_use]
    pub fn finished(&self) -> bool {
        self.final_size == Some(self.delivered())
    }

    fn delivered(&self) -> usize {
        self.runs
            .first()
            .filter(|run| run.start == 0)
            .map_or(0, Run::end)
    }

    /// Insert one fragment and return only bytes newly contiguous from
    /// offset zero. Exact repeats are harmless. A zero-byte FIN may arrive
    /// before the data. A reset's final size can be checked the same way
    /// before dropping the buffer.
    pub fn insert(&mut self, offset: u64, data: &[u8], fin: bool) -> Result<Vec<u8>, Error> {
        let start = usize::try_from(offset).map_err(|_| Error::Limit)?;
        let end = start.checked_add(data.len()).ok_or(Error::Limit)?;
        if end > self.limit || end as u64 >= 1_u64 << 62 {
            return Err(Error::Limit);
        }
        if (fin && end < self.highest) || self.final_size.is_some_and(|size| end > size) {
            return Err(Error::FinalSize);
        }

        let highest = self.highest.max(end);
        let mut output = Vec::new();
        if data.is_empty() {
            self.check_gaps(highest, self.runs.len(), false, 0)?;
        } else {
            let from = self.runs.partition_point(|run| run.end() < start);
            let to = self.runs.partition_point(|run| run.start <= end);
            let touched = self.runs.get(from..to).ok_or(Error::Conflict)?;
            for run in touched {
                run.check(start, data)?;
            }
            let left = touched.first().map_or(start, |run| start.min(run.start));
            let right = touched.last().map_or(end, |run| end.max(run.end()));
            let runs = self
                .runs
                .len()
                .saturating_sub(touched.len())
                .saturating_add(1);
            self.check_gaps(highest, runs, left == 0, right)?;
            let delivered = self.delivered();
            if left == 0 {
                output
                    .try_reserve_exact(right.saturating_sub(delivered))
                    .map_err(|_| Error::Exhausted)?;
            }
            self.insert_run(from..to, start, data)?;
            if let Some(prefix) = self.runs.first().filter(|run| run.start == 0) {
                output.extend(prefix.bytes.iter().skip(delivered).copied());
            }
        }
        self.highest = highest;
        if fin {
            self.final_size = Some(end);
        }
        Ok(output)
    }

    // Each run follows one gap unless it starts at zero. An empty
    // frame can put the highest offset beyond the last run, adding a
    // trailing gap. Count after merging, before any allocation.
    fn check_gaps(
        &self,
        highest: usize,
        runs: usize,
        starts_at_zero: bool,
        right: usize,
    ) -> Result<(), Error> {
        let prefix = starts_at_zero || self.delivered() != 0;
        let last = right.max(self.runs.last().map_or(0, Run::end));
        let gaps = runs
            .saturating_sub(usize::from(prefix))
            .saturating_add(usize::from(last < highest));
        if gaps > 16 {
            return Err(Error::Gaps);
        }
        Ok(())
    }

    fn insert_run(
        &mut self,
        indices: Range<usize>,
        start: usize,
        data: &[u8],
    ) -> Result<(), Error> {
        if indices.is_empty() {
            self.runs.try_reserve(1).map_err(|_| Error::Exhausted)?;
            let mut run = Run {
                start,
                ..Run::default()
            };
            run.merge(start, data, &[])?;
            self.runs.insert(indices.start, run);
        } else {
            let (first, rest) = self
                .runs
                .get_mut(indices.clone())
                .and_then(|runs| runs.split_first_mut())
                .ok_or(Error::Conflict)?;
            first.merge(start, data, rest)?;
            self.runs
                .drain(indices.start.saturating_add(1)..indices.end);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn holes_bridges_and_retransmissions_deliver_once() {
        let mut b = Buffer::new(12);
        assert!(b.insert(8, b"ijkl", true).unwrap().is_empty());
        assert_eq!(b.highest(), 12);
        assert!(!b.finished());
        assert_eq!(b.insert(8, b"ijkX", false), Err(Error::Conflict));
        b.insert(4, b"ef", false).unwrap();
        b.insert(3, b"de", false).unwrap();
        assert_eq!(b.insert(0, b"ab", false).unwrap(), b"ab");
        assert_eq!(b.insert(1, b"bcdefghij", false).unwrap(), b"cdefghijkl");
        assert!(b.finished());
        assert!(b.insert(0, b"abcdefghijkl", true).unwrap().is_empty());
        assert_eq!(b.insert(2, b"cD", false), Err(Error::Conflict));
        assert!(b.finished());
    }

    #[test]
    fn final_size_credit_and_empty_frames() {
        let mut empty = Buffer::new(0);
        assert!(!empty.finished());
        assert!(empty.insert(0, &[], true).unwrap().is_empty());
        assert!(empty.finished());
        let mut b = Buffer::new(100);
        assert_eq!(b.insert(u64::MAX, b"x", false), Err(Error::Limit));
        assert_eq!(b.insert(99, b"xy", false), Err(Error::Limit));
        assert_eq!(b.insert(101, b"", true), Err(Error::Limit));
        assert_eq!(b.highest(), 0);
        b.insert(8, &[], false).unwrap();
        assert_eq!(b.highest(), 8);
        assert_eq!(b.insert(0, b"abc", true), Err(Error::FinalSize));
        b.insert(8, &[], true).unwrap();
        assert!(!b.finished());
        assert_eq!(b.insert(8, b"z", false), Err(Error::FinalSize));
        assert_eq!(b.insert(9, &[], true), Err(Error::FinalSize));
        assert_eq!(b.insert(0, b"abcdefgh", false).unwrap(), b"abcdefgh");
        assert!(b.finished());
        assert_eq!(b.insert(0, &[], true), Err(Error::FinalSize));

        let mut sparse = Buffer::new(usize::MAX);
        assert_eq!(sparse.insert(1 << 62, &[], false), Err(Error::Limit));
        sparse.insert(1_000_000_000, b"x", true).unwrap();
        assert_eq!(sparse.runs[0].bytes.len(), 1);
    }

    #[test]
    fn sixteen_gaps_can_be_joined_without_a_transient_seventeenth() {
        let mut b = Buffer::new(35);
        for at in (1..=31).step_by(2) {
            assert!(b.insert(at, b".", false).unwrap().is_empty());
        }
        assert_eq!(b.insert(33, b".", true), Err(Error::Gaps));
        assert_eq!(b.insert(34, b"", true), Err(Error::Gaps));
        assert_eq!(b.highest(), 32);
        assert_eq!(b.insert(0, b".", false).unwrap(), b"..");
        b.insert(33, b".", false).unwrap();
        assert_eq!(b.insert(2, &[b'.'; 33], true).unwrap(), [b'.'; 33]);
        assert!(b.finished());
    }

    #[test]
    fn compare_mixed_fragment_orders_with_a_byte_map() {
        let data: Vec<u8> = (0..97).collect();
        let mut rng = 43_u32;
        let mut choose = |max| {
            rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
            (rng >> 8) as usize % max
        };
        for _ in 0..256 {
            let mut b = Buffer::new(data.len());
            let mut seen = vec![false; data.len()];
            let mut delivered = 0;
            let mut highest = 0;
            for _ in 0..64 {
                let start = choose(data.len());
                let end = start.saturating_add(choose(16)).min(data.len());
                let result = b.insert(start as u64, &data[start..end], false);
                let mut expected = seen.clone();
                expected[start..end].fill(true);
                let high = highest.max(end);
                let gaps = expected[..high]
                    .split(|&v| v)
                    .filter(|gap| !gap.is_empty())
                    .count();
                if gaps > 16 {
                    assert_eq!(result, Err(Error::Gaps));
                } else {
                    seen = expected;
                    highest = high;
                    let prefix = seen.iter().take_while(|&&v| v).count();
                    assert_eq!(result.unwrap(), data[delivered..prefix]);
                    delivered = prefix;
                }
                assert_eq!(b.highest(), highest as u64);
            }
            assert_eq!(b.insert(0, &data, true).unwrap(), data[delivered..]);
            assert!(b.finished());
        }
    }
}
