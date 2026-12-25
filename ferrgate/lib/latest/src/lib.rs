//! How a running unit gets a newer certificate chain or site than its image
//! has (`docs/CONFIG.md` §7): it asks the unit that watches for them, now and
//! then, on a link the two have. Who has none simply never answers.
//!
//! Everything has a version that only grows, so a unit that was restarted and
//! knows less than who asks it can never take anybody back.
//!
//! ```text
//! ask     0x51, what (u8), the version had (u64), offset (u32)
//! answer  0x51, what (u8), its version (u64), its length (u32), offset (u32),
//!         then up to PIECE bytes of it; the version asked with, and nothing
//!         after it, when there is none newer
//! ```
//!
//! No other protocol on these links begins with that byte.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![deny(clippy::arithmetic_side_effects)]

extern crate alloc;

use alloc::vec::Vec;

/// Every message's first byte.
pub const MARK: u8 = 0x51;
/// The most bytes in one answer.
pub const PIECE: usize = 60_000;
/// The longest answer.
pub const LONGEST: usize = PIECE + 18;

/// What there may be a newer one of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum What {
    /// The certificate chain, PEM.
    Chain,
    /// The site's bundle.
    Site,
}

impl What {
    /// The largest one taken: a unit's heap gives no more in one piece than a
    /// mebibyte.
    #[must_use]
    pub const fn most(self) -> usize {
        match self {
            What::Chain => 65_536,
            What::Site => 1_000_000,
        }
    }

    const fn code(self) -> u8 {
        match self {
            What::Chain => 1,
            What::Site => 2,
        }
    }

    const fn of(code: u8) -> Option<What> {
        match code {
            1 => Some(What::Chain),
            2 => Some(What::Site),
            _ => None,
        }
    }
}

/// A question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ask {
    /// For what.
    pub what: What,
    /// The version the asker has.
    pub have: u64,
    /// Where the piece wanted begins.
    pub offset: u32,
}

impl Ask {
    /// Its bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(14);
        out.extend_from_slice(&[MARK, self.what.code()]);
        out.extend_from_slice(&self.have.to_le_bytes());
        out.extend_from_slice(&self.offset.to_le_bytes());
        out
    }

    /// Read one; none in anything else.
    #[must_use]
    pub fn decode(bytes: &[u8]) -> Option<Ask> {
        let (&[mark, what], rest) = bytes.split_first_chunk::<2>()?;
        let (have, offset) = rest.split_first_chunk::<8>()?;
        (mark == MARK).then_some(Ask {
            what: What::of(what)?,
            have: u64::from_le_bytes(*have),
            offset: u32::from_le_bytes(offset.try_into().ok()?),
        })
    }

    /// The answer, by who has `held`: a version and the bytes.
    #[must_use]
    pub fn answer(&self, held: Option<(u64, &[u8])>) -> Vec<u8> {
        let (version, whole) = held
            .filter(|(version, _)| *version > self.have)
            .unwrap_or((self.have, &[]));
        let from = usize::try_from(self.offset)
            .unwrap_or(usize::MAX)
            .min(whole.len());
        let (_, piece) = whole.split_at(from);
        let piece = piece.get(..PIECE).unwrap_or(piece);
        let mut out = Vec::with_capacity(piece.len().saturating_add(18));
        out.extend_from_slice(&[MARK, self.what.code()]);
        out.extend_from_slice(&version.to_le_bytes());
        out.extend_from_slice(&u32::try_from(whole.len()).unwrap_or(0).to_le_bytes());
        out.extend_from_slice(&self.offset.to_le_bytes());
        out.extend_from_slice(piece);
        out
    }
}

/// One thing being fetched, piece by piece.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetch {
    what: What,
    have: u64,
    version: u64,
    got: Vec<u8>,
}

/// What an answer meant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Got {
    /// Not an answer to this: wait on.
    Other,
    /// Nothing newer, or nothing sensible.
    Nothing,
    /// Ask on, with [`Fetch::ask`].
    More,
    /// The whole, and its version.
    Whole(u64, Vec<u8>),
}

impl Fetch {
    /// Begin asking for a newer `what` than the version `have`.
    #[must_use]
    pub const fn new(what: What, have: u64) -> Fetch {
        Fetch {
            what,
            have,
            version: 0,
            got: Vec::new(),
        }
    }

    /// The next question.
    #[must_use]
    pub fn ask(&self) -> Ask {
        Ask {
            what: self.what,
            have: self.have,
            offset: u32::try_from(self.got.len()).unwrap_or(u32::MAX),
        }
    }

    /// Take an answer.
    pub fn take(&mut self, bytes: &[u8]) -> Got {
        self.read(bytes).unwrap_or(Got::Other)
    }

    fn read(&mut self, bytes: &[u8]) -> Option<Got> {
        let (&[mark, what], rest) = bytes.split_first_chunk::<2>()?;
        let (version, rest) = rest.split_first_chunk::<8>()?;
        let (length, rest) = rest.split_first_chunk::<4>()?;
        let (offset, piece) = rest.split_first_chunk::<4>()?;
        // A piece asked for earlier and come late is passed over.
        if mark != MARK
            || what != self.what.code()
            || u32::from_le_bytes(*offset) != self.ask().offset
        {
            return None;
        }
        let version = u64::from_le_bytes(*version);
        let length = usize::try_from(u32::from_le_bytes(*length)).ok()?;
        let changed = !self.got.is_empty() && version != self.version;
        let after = self.got.len().saturating_add(piece.len());
        if version <= self.have
            || changed
            || piece.is_empty()
            || length > self.what.most()
            || after > length
            || self
                .got
                .try_reserve_exact(length.saturating_sub(self.got.len()))
                .is_err()
        {
            return Some(Got::Nothing);
        }
        self.version = version;
        self.got.extend_from_slice(piece);
        Some(if after == length {
            Got::Whole(version, core::mem::take(&mut self.got))
        } else {
            Got::More
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fetch(what: What, have: u64, mut held: impl FnMut(usize) -> Option<(u64, Vec<u8>)>) -> Got {
        let mut fetch = Fetch::new(what, have);
        for turn in 0..1000 {
            let ask = Ask::decode(&fetch.ask().encode()).unwrap();
            let held = held(turn);
            let answer = ask.answer(held.as_ref().map(|(version, bytes)| (*version, &bytes[..])));
            assert!(answer.len() <= LONGEST);
            match fetch.take(&answer) {
                Got::More => {}
                other => return other,
            }
        }
        panic!("no end");
    }

    #[test]
    fn a_newer_one_comes_whole_and_an_older_or_none_does_not() {
        for length in [1, PIECE, PIECE + 1, 3 * PIECE + 5] {
            let bytes: Vec<u8> = (0..length).map(|at| (at % 251) as u8).collect();
            let got = fetch(What::Site, 4, |_| Some((5, bytes.clone())));
            assert_eq!(got, Got::Whole(5, bytes));
        }
        assert_eq!(fetch(What::Site, 5, |_| Some((5, vec![1]))), Got::Nothing);
        assert_eq!(fetch(What::Site, 6, |_| Some((5, vec![1]))), Got::Nothing);
        assert_eq!(fetch(What::Chain, 0, |_| None), Got::Nothing);
        let long = vec![0; What::Chain.most() + 1];
        assert_eq!(
            fetch(What::Chain, 0, |_| Some((1, long.clone()))),
            Got::Nothing
        );
    }

    #[test]
    fn one_that_changes_on_the_way_is_not_mixed() {
        let long = vec![7; 2 * PIECE];
        let got = fetch(What::Site, 0, |turn| Some((1 + turn as u64, long.clone())));
        assert_eq!(got, Got::Nothing);
    }

    #[test]
    fn other_messages_are_passed_over() {
        let mut waiting = Fetch::new(What::Chain, 0);
        let ask = waiting.ask();
        let late = Ask { offset: 9, ..ask }.answer(Some((3, &[1; 20])));
        let site = Ask {
            what: What::Site,
            ..ask
        }
        .answer(Some((3, &[1; 20])));
        for other in [&late[..], &site, b"", b"\x01\x00\x02\x00ab", &ask.encode()] {
            assert_eq!(waiting.take(other), Got::Other);
        }
        assert!(matches!(
            waiting.take(&ask.answer(Some((3, &[1])))),
            Got::Whole(3, _)
        ));
        assert_eq!(Ask::decode(b"\x51\x03\0\0\0\0\0\0\0\0\0\0\0\0"), None);
        assert_eq!(Ask::decode(&ask.encode()[..13]), None);
    }
}
