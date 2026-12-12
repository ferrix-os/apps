//! QUIC's 1, 2, 4 and 8 byte variable-length integers (RFC 9000 §16).

use crate::Error;
use alloc::vec::Vec;

#[derive(Default)]
pub(crate) struct Varint {
    left: u8,
    value: u64,
}

impl Varint {
    pub fn pending(&self) -> bool {
        self.left != 0
    }

    pub fn push(&mut self, byte: u8) -> Option<u64> {
        if self.left == 0 {
            self.left = (1_u8 << (byte >> 6)).saturating_sub(1);
            self.value = u64::from(byte & 0x3f);
        } else {
            self.left = self.left.saturating_sub(1);
            self.value = self.value << 8 | u64::from(byte);
        }
        (self.left == 0).then_some(self.value)
    }
}

pub(crate) fn write(value: u64, out: &mut Vec<u8>) -> Result<(), Error> {
    match value {
        0..=63 => out.push(value as u8),
        64..=16383 => out.extend_from_slice(&(value as u16 | 0x4000).to_be_bytes()),
        16384..=0x3fff_ffff => out.extend_from_slice(&(value as u32 | 0x8000_0000).to_be_bytes()),
        0x4000_0000..=0x3fff_ffff_ffff_ffff => {
            out.extend_from_slice(&(value | 0xc000_0000_0000_0000).to_be_bytes())
        }
        _ => return Err(Error::Frame),
    }
    Ok(())
}
