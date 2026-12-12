//! HTTP/3 settings (RFC 9114 §7.2.4). Peer settings never increase our limits.

use crate::{Error, varint::Varint};
use alloc::vec::Vec;

/// The peer's advertised limits and capabilities. A zero-capacity encoder
/// does not use any advertised dynamic table capacity.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    /// SETTINGS_MAX_FIELD_SECTION_SIZE. Absent means the peer sets no limit.
    pub max_field_section_size: Option<u64>,
    /// SETTINGS_QPACK_MAX_TABLE_CAPACITY.
    pub qpack_capacity: u64,
    /// SETTINGS_QPACK_BLOCKED_STREAMS.
    pub blocked_streams: u64,
    /// SETTINGS_ENABLE_CONNECT_PROTOCOL (RFC 9220).
    pub extended_connect: bool,
    /// SETTINGS_H3_DATAGRAM (RFC 9297). The transport must also permit it.
    pub datagram: bool,
}

impl Settings {
    /// Cap a field section for transmission before QPACK encoding.
    #[must_use]
    pub fn send_limit(self) -> usize {
        self.max_field_section_size
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(usize::MAX)
            .min(ferrgate_qpack::MAX_FIELD_SECTION_SIZE)
    }
}

/// All identifiers, including unknown extensions, count towards the budget.
const MAX_SETTINGS: usize = 64;
pub(crate) const MAX_BYTES: u64 = 1024;

#[derive(Default)]
pub(crate) struct Parser {
    integer: Varint,
    id: Option<u64>,
    seen: Vec<u64>,
    settings: Settings,
}

impl Parser {
    pub fn feed(&mut self, bytes: &[u8]) -> Result<(), Error> {
        for &byte in bytes {
            let Some(number) = self.integer.push(byte) else {
                continue;
            };
            if let Some(id) = self.id.take() {
                self.set(id, number)?;
            } else {
                if self.seen.contains(&number) {
                    return Err(Error::Settings);
                }
                if self.seen.len() >= MAX_SETTINGS {
                    return Err(Error::ExcessiveLoad);
                }
                self.seen.push(number);
                self.id = Some(number);
            }
        }
        Ok(())
    }

    fn set(&mut self, id: u64, value: u64) -> Result<(), Error> {
        match id {
            0x01 => self.settings.qpack_capacity = value,
            0x02..=0x05 => return Err(Error::Settings),
            0x06 => self.settings.max_field_section_size = Some(value),
            0x07 => self.settings.blocked_streams = value,
            0x08 | 0x33 if value > 1 => return Err(Error::Settings),
            0x08 => self.settings.extended_connect = value == 1,
            0x33 => self.settings.datagram = value == 1,
            _ => (),
        }
        Ok(())
    }

    pub fn finish(self) -> Result<Settings, Error> {
        if self.integer.pending() || self.id.is_some() {
            Err(Error::Frame)
        } else {
            Ok(self.settings)
        }
    }
}
