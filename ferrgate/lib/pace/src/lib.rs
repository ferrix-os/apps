//! How often one client may do something: a token bucket for each address.
//!
//! A bucket fills at a steady rate up to a burst, and each time costs one. An
//! IPv6 client is its /64, since the rest of the address is the client's to
//! choose. The table has a fixed room. When it is full a full bucket goes
//! first, which says the same as none; when there is none, whoever is new is
//! let through and counted against everybody new together, so that a crowd of
//! made-up addresses can neither push the greedy out nor keep others out.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::collections::BTreeMap;

/// A rate: so many a second, and at most so many at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rate {
    /// How many a second, in thousandths: 500 is one every two seconds.
    pub per_second: u32,
    /// How many at once after a pause.
    pub burst: u32,
}

/// One time, in the unit a bucket counts: a millionth.
const ONE: u64 = 1_000_000;

#[derive(Debug, Clone, Copy)]
struct Bucket {
    /// What is in it, millionths of a time.
    level: u64,
    /// When that was so, milliseconds.
    at: u64,
}

impl Bucket {
    /// Fill it up to `now`, then take one if there is one.
    fn take(&mut self, rate: Rate, now: u64) -> bool {
        self.fill(rate, now);
        let Some(left) = self.level.checked_sub(ONE) else {
            return false;
        };
        self.level = left;
        true
    }

    fn fill(&mut self, rate: Rate, now: u64) {
        // Thousandths a second are millionths a millisecond.
        let earned = now
            .saturating_sub(self.at)
            .saturating_mul(u64::from(rate.per_second));
        self.level = self.level.saturating_add(earned).min(full(rate));
        self.at = now;
    }
}

fn full(rate: Rate) -> u64 {
    u64::from(rate.burst).saturating_mul(ONE)
}

/// The buckets of every client seen lately.
#[derive(Debug)]
pub struct Pace {
    rate: Rate,
    room: usize,
    clients: BTreeMap<[u8; 16], Bucket>,
    /// Everybody there was no room for.
    crowd: Bucket,
    /// How often one was refused.
    refused: u64,
}

impl Pace {
    /// Buckets for up to `room` clients.
    #[must_use]
    pub const fn new(rate: Rate, room: usize) -> Pace {
        Pace {
            rate,
            room,
            clients: BTreeMap::new(),
            crowd: Bucket {
                level: u64::MAX,
                at: 0,
            },
            refused: 0,
        }
    }

    /// Whether the client at `address` (IPv4 in the first four bytes) may once
    /// more at `now`, milliseconds.
    pub fn allows(&mut self, address: [u8; 16], v6: bool, now: u64) -> bool {
        let rate = self.rate;
        let mut key = address;
        // The rest is the client's own, or not an address at all.
        let keep = if v6 { 8 } else { 4 };
        key.iter_mut().skip(keep).for_each(|byte| *byte = 0);
        if let Some(last) = key.last_mut() {
            *last = u8::from(v6);
        }
        if !self.clients.contains_key(&key) && self.clients.len() >= self.room {
            self.clients.retain(|_, bucket| {
                bucket.fill(rate, now);
                bucket.level < full(rate)
            });
        }
        let new = Bucket {
            level: full(rate),
            at: now,
        };
        let allowed = if self.clients.len() < self.room || self.clients.contains_key(&key) {
            self.clients.entry(key).or_insert(new).take(rate, now)
        } else {
            // A fifth of the room at once and a second, for all of them.
            let many = u32::try_from(self.room / 5).unwrap_or(u32::MAX).max(1);
            self.crowd.take(
                Rate {
                    per_second: many.saturating_mul(1_000),
                    burst: many,
                },
                now,
            )
        };
        self.refused = self.refused.saturating_add(u64::from(!allowed));
        allowed
    }

    /// How often one was refused.
    #[must_use]
    pub const fn refused(&self) -> u64 {
        self.refused
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: Rate = Rate {
        per_second: 2_000,
        burst: 5,
    };

    fn v4(last: u16) -> [u8; 16] {
        let mut address = [0; 16];
        address[2..4].copy_from_slice(&last.to_be_bytes());
        address
    }

    #[test]
    fn a_burst_then_the_rate_and_a_pause_earns_a_burst_again() {
        let mut pace = Pace::new(RATE, 10);
        let mut at = |now| (0..20).filter(|_| pace.allows(v4(1), false, now)).count();
        assert_eq!(at(1_000), 5);
        assert_eq!(at(1_499), 0);
        assert_eq!(at(1_500), 1);
        assert_eq!(at(2_500), 2);
        assert_eq!(at(60_000), 5);
    }

    #[test]
    fn a_steady_client_at_the_rate_is_never_refused() {
        let mut pace = Pace::new(RATE, 10);
        assert!((0..10_000).all(|n| pace.allows(v4(1), false, n * 500)));
        assert_eq!(pace.refused(), 0);
    }

    #[test]
    fn clients_do_not_share_and_a_network_does() {
        let mut pace = Pace::new(RATE, 10);
        assert_eq!((0..9).filter(|_| pace.allows(v4(1), false, 0)).count(), 5);
        assert!(pace.allows(v4(2), false, 0));
        let host = |last| {
            let mut address = [0x20; 16];
            address[15] = last;
            address
        };
        assert_eq!((0..9).filter(|n| pace.allows(host(*n), true, 0)).count(), 5);
        // The four bytes an IPv6 address begins with are not an IPv4 one.
        assert!(pace.allows([0x20; 16], false, 0));
    }

    #[test]
    fn a_crowd_takes_a_fixed_room_and_frees_nobody() {
        let mut pace = Pace::new(RATE, 50);
        while pace.allows(v4(0), false, 0) {}
        let through = (1..10_000)
            .filter(|n| pace.allows(v4(*n), false, 0))
            .count();
        assert_eq!(pace.clients.len(), 50);
        // The room, then a fifth of it from the common bucket.
        assert_eq!(through, 49 + 10);
        assert!(
            !pace.allows(v4(0), false, 1),
            "the greedy one is still known"
        );
        // They fill up again, and make room.
        assert!(pace.allows(v4(20_000), false, 10_000));
        assert_eq!(pace.clients.len(), 1);
    }
}
