//! The chunked transfer coding (RFC 9112 §7.1), decoded strictly
//! (`docs/PROTOCOLS.md` §2.2): a size of 1 to 16 hex digits with no sign, no
//! `0x` and no whitespace; extensions parsed by their grammar, at most the
//! limit's bytes a chunk, and dropped; CRLF after every line and every
//! chunk's data; trailers parsed as field lines within their limits and
//! dropped; the total within the body's limit.
//!
//! The decoder reads one byte at a time outside a chunk's data and passes
//! the data through as it comes, so how the input is cut cannot change what
//! it decides.

use crate::limits::Limits;
use crate::refusal::Refusal;
use crate::syntax::{hex_value, is_field_byte, is_ows, is_tchar};

/// The most hex digits of a chunk size.
const SIZE_DIGITS: u8 = 16;

/// Where in the grammar the decoder is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Reading the size's digits.
    Size,
    /// Reading an extension.
    Extension(Extension),
    /// After the size line's CR.
    SizeLf,
    /// In a chunk's data, this many bytes still to come.
    Data(u64),
    /// After the data: its CR.
    DataCr,
    /// After the data's CR.
    DataLf,
    /// At the start of a trailer line, or the empty line that ends them.
    TrailerStart,
    /// In a trailer's name.
    TrailerName,
    /// In a trailer's value.
    TrailerValue,
    /// After a trailer line's CR.
    TrailerLf,
    /// After the last line's CR.
    FinalLf,
    /// The body is over.
    Done,
}

/// Where in an extension (`;name`, `;name=token`, `;name="quoted"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Extension {
    /// After `;`.
    NameStart,
    /// In the name.
    Name,
    /// After `=`.
    ValueStart,
    /// In a token value.
    Token,
    /// In a quoted value.
    Quoted,
    /// After `\` in a quoted value.
    Escape,
    /// After a quoted value's closing quote.
    AfterQuoted,
}

/// What the decoder says of the input it was given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chunk {
    /// Everything given was read; more is needed.
    NeedMore,
    /// Body data: `length` bytes of the input from `start`.
    Data {
        /// Where the data begins in the input.
        start: usize,
        /// How many bytes.
        length: usize,
    },
    /// The body ended, trailers and all.
    End,
    /// The body breaks a rule.
    Refused(Refusal),
}

/// A chunked body being decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunked {
    state: State,
    /// The current chunk's size so far.
    size: u64,
    /// Its digits so far.
    digits: u8,
    /// Its extensions' bytes so far.
    extension: usize,
    /// The body's bytes so far, counted at each size.
    total: u64,
    /// Trailer fields so far.
    trailers: usize,
    /// Trailer bytes so far.
    trailer_bytes: usize,
    body_max: u64,
    extension_max: usize,
    trailer_count_max: usize,
    trailer_section_max: usize,
}

impl Chunked {
    /// A decoder for a body under `limits`.
    #[must_use]
    pub const fn new(limits: &Limits) -> Chunked {
        Chunked {
            state: State::Size,
            size: 0,
            digits: 0,
            extension: 0,
            total: 0,
            trailers: 0,
            trailer_bytes: 0,
            body_max: limits.body,
            extension_max: limits.chunk_extension,
            trailer_count_max: limits.trailer_count,
            trailer_section_max: limits.trailer_section,
        }
    }

    /// Read from `input`: how many bytes were taken, and what they gave.
    /// [`Chunk::NeedMore`] takes all of it; [`Chunk::Data`] ends where its
    /// data ends.
    pub fn advance(&mut self, input: &[u8]) -> (usize, Chunk) {
        let mut at: usize = 0;
        loop {
            match self.state {
                State::Done => return (at, Chunk::End),
                State::Data(left) => {
                    let available = input.len().saturating_sub(at);
                    if available == 0 {
                        return (at, Chunk::NeedMore);
                    }
                    let length =
                        usize::try_from(left).map_or(available, |left| left.min(available));
                    let rest = left.saturating_sub(u64::try_from(length).unwrap_or(u64::MAX));
                    self.state = if rest == 0 {
                        State::DataCr
                    } else {
                        State::Data(rest)
                    };
                    return (at.saturating_add(length), Chunk::Data { start: at, length });
                }
                _ => {}
            }
            let Some(&byte) = input.get(at) else {
                return (at, Chunk::NeedMore);
            };
            at = at.saturating_add(1);
            if let Err(refusal) = self.step(byte) {
                return (at, Chunk::Refused(refusal));
            }
        }
    }

    /// Take one byte outside a chunk's data.
    fn step(&mut self, byte: u8) -> Result<(), Refusal> {
        self.state = match self.state {
            State::Size => self.size_byte(byte)?,
            State::Extension(extension) => self.extension_byte(extension, byte)?,
            State::SizeLf => match byte {
                b'\n' if self.size == 0 => State::TrailerStart,
                b'\n' => State::Data(self.size),
                _ => return Err(Refusal::BareCr),
            },
            State::DataCr => match byte {
                b'\r' => State::DataLf,
                b'\n' => return Err(Refusal::BareLf),
                _ => return Err(Refusal::BadChunkData),
            },
            State::DataLf => match byte {
                b'\n' => {
                    self.size = 0;
                    self.digits = 0;
                    self.extension = 0;
                    State::Size
                }
                _ => return Err(Refusal::BareCr),
            },
            State::TrailerStart => {
                self.count_trailer_byte()?;
                match byte {
                    b'\r' => State::FinalLf,
                    b'\n' => return Err(Refusal::BareLf),
                    byte if is_ows(byte) => return Err(Refusal::ObsFold),
                    byte if is_tchar(byte) => {
                        self.trailers = self.trailers.saturating_add(1);
                        if self.trailers > self.trailer_count_max {
                            return Err(Refusal::TrailerTooLarge);
                        }
                        State::TrailerName
                    }
                    _ => return Err(Refusal::BadTrailer),
                }
            }
            State::TrailerName => {
                self.count_trailer_byte()?;
                match byte {
                    b':' => State::TrailerValue,
                    byte if is_tchar(byte) => State::TrailerName,
                    _ => return Err(Refusal::BadTrailer),
                }
            }
            State::TrailerValue => {
                self.count_trailer_byte()?;
                match byte {
                    b'\r' => State::TrailerLf,
                    b'\n' => return Err(Refusal::BareLf),
                    byte if is_field_byte(byte) => State::TrailerValue,
                    _ => return Err(Refusal::BadTrailer),
                }
            }
            State::TrailerLf => {
                self.count_trailer_byte()?;
                match byte {
                    b'\n' => State::TrailerStart,
                    _ => return Err(Refusal::BareCr),
                }
            }
            State::FinalLf => {
                self.count_trailer_byte()?;
                match byte {
                    b'\n' => State::Done,
                    _ => return Err(Refusal::BareCr),
                }
            }
            State::Data(_) | State::Done => self.state,
        };
        Ok(())
    }

    /// A byte of the size: a hex digit, or what ends the digits.
    fn size_byte(&mut self, byte: u8) -> Result<State, Refusal> {
        if let Some(digit) = hex_value(byte) {
            if self.digits >= SIZE_DIGITS {
                return Err(Refusal::BadChunkSize);
            }
            self.digits = self.digits.saturating_add(1);
            self.size = self
                .size
                .checked_mul(16)
                .and_then(|size| size.checked_add(u64::from(digit)))
                .ok_or(Refusal::BadChunkSize)?;
            return Ok(State::Size);
        }
        if byte == b'\n' {
            return Err(Refusal::BareLf);
        }
        if self.digits == 0 || (byte != b';' && byte != b'\r') {
            return Err(Refusal::BadChunkSize);
        }
        self.total = self
            .total
            .checked_add(self.size)
            .filter(|&total| total <= self.body_max)
            .ok_or(Refusal::BodyTooLarge)?;
        if byte == b'\r' {
            return Ok(State::SizeLf);
        }
        self.count_extension_byte()?;
        Ok(State::Extension(Extension::NameStart))
    }

    /// A byte of an extension.
    fn extension_byte(&mut self, extension: Extension, byte: u8) -> Result<State, Refusal> {
        if byte == b'\n' {
            return Err(Refusal::BareLf);
        }
        let ends = matches!(
            extension,
            Extension::Name | Extension::Token | Extension::AfterQuoted
        );
        if byte == b'\r' && ends {
            return Ok(State::SizeLf);
        }
        self.count_extension_byte()?;
        let next = match (extension, byte) {
            (Extension::NameStart, byte) if is_tchar(byte) => Extension::Name,
            (Extension::Name, byte) if is_tchar(byte) => Extension::Name,
            (Extension::Name | Extension::Token | Extension::AfterQuoted, b';') => {
                Extension::NameStart
            }
            (Extension::Name, b'=') => Extension::ValueStart,
            (Extension::ValueStart, b'"') => Extension::Quoted,
            (Extension::ValueStart | Extension::Token, byte) if is_tchar(byte) => Extension::Token,
            (Extension::Quoted, b'"') => Extension::AfterQuoted,
            (Extension::Quoted, b'\\') => Extension::Escape,
            (Extension::Quoted, byte) if is_qdtext(byte) => Extension::Quoted,
            (Extension::Escape, byte) if is_field_byte(byte) => Extension::Quoted,
            _ => return Err(Refusal::BadChunkExtension),
        };
        Ok(State::Extension(next))
    }

    /// Count one byte of the current chunk's extensions.
    fn count_extension_byte(&mut self) -> Result<(), Refusal> {
        self.extension = self.extension.saturating_add(1);
        if self.extension > self.extension_max {
            return Err(Refusal::ChunkExtensionTooLong);
        }
        Ok(())
    }

    /// Count one byte of the trailer section.
    fn count_trailer_byte(&mut self) -> Result<(), Refusal> {
        self.trailer_bytes = self.trailer_bytes.saturating_add(1);
        if self.trailer_bytes > self.trailer_section_max {
            return Err(Refusal::TrailerTooLarge);
        }
        Ok(())
    }

    /// The body's bytes so far, as its sizes said.
    #[must_use]
    pub const fn total(&self) -> u64 {
        self.total
    }
}

/// Whether `byte` stands in a quoted string as itself (RFC 9110 §5.6.4):
/// a tab, a space, a visible byte but `"` and `\`, or `obs-text`.
const fn is_qdtext(byte: u8) -> bool {
    matches!(byte, b'\t' | b' ' | 0x21 | 0x23..=0x5B | 0x5D..=0x7E | 0x80..=0xFF)
}
