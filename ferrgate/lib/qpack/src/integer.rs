//! RFC 9204 §4.1.1 uses HPACK's wire format with a larger integer range.
//! Nine base-128 continuation bytes suffice for every 62-bit value.

use crate::Error;

const MAX: u64 = 0x3fff_ffff_ffff_ffff;

#[derive(Clone, Copy)]
pub struct Integer {
    value: u64,
    shift: u32,
}

impl Integer {
    /// A prefix full of ones starts a continuation. A smaller value is final.
    pub fn start(first: u8, mask: u8) -> Result<u64, Self> {
        let value = u64::from(first & mask);
        if value == u64::from(mask) {
            Err(Self { value, shift: 0 })
        } else {
            Ok(value)
        }
    }

    pub fn push(&mut self, byte: u8) -> Result<Option<u64>, Error> {
        let part = u64::from(byte & 0x7f)
            .checked_shl(self.shift)
            .ok_or(Error::IntegerOverflow)?;
        self.value = self.value.saturating_add(part);
        if self.value > MAX {
            return Err(Error::IntegerOverflow);
        }
        if byte & 0x80 == 0 {
            return Ok(Some(self.value));
        }
        self.shift = self.shift.saturating_add(7);
        if self.shift >= 62 {
            return Err(Error::IntegerOverflow);
        }
        Ok(None)
    }
}
