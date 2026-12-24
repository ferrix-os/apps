//! The replies the services send: a head, then a body framed by its length or
//! in chunks. Anything else is refused.

use alloc::vec::Vec;
use zeroize::Zeroizing;

use crate::{Error, Result, what};

/// The longest reply taken.
pub const LONGEST: usize = 65_536;

/// The body of the reply in `data`, `None` until it is whole.
///
/// # Errors
///
/// [`Error::Status`] for a reply that is not 200, or one that does not parse.
pub fn body(data: &[u8]) -> Result<Option<Zeroizing<Vec<u8>>>> {
    let Some((head, body)) = split(data, b"\r\n\r\n") else {
        return Ok(None);
    };
    let mut lines = core::str::from_utf8(head)
        .map_err(what("a reply's head is not text"))?
        .split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split_ascii_whitespace().nth(1))
        .and_then(|status| status.parse::<u16>().ok())
        .ok_or(Error::What("a reply with no status"))?;
    if status != 200 {
        return Err(Error::Status(status));
    }
    let mut length = None;
    let mut chunked = false;
    for line in lines {
        let (name, value) = line
            .split_once(':')
            .ok_or(Error::What("a reply's header line"))?;
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            if length.is_some() || chunked {
                return Err(Error::What("a reply framed twice"));
            }
            length = Some(value.parse().map_err(what("a reply's length"))?);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            if chunked || length.is_some() || !value.eq_ignore_ascii_case("chunked") {
                return Err(Error::What("a reply framed twice"));
            }
            chunked = true;
        }
    }
    match length {
        Some(length) if length > LONGEST || body.len() > length => {
            Err(Error::What("a reply longer than it says"))
        }
        Some(length) => Ok((body.len() == length).then(|| Zeroizing::new(body.to_vec()))),
        None if chunked => unchunk(body),
        None => Err(Error::What("a reply with no length")),
    }
}

/// Whether the whole reply in `data` lets its connection live on.
pub fn persists(data: &[u8]) -> bool {
    let Some((head, _)) = split(data, b"\r\n\r\n") else {
        return false;
    };
    let Ok(head) = core::str::from_utf8(head) else {
        return false;
    };
    let closes = |line: &str| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.eq_ignore_ascii_case("connection")
                && value
                    .split(',')
                    .any(|word| word.trim().eq_ignore_ascii_case("close"))
        })
    };
    head.starts_with("HTTP/1.1 ") && !head.split("\r\n").skip(1).any(closes)
}

fn unchunk(mut rest: &[u8]) -> Result<Option<Zeroizing<Vec<u8>>>> {
    let mut out = Zeroizing::new(Vec::new());
    loop {
        let Some((size, after)) = split(rest, b"\r\n") else {
            return Ok(None);
        };
        let size = core::str::from_utf8(size)
            .ok()
            .and_then(|size| usize::from_str_radix(size, 16).ok())
            .filter(|size| *size <= LONGEST)
            .ok_or(Error::What("a chunk's size"))?;
        let Some((chunk, after)) = after.split_at_checked(size) else {
            return Ok(None);
        };
        let Some((end, after)) = after.split_at_checked(2) else {
            return Ok(None);
        };
        if end != b"\r\n" || (size == 0 && !after.is_empty()) {
            return Err(Error::What("a chunk's end"));
        }
        if size == 0 {
            return Ok(Some(out));
        }
        out.extend_from_slice(chunk);
        rest = after;
    }
}

fn split<'a>(data: &'a [u8], at: &[u8]) -> Option<(&'a [u8], &'a [u8])> {
    let place = data.windows(at.len()).position(|window| window == at)?;
    Some((data.get(..place)?, data.get(place + at.len()..)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &[u8]) -> Result<Option<Vec<u8>>> {
        body(text).map(|whole| whole.map(|bytes| bytes.to_vec()))
    }

    #[test]
    fn both_framings_read_and_wait_for_their_end() {
        for whole in [
            &b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello"[..],
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhe\r\n3\r\nllo\r\n0\r\n\r\n",
        ] {
            assert_eq!(read(whole), Ok(Some(b"hello".to_vec())));
            for cut in 0..whole.len() {
                assert_eq!(read(&whole[..cut]), Ok(None), "{cut}");
            }
            assert!(persists(whole));
        }
    }

    #[test]
    fn a_status_is_said_and_odd_framing_refused() {
        assert_eq!(
            read(b"HTTP/1.1 401 No\r\nContent-Length: 0\r\n\r\n"),
            Err(Error::Status(401))
        );
        for odd in [
            &b"HTTP/1.1 200 OK\r\n\r\nhello"[..],
            b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nhello",
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 5\r\n\r\nhello",
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nTransfer-Encoding: chunked\r\n\r\nhello",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\nx",
        ] {
            assert!(read(odd).is_err());
        }
        assert!(!persists(
            b"HTTP/1.1 200 OK\r\nConnection: Close\r\nContent-Length: 0\r\n\r\n"
        ));
    }
}
