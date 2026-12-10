//! What goes upstream: ferrgate's own serialisation of a canonical request
//! head (`docs/PROTOCOLS.md` §2.6), never the client's bytes.
//!
//! The request line carries the method, the canonical path re-encoded the
//! one way ferrgate encodes, the query as it was checked, and `HTTP/1.1`;
//! then `Host`, the end-to-end fields that survived the filter, the fields
//! the caller adds (ferrgate's `Forwarded` and `X-Forwarded-*`), and the
//! framing ferrgate chose. Reading it back gives the same request:
//! [`crate::check::upstream_round_trip`] holds it to that.

use alloc::vec::Vec;

use crate::head::{Field, Form, Framing, RequestHead};
use crate::refusal::Refusal;
use crate::syntax::{is_field_byte, is_token};

/// Write `head` for an upstream, for `host`, with `extra` fields after its
/// own, framed by `framing`.
///
/// # Errors
///
/// [`Refusal::BadFieldName`] or [`Refusal::BadFieldValue`] for an extra
/// field that is not a field (so no caller can write a CR or LF into a
/// head), [`Refusal::Exhausted`] when memory is short.
pub fn write_head(
    head: &RequestHead,
    host: &str,
    extra: &[Field],
    framing: Framing,
    out: &mut Vec<u8>,
) -> Result<(), Refusal> {
    for field in extra {
        if !is_token(field.name.as_bytes()) {
            return Err(Refusal::BadFieldName);
        }
        if !field.value.iter().all(|&byte| is_field_byte(byte)) {
            return Err(Refusal::BadFieldValue);
        }
    }
    if !host.bytes().all(|byte| is_field_byte(byte) && byte != b' ') {
        return Err(Refusal::BadHost);
    }
    let mut writer = Writer { out };
    writer.put(head.method.as_str().as_bytes())?;
    writer.put(b" ")?;
    match (&head.form, &head.path) {
        (Form::Asterisk, _) | (_, None) => writer.put(b"*")?,
        (_, Some(path)) => writer.put(path.encode().as_bytes())?,
    }
    if let Some(query) = &head.query {
        writer.put(b"?")?;
        writer.put(query.as_bytes())?;
    }
    writer.put(b" HTTP/1.1\r\nhost: ")?;
    writer.put(host.as_bytes())?;
    writer.put(b"\r\n")?;
    for field in head.fields.iter().chain(extra) {
        writer.field(field.name.as_bytes(), &field.value)?;
    }
    match framing {
        Framing::None => {}
        Framing::Length(length) => {
            let mut digits = [0_u8; 20];
            writer.field(b"content-length", decimal(length, &mut digits))?;
        }
        Framing::Chunked => writer.field(b"transfer-encoding", b"chunked")?,
    }
    writer.put(b"\r\n")
}

/// `value` in decimal, in `digits`.
pub(crate) fn decimal(value: u64, digits: &mut [u8; 20]) -> &[u8] {
    let mut at = digits.len();
    let mut left = value;
    loop {
        at = at.saturating_sub(1);
        let digit = u8::try_from(left.checked_rem(10).unwrap_or(0)).unwrap_or(0);
        if let Some(slot) = digits.get_mut(at) {
            *slot = b'0'.saturating_add(digit);
        }
        left = left.checked_div(10).unwrap_or(0);
        if left == 0 || at == 0 {
            break;
        }
    }
    digits.get(at..).unwrap_or(&[])
}

/// A head being written, every allocation fallible.
struct Writer<'a> {
    out: &'a mut Vec<u8>,
}

impl Writer<'_> {
    /// Append `bytes`.
    fn put(&mut self, bytes: &[u8]) -> Result<(), Refusal> {
        self.out
            .try_reserve(bytes.len())
            .map_err(|_| Refusal::Exhausted)?;
        self.out.extend_from_slice(bytes);
        Ok(())
    }

    /// Append a field line.
    fn field(&mut self, name: &[u8], value: &[u8]) -> Result<(), Refusal> {
        self.put(name)?;
        self.put(b": ")?;
        self.put(value)?;
        self.put(b"\r\n")
    }
}
