//! The upstream request (`docs/PROTOCOLS.md` §2.6, `docs/ROUTING.md` §5.1):
//! written by ferrgate from the canonical request head through
//! `ferrgate-http1`'s upstream form, with ferrgate's forwarding fields
//! ([`crate::forward`]) and a body ferrgate frames.
//!
//! The body arrives decoded from `fg-http`'s parser, whatever framing the
//! client used. A body of known length goes up with `Content-Length` and its
//! bytes as they are; any other goes up `chunked`, each piece a chunk of
//! ferrgate's writing and the last chunk ferrgate's too. So no byte of the
//! client's framing reaches the upstream: a smuggled chunk boundary or a
//! second `Content-Length` has nowhere to go.

use alloc::vec::Vec;

use ferrgate_http1::{Framing, Refusal, RequestHead};

use crate::forward::{self, Client};

/// Where the request goes, as the plan says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upstream {
    /// The upstream's `Host` when the route does not pass the client's
    /// (`pass_host = false`): its own name.
    pub host: alloc::string::String,
    /// Whether the client's `Host` goes up (`pass_host`, by default true).
    pub pass_host: bool,
}

/// Write the upstream request head for `head` from `client` to `out`: how
/// its body is framed going up.
///
/// # Errors
///
/// [`Refusal::BadHost`] for a host that is not one, [`Refusal::Exhausted`]
/// when memory is short.
pub fn write_head(
    head: &RequestHead,
    upstream: &Upstream,
    client: &Client,
    out: &mut Vec<u8>,
) -> Result<Framing, Refusal> {
    let fields = forward::upstream_fields(&head.fields, client)?;
    let framing = head.framing;
    let host = if upstream.pass_host {
        alloc::format!("{}", head.authority)
    } else {
        upstream.host.clone()
    };
    // The head's own fields are not written again: `ferrgate-http1`'s writer
    // takes them from `head`, so the head goes up with no fields of its own
    // and the filtered, forwarded set as the extras.
    let mut bare = head.clone();
    bare.fields = Vec::new();
    ferrgate_http1::upstream::write_head(&bare, &host, &fields, framing, out)?;
    Ok(framing)
}

/// A request body going up, re-framed by ferrgate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BodyWriter {
    /// How the head said it is framed.
    framing: Framing,
    /// Bytes written so far.
    written: u64,
    /// Whether it is finished.
    done: bool,
}

/// A body's bytes did not match its framing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyError {
    /// More bytes than its `Content-Length`, or data after its end.
    TooLong,
    /// It ended short of its `Content-Length`.
    TooShort,
}

impl BodyWriter {
    /// A body framed as the head going up said.
    #[must_use]
    pub const fn new(framing: Framing) -> BodyWriter {
        BodyWriter {
            framing,
            written: 0,
            done: false,
        }
    }

    /// Append `data` to `out`, framed.
    ///
    /// # Errors
    ///
    /// [`BodyError::TooLong`] past a `Content-Length`, or after the end.
    pub fn data(&mut self, data: &[u8], out: &mut Vec<u8>) -> Result<(), BodyError> {
        if self.done {
            return Err(BodyError::TooLong);
        }
        let length = u64::try_from(data.len()).map_err(|_| BodyError::TooLong)?;
        let total = self.written.checked_add(length).ok_or(BodyError::TooLong)?;
        match self.framing {
            Framing::None => {
                if !data.is_empty() {
                    return Err(BodyError::TooLong);
                }
            }
            Framing::Length(limit) => {
                if total > limit {
                    return Err(BodyError::TooLong);
                }
                out.extend_from_slice(data);
            }
            Framing::Chunked => {
                if !data.is_empty() {
                    use core::fmt::Write as _;
                    let mut size = alloc::string::String::new();
                    let _ = write!(size, "{:x}\r\n", data.len());
                    out.extend_from_slice(size.as_bytes());
                    out.extend_from_slice(data);
                    out.extend_from_slice(b"\r\n");
                }
            }
        }
        self.written = total;
        Ok(())
    }

    /// The body's end: the last chunk for a chunked body.
    ///
    /// # Errors
    ///
    /// [`BodyError::TooShort`] for a body short of its `Content-Length`.
    pub fn end(&mut self, out: &mut Vec<u8>) -> Result<(), BodyError> {
        if self.done {
            return Ok(());
        }
        self.done = true;
        match self.framing {
            Framing::Length(limit) if self.written != limit => Err(BodyError::TooShort),
            Framing::Chunked => {
                out.extend_from_slice(b"0\r\n\r\n");
                Ok(())
            }
            _ => Ok(()),
        }
    }
}
