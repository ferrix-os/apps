//! HPACK's integers (RFC 7541 §5.1): an N-bit prefix and, when the value
//! does not fit it, continuation bytes of 7 bits each, least significant
//! first. ferrgate reads at most 5 continuation bytes and values that fit
//! 32 bits (§5.1 asks for limits "in value or octet length"); more is an
//! error, so no peer can make the decoder count without end.

use alloc::vec::Vec;

use crate::error::Error;

/// The most continuation bytes read: 5 hold 35 bits, past 32 already.
pub(crate) const MAX_CONTINUATION: u8 = 5;

/// The largest value an N-bit prefix holds: 2^N - 1. `prefix` is 1 to 8.
const fn prefix_max(prefix: u8) -> u8 {
    u8::MAX >> 8u8.saturating_sub(prefix)
}

/// Writes `value` with `flags` in the bits above an N-bit prefix.
pub(crate) fn encode(out: &mut Vec<u8>, flags: u8, prefix: u8, value: u64) {
    let max = prefix_max(prefix);
    let Some(rest) = value.checked_sub(u64::from(max)) else {
        // Below 2^N - 1: the prefix holds it; `as` keeps its low bits, all
        // of it.
        out.push(flags | value as u8);
        return;
    };
    out.push(flags | max);
    let mut rest = rest;
    while rest >= 128 {
        out.push((rest & 0x7f) as u8 | 0x80);
        rest >>= 7;
    }
    out.push(rest as u8);
}

/// An integer being read: what its prefix and continuation bytes so far
/// make.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Integer {
    value: u32,
    shift: u32,
    count: u8,
}

/// What an integer's first byte gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Start {
    /// The whole value: it fitted the prefix.
    Done(u32),
    /// The prefix was full: continuation bytes follow.
    More(Integer),
}

impl Integer {
    /// Reads the N-bit prefix of `byte`.
    pub(crate) fn start(byte: u8, prefix: u8) -> Start {
        let max = prefix_max(prefix);
        let value = byte & max;
        if value < max {
            Start::Done(u32::from(value))
        } else {
            Start::More(Integer {
                value: u32::from(max),
                shift: 0,
                count: 0,
            })
        }
    }

    /// Takes one continuation byte: the value when it was the last.
    pub(crate) fn push(&mut self, byte: u8) -> Result<Option<u32>, Error> {
        if self.count >= MAX_CONTINUATION {
            return Err(Error::IntegerTooLong);
        }
        self.count = self.count.saturating_add(1);
        // The shift is at most 28 here, so 7 bits shifted fit 64.
        let add = u64::from(byte & 0x7f)
            .checked_shl(self.shift)
            .ok_or(Error::IntegerOverflow)?;
        let sum = u64::from(self.value).saturating_add(add);
        self.value = u32::try_from(sum).map_err(|_| Error::IntegerOverflow)?;
        self.shift = self.shift.saturating_add(7);
        if byte & 0x80 == 0 {
            Ok(Some(self.value))
        } else {
            Ok(None)
        }
    }
}

/// An integer's first byte and continuation bytes, read whole: the value and
/// the bytes it took, or `None` if `input` ends first.
#[cfg(test)]
pub(crate) fn decode(input: &[u8], prefix: u8) -> Result<Option<(u32, usize)>, Error> {
    let Some((&first, rest)) = input.split_first() else {
        return Ok(None);
    };
    let mut integer = match Integer::start(first, prefix) {
        Start::Done(value) => return Ok(Some((value, 1))),
        Start::More(integer) => integer,
    };
    for (at, &byte) in rest.iter().enumerate() {
        if let Some(value) = integer.push(byte)? {
            return Ok(Some((value, at.saturating_add(2))));
        }
    }
    Ok(None)
}
