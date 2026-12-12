//! Incremental field sections (RFC 9204 §4.5). Literal bytes are consumed
//! once. A wire length never controls an allocation.

use alloc::vec::Vec;
use core::mem;
use ferrgate_hpack::{field::field_size, huffman};

use crate::{Error, Field, MAX_FIELD_SECTION_SIZE, integer::Integer, table::TABLE};

#[derive(Clone, Copy)]
enum Part {
    Name,
    Value,
}

#[derive(Clone, Copy)]
enum Target {
    Base,
    Indexed,
    NameIndex,
    Length(Part, bool),
}

#[derive(Clone, Copy)]
enum Stage {
    Required,
    Base,
    Field,
    ValueLength,
    Integer(Target, Integer),
    Literal {
        part: Part,
        left: usize,
        huffman: Option<u8>,
    },
    Failed(Error),
}

/// A single HEADERS payload. Discard it on error or reset.
pub struct Decoder {
    stage: Stage,
    remaining: usize,
    current: Field,
    fields: Vec<Field>,
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new(MAX_FIELD_SECTION_SIZE)
    }
}

impl Decoder {
    /// Apply a per-section limit at most [`MAX_FIELD_SECTION_SIZE`].
    #[must_use]
    pub fn new(max_size: usize) -> Self {
        Self {
            stage: Stage::Required,
            remaining: max_size.min(MAX_FIELD_SECTION_SIZE),
            current: Field::default(),
            fields: Vec::new(),
        }
    }

    /// Consume a fragment. A failed decoder keeps its original error.
    pub fn feed(&mut self, fragment: &[u8]) -> Result<(), Error> {
        if let Stage::Failed(error) = self.stage {
            return Err(error);
        }
        for &byte in fragment {
            if let Err(error) = self.byte(byte) {
                self.stage = Stage::Failed(error);
                return Err(error);
            }
        }
        Ok(())
    }

    /// End of the HEADERS payload. Unfinished integers or strings fail here.
    pub fn finish(self) -> Result<Vec<Field>, Error> {
        match self.stage {
            Stage::Field => Ok(self.fields),
            Stage::Failed(error) => Err(error),
            _ => Err(Error::Truncated),
        }
    }

    fn byte(&mut self, byte: u8) -> Result<(), Error> {
        match self.stage {
            Stage::Required => {
                // Capacity zero admits only Required Insert Count zero.
                if byte != 0 {
                    return Err(Error::DynamicReference);
                }
                self.stage = Stage::Base;
                Ok(())
            }
            Stage::Base => {
                // Any positive Delta Base is legal, even without references.
                if byte & 0x80 != 0 {
                    return Err(Error::NegativeBase);
                }
                self.begin(Target::Base, byte, 0x7f)
            }
            Stage::Field => self.representation(byte),
            Stage::ValueLength => {
                self.begin(Target::Length(Part::Value, byte & 0x80 != 0), byte, 0x7f)
            }
            Stage::Integer(target, mut integer) => match integer.push(byte)? {
                Some(value) => self.number(target, value),
                None => {
                    self.stage = Stage::Integer(target, integer);
                    Ok(())
                }
            },
            Stage::Literal {
                part,
                left,
                huffman,
            } => self.literal(byte, part, left, huffman),
            Stage::Failed(error) => Err(error),
        }
    }

    fn representation(&mut self, byte: u8) -> Result<(), Error> {
        self.charge(field_size(0, 0))?;
        match byte {
            0xc0..=0xff => self.begin(Target::Indexed, byte, 0x3f),
            0x50..=0x5f | 0x70..=0x7f => {
                self.current.never_indexed = byte & 0x20 != 0;
                self.begin(Target::NameIndex, byte, 0x0f)
            }
            0x20..=0x3f => {
                self.current.never_indexed = byte & 0x10 != 0;
                self.begin(Target::Length(Part::Name, byte & 0x08 != 0), byte, 0x07)
            }
            // Relative indices, post-base indices and both dynamic name forms.
            _ => Err(Error::DynamicReference),
        }
    }

    fn begin(&mut self, target: Target, byte: u8, mask: u8) -> Result<(), Error> {
        match Integer::start(byte, mask) {
            Ok(value) => self.number(target, value),
            Err(integer) => {
                self.stage = Stage::Integer(target, integer);
                Ok(())
            }
        }
    }

    fn number(&mut self, target: Target, value: u64) -> Result<(), Error> {
        match target {
            Target::Base => self.stage = Stage::Field,
            Target::Indexed | Target::NameIndex => {
                let index = usize::try_from(value).map_err(|_| Error::BadIndex)?;
                let &(name, value) = TABLE.get(index).ok_or(Error::BadIndex)?;
                self.charge(name.len())?;
                self.current.name.extend_from_slice(name);
                if matches!(target, Target::Indexed) {
                    self.charge(value.len())?;
                    self.current.value.extend_from_slice(value);
                    self.complete(Part::Value);
                } else {
                    self.stage = Stage::ValueLength;
                }
            }
            Target::Length(part, coded) => {
                // A Huffman symbol uses at most 30 bits, plus up to 7 bits
                // of padding in all. Also bound actual output as it arrives.
                let max_wire = if coded {
                    self.remaining.saturating_mul(30).div_ceil(8)
                } else {
                    self.remaining
                };
                if value > max_wire as u64 {
                    return Err(Error::SectionTooLarge);
                }
                if value == 0 {
                    self.complete(part);
                } else {
                    self.stage = Stage::Literal {
                        part,
                        left: value as usize,
                        huffman: coded.then_some(0),
                    };
                }
            }
        }
        Ok(())
    }

    fn literal(
        &mut self,
        byte: u8,
        part: Part,
        left: usize,
        mut state: Option<u8>,
    ) -> Result<(), Error> {
        let buffer = match part {
            Part::Name => &mut self.current.name,
            Part::Value => &mut self.current.value,
        };
        let before = buffer.len();
        if let Some(node) = &mut state {
            let budget = before.saturating_add(self.remaining);
            *node = huffman::decode_byte(buffer, budget, *node, byte).map_err(|error| {
                if error == ferrgate_hpack::Error::HeaderListTooLarge {
                    Error::SectionTooLarge
                } else {
                    Error::InvalidHuffman
                }
            })?;
        } else {
            // The whole uncompressed length was checked on entry.
            buffer.push(byte);
        }
        let decoded = buffer.len().saturating_sub(before);
        self.charge(decoded)?;
        if left == 1 {
            if let Some(node) = state {
                huffman::end(node).map_err(|_| Error::InvalidHuffman)?;
            }
            self.complete(part);
        } else {
            self.stage = Stage::Literal {
                part,
                left: left.saturating_sub(1),
                huffman: state,
            };
        }
        Ok(())
    }

    fn charge(&mut self, bytes: usize) -> Result<(), Error> {
        self.remaining = self
            .remaining
            .checked_sub(bytes)
            .ok_or(Error::SectionTooLarge)?;
        Ok(())
    }

    fn complete(&mut self, part: Part) {
        match part {
            Part::Name => self.stage = Stage::ValueLength,
            Part::Value => {
                self.fields.push(mem::take(&mut self.current));
                self.stage = Stage::Field;
            }
        }
    }
}
