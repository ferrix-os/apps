//! Outgoing frames. The caller sequences writes and honors QUIC flow control.
use crate::{Error, Field, Section, Settings, validate, varint::write};
use alloc::vec::Vec;

/// Server control stream type followed by static-only QPACK settings.
/// Extended CONNECT and datagrams are intentionally unadvertised.
pub fn server_control() -> Vec<u8> {
    // SETTINGS(4), payload length 9. Table capacity and blocked streams
    // both zero. MAX_FIELD_SECTION_SIZE is 32768 in four QUIC bytes.
    alloc::vec![0, 4, 9, 1, 0, 7, 0, 6, 0x80, 0, 0x80, 0]
}

/// Append a GOAWAY naming the next client bidirectional stream.
/// The caller keeps successive identifiers non-increasing.
pub fn goaway(next: u64, out: &mut Vec<u8>) -> Result<(), Error> {
    if next & 3 != 0 || next > 0x3fff_ffff_ffff_ffff {
        return Err(Error::Id);
    }
    let mut payload = Vec::new();
    write(next, &mut payload)?;
    out.push(7);
    write(payload.len() as u64, out)?;
    out.extend_from_slice(&payload);
    Ok(())
}

/// Append a field section and its HEADERS frame after validation. On
/// refusal no partial frame reaches the caller.
pub fn headers(
    section: Section,
    fields: &[Field],
    peer: Settings,
    out: &mut Vec<u8>,
) -> Result<(), Error> {
    validate(section, fields)?;
    let wire = ferrgate_qpack::encode(fields.iter().map(Field::as_ref), peer.send_limit())?;
    out.push(1);
    write(wire.len() as u64, out)?;
    out.extend_from_slice(&wire);
    Ok(())
}

/// Append a DATA header for the next `length` bytes of a body. This lets
/// the transport send them from the original buffer.
pub fn data_header(length: u64, out: &mut Vec<u8>) -> Result<(), Error> {
    if length > 0x3fff_ffff_ffff_ffff {
        return Err(Error::Frame);
    }
    out.push(0);
    write(length, out)
}
