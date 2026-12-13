//! Bounded wire parsing for the QUIC v1 server. No I/O or cryptography.
#![no_std]
#![forbid(unsafe_code)]
extern crate alloc;
use alloc::vec::Vec;
pub mod frames;
pub mod reassembly;
use Error::{Encoding, Truncated};
pub use frames::{Error, block, integer};

/// Append a minimal QUIC integer.
pub fn put(out: &mut Vec<u8>, n: u64) -> Result<(), Error> {
    match n {
        0..=63 => out.push(n as u8),
        64..=16383 => out.extend_from_slice(&(0x4000 | n as u16).to_be_bytes()),
        16384..=0x3fff_ffff => out.extend_from_slice(&(0x8000_0000 | n as u32).to_be_bytes()),
        0x4000_0000..=0x3fff_ffff_ffff_ffff => {
            out.extend_from_slice(&(0xc000_0000_0000_0000 | n).to_be_bytes())
        }
        _ => return Err(Encoding),
    }
    Ok(())
}
fn take<'a>(input: &mut &'a [u8], n: usize) -> Result<&'a [u8], Error> {
    let (a, b) = input.split_at_checked(n).ok_or(Truncated)?;
    *input = b;
    Ok(a)
}
fn cid<'a>(input: &mut &'a [u8]) -> Result<&'a [u8], Error> {
    let (&n, rest) = input.split_first().ok_or(Truncated)?;
    if n > 20 {
        return Err(Encoding);
    }
    *input = rest;
    take(input, n.into())
}

/// Independent packet number spaces. Early data is disabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// Version 1 Initial.
    Initial,
    /// Handshake secrets.
    Handshake,
    /// Short header.
    Application,
}

/// Unauthenticated views of one protected packet.
#[derive(Debug)]
pub struct Packet<'a> {
    /// Encryption level.
    pub level: Level,
    /// Destination connection ID.
    pub dst: &'a [u8],
    /// Source connection ID on long headers.
    pub src: &'a [u8],
    /// Initial token, empty otherwise.
    pub token: &'a [u8],
    /// Header excluding packet number.
    pub header: &'a [u8],
    /// Packet number, ciphertext and tag.
    pub protected: &'a [u8],
}

impl<'a> Packet<'a> {
    /// Consume one packet of a possibly coalesced datagram. The server
    /// uses 16-byte connection IDs. Short headers always consume the tail.
    pub fn parse(input: &mut &'a [u8]) -> Result<Self, Error> {
        let start = *input;
        let (&first, rest) = start.split_first().ok_or(Truncated)?;
        *input = rest;
        let level = match first & 0xf0 {
            0xc0 => Level::Initial,
            0xe0 => Level::Handshake,
            0x40..=0x70 => Level::Application,
            _ => return Err(Encoding),
        };
        let (dst, src, token, size) = if level == Level::Application {
            (take(input, 16)?, &[][..], &[][..], input.len())
        } else {
            if take(input, 4)? != 1u32.to_be_bytes() {
                return Err(Encoding);
            }
            let dst = cid(input)?;
            let src = cid(input)?;
            let token = if level == Level::Initial {
                block(input)?
            } else {
                &[]
            };
            let size = usize::try_from(integer(input)?).map_err(|_| Encoding)?;
            (dst, src, token, size)
        };
        if size < 20 {
            return Err(Encoding);
        }
        let header = start
            .get(..start.len().saturating_sub(input.len()))
            .ok_or(Truncated)?;
        Ok(Self {
            level,
            dst,
            src,
            token,
            header,
            protected: take(input, size)?,
        })
    }
}

/// RFC 9000 Appendix A.3 reconstruction, bounded by the 62-bit limit.
pub fn reconstruct(expected: u64, bytes: &[u8]) -> Result<u64, Error> {
    if !(1..=4).contains(&bytes.len()) || expected > 1 << 62 {
        return Err(Encoding);
    }
    let window = 1_u64 << (8 * bytes.len());
    let low = bytes.iter().fold(0_u64, |a, b| a << 8 | u64::from(*b));
    let n = (expected & !(window - 1)) | low;
    let n = if n + window / 2 <= expected && n + window < 1 << 62 {
        n + window
    } else if n > expected + window / 2 && n >= window {
        n - window
    } else {
        n
    };
    (n < 1 << 62).then_some(n).ok_or(Encoding)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn boundaries() {
        for n in [0, 63, 64, 16383, 16384, 0x3fff_ffff, 1 << 30, (1 << 62) - 1] {
            let mut out = Vec::new();
            put(&mut out, n).unwrap();
            for len in 0..out.len() {
                assert!(integer(&mut &out[..len]).is_err());
            }
            assert_eq!(integer(&mut out.as_slice()), Ok(n));
        }
        assert_eq!(reconstruct(0xa82f30eb, &[0x9b, 0x32]), Ok(0xa82f9b32));
        assert_eq!(reconstruct(256, &[255]), Ok(255));
        assert_eq!(reconstruct(255, &[0]), Ok(256));
    }
    #[test]
    fn coalescing_and_truncation() {
        let mut bytes = alloc::vec![0xe0, 0, 0, 0, 1, 0, 0, 20];
        bytes.extend([0; 20]);
        for n in 0..bytes.len() {
            assert!(Packet::parse(&mut &bytes[..n]).is_err());
        }
        bytes.push(0x43);
        bytes.extend([1; 36]);
        let mut input = bytes.as_slice();
        assert_eq!(Packet::parse(&mut input).unwrap().level, Level::Handshake);
        assert_eq!(Packet::parse(&mut input).unwrap().level, Level::Application);
        assert!(input.is_empty());
    }
}
