//! Instructions after the unidirectional stream type (RFC 9204 §4.2–4.4).

use crate::{Error, integer::Integer};

/// A zero maximum capacity prohibits **all** instructions from the peer's
/// encoder, even Set Dynamic Table Capacity with a zero argument (§3.2.3).
pub fn encoder_stream(fragment: &[u8]) -> Result<(), Error> {
    if fragment.is_empty() {
        Ok(())
    } else {
        Err(Error::EncoderStream)
    }
}

/// With no inserts there is nothing to acknowledge or increment. A decoder
/// can still cancel a stream (§2.2.2.2). Consume its entire ID before reading
/// the next instruction. There are no references to release.
#[derive(Default)]
pub struct DecoderStream {
    id: Option<Integer>,
    failed: bool,
}

impl DecoderStream {
    /// Accept a fragment of the peer's decoder stream. No FIN is legal here.
    pub fn feed(&mut self, fragment: &[u8]) -> Result<(), Error> {
        if self.failed {
            return Err(Error::DecoderStream);
        }
        for &byte in fragment {
            if let Some(integer) = &mut self.id {
                match integer.push(byte) {
                    Ok(Some(_)) => self.id = None,
                    Ok(None) => (),
                    Err(_) => {
                        self.failed = true;
                        return Err(Error::DecoderStream);
                    }
                }
            } else if byte & 0xc0 == 0x40 {
                self.id = Integer::start(byte, 0x3f).err();
            } else {
                self.failed = true;
                return Err(Error::DecoderStream);
            }
        }
        Ok(())
    }
}
