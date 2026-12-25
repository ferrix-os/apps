//! Connection IDs, local limits and authenticated peer flow credit.
use super::Error;
use alloc::{collections::BTreeSet, vec::Vec};
use ferrgate_quic::{block, integer, put};

fn field(out: &mut Vec<u8>, id: u64, value: &[u8]) -> Result<(), Error> {
    put(out, id)?;
    put(out, value.len() as u64)?;
    out.extend_from_slice(value);
    Ok(())
}

pub(super) fn server(original: &[u8], retry: &[u8], local: &[u8]) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    field(&mut out, 0, original)?;
    field(&mut out, 15, local)?;
    field(&mut out, 16, retry)?;
    field(&mut out, 12, &[])?;
    // Eight request and three uni streams, each with a fixed 64 KiB window.
    for (id, n) in [
        (1, 30000),
        (3, 1472),
        (4, 11 * 65536),
        (6, 65536),
        (7, 65536),
        (8, 8),
        (9, 3),
        (14, 2),
    ] {
        let mut v = Vec::new();
        put(&mut v, n)?;
        field(&mut out, id, &v)?;
    }
    Ok(out)
}

#[derive(Debug)]
pub(super) struct Credit {
    pub total: u64,
    pub bidi: u64,
    pub uni: u64,
    pub sent: u64,
    /// The peer's acknowledgement delays: their unit, as a power of two of
    /// microseconds, and the longest, milliseconds.
    pub exponent: u32,
    pub longest_delay: u64,
}

impl Default for Credit {
    fn default() -> Self {
        Self {
            total: 0,
            bidi: 0,
            uni: 0,
            sent: 0,
            exponent: 3,
            longest_delay: 25,
        }
    }
}

impl Credit {
    pub fn parse(mut input: &[u8], peer: &[u8]) -> Result<Self, Error> {
        let mut seen = BTreeSet::new();
        let mut c = Self::default();
        let mut uni_count = 0;
        while !input.is_empty() {
            let id = integer(&mut input)?;
            let mut value = block(&mut input)?;
            if seen.len() >= 64 || !seen.insert(id) {
                return Err(Error::Parameter);
            }
            match id {
                0 | 2 | 13 | 16 => return Err(Error::Parameter),
                15 if value != peer => return Err(Error::Parameter),
                12 if !value.is_empty() => return Err(Error::Parameter),
                1 | 3..=11 | 14 | 32 => {
                    let n = integer(&mut value)?;
                    if !value.is_empty() {
                        return Err(Error::Parameter);
                    }
                    match id {
                        3 if n < 1200 => return Err(Error::Parameter),
                        4 => c.total = n,
                        5 => c.bidi = n,
                        7 => c.uni = n,
                        8 | 9 if n > 1 << 60 => return Err(Error::Parameter),
                        9 => uni_count = n,
                        10 if n > 20 => return Err(Error::Parameter),
                        10 => c.exponent = n as u32,
                        11 if n >= 1 << 14 => return Err(Error::Parameter),
                        11 => c.longest_delay = n,
                        14 if n < 2 => return Err(Error::Parameter),
                        _ => (),
                    }
                }
                _ => (),
            }
        }
        if !seen.contains(&15) || uni_count == 0 {
            return Err(Error::Parameter);
        }
        Ok(c)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn client_identity_and_credit() {
        let mut v = alloc::vec![15, 1, 7, 9, 1, 3, 5, 1, 24];
        assert_eq!(Credit::parse(&v, &[7]).unwrap().bidi, 24);
        assert!(Credit::parse(&v, &[8]).is_err());
        for extra in [&[15, 1, 7][..], &[0, 0], &[3, 1, 12], &[11, 0], &[12, 1, 0]] {
            let len = v.len();
            v.extend_from_slice(extra);
            assert!(Credit::parse(&v, &[7]).is_err());
            v.truncate(len);
        }
    }
}
