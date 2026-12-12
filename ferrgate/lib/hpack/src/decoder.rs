//! The decoder: header blocks in, fields out (RFC 7541 §3, §6).
//!
//! A [`Decoder`] belongs to one connection. Each block's fragments go to
//! [`Decoder::feed`] as they arrive, each field coming out as its last byte
//! does, and [`Decoder::end_block`] is called at `END_HEADERS`. Literals are
//! copied as they arrive, so a fragment is never held whole; the only memory
//! the decoder keeps is the dynamic table and the field being read, both
//! bounded by [`Limits`].

use alloc::vec::Vec;
use core::mem;

use crate::error::Error;
use crate::field::{Field, field_size};
use crate::huffman::{self, Step};
use crate::integer::{Integer, Start};
use crate::limits::Limits;
use crate::table::Table;

/// Which literal representation a field came in (RFC 7541 §6.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Repr {
    Incremental,
    WithoutIndexing,
    NeverIndexed,
}

/// Which string of a literal is being read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Name,
    Value,
}

/// What an integer being read is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    /// An indexed field's index (§6.1).
    Indexed,
    /// A literal's name index, 0 for a literal name (§6.2).
    NameIndex,
    /// A dynamic table size update's size (§6.3).
    SizeUpdate,
    /// A string's length, and whether it is Huffman-coded (§5.2).
    Length(Part, bool),
}

/// Where in a block the decoder stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// At a representation's first byte: the only place a block may end.
    Start,
    /// Inside an integer's continuation bytes.
    Integer(Target, Integer),
    /// At a string's first byte.
    Length(Part),
    /// Inside a raw string, with this many bytes left.
    Raw(Part, usize),
    /// Inside a Huffman string, with this many bytes left, at this state.
    Huffman(Part, usize, u8),
}

/// A connection's HPACK decoder.
#[derive(Debug, Clone)]
pub struct Decoder {
    limits: Limits,
    table: Table,
    /// Our table size was lowered below the table's: the next block must
    /// begin with a size update.
    update_required: bool,
    stage: Stage,
    /// The header list's size so far in this block.
    used: usize,
    /// Whether a field has begun in this block, after which no size update
    /// may come.
    began: bool,
    repr: Repr,
    name: Vec<u8>,
    value: Vec<u8>,
    failed: Option<Error>,
}

impl Decoder {
    /// A decoder whose table starts at `limits.header_table_size`, the size
    /// in force: in HTTP/2, [`crate::INITIAL_TABLE_SIZE`] until our own
    /// setting is acknowledged, after which the connection calls
    /// [`Decoder::set_table_size_limit`].
    #[must_use]
    pub fn new(limits: Limits) -> Decoder {
        Decoder {
            limits,
            table: Table::new(limits.header_table_size),
            update_required: false,
            stage: Stage::Start,
            used: 0,
            began: false,
            repr: Repr::WithoutIndexing,
            name: Vec::new(),
            value: Vec::new(),
            failed: None,
        }
    }

    /// The limits in force.
    #[must_use]
    pub fn limits(&self) -> Limits {
        self.limits
    }

    /// The dynamic table.
    #[must_use]
    pub fn table(&self) -> &Table {
        &self.table
    }

    /// Our `SETTINGS_HEADER_TABLE_SIZE` changed and the peer acknowledged
    /// it: size updates above `size` are refused from now on, and if the
    /// table is larger, the next block must begin with an update to at most
    /// `size` (RFC 7541 §4.2). Called between blocks.
    pub fn set_table_size_limit(&mut self, size: usize) {
        self.limits.header_table_size = size;
        if size < self.table.capacity() {
            self.update_required = true;
        }
    }

    /// Decodes a fragment of the current block, pushing each field to
    /// `fields` as it completes. After an error the decoder answers every
    /// call with it.
    ///
    /// # Errors
    ///
    /// The [`Error`] the block is refused for.
    pub fn feed(&mut self, fragment: &[u8], fields: &mut Vec<Field>) -> Result<(), Error> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        let result = self.run(fragment, fields);
        if let Err(error) = result {
            self.fail(error);
        }
        result
    }

    /// The block ended (`END_HEADERS`): it must end between representations.
    ///
    /// # Errors
    ///
    /// [`Error::Truncated`] for a block that ends inside one,
    /// [`Error::TableSizeUpdateMissing`] for a block that owed a size update
    /// and had none, or the error the decoder already failed with.
    pub fn end_block(&mut self) -> Result<(), Error> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        if self.stage != Stage::Start {
            return Err(self.fail(Error::Truncated));
        }
        if self.update_required {
            return Err(self.fail(Error::TableSizeUpdateMissing));
        }
        self.used = 0;
        self.began = false;
        Ok(())
    }

    fn fail(&mut self, error: Error) -> Error {
        self.failed = Some(error);
        self.name = Vec::new();
        self.value = Vec::new();
        error
    }

    fn run(&mut self, mut input: &[u8], fields: &mut Vec<Field>) -> Result<(), Error> {
        while let Some((&byte, rest)) = input.split_first() {
            if let Stage::Raw(part, left) = self.stage {
                // A raw string's bytes are copied as a run; its length was
                // checked, and its buffer reserved, when the length was read.
                let take = left.min(input.len());
                let (data, rest) = input.split_at_checked(take).unwrap_or((input, &[]));
                self.buffer(part).extend_from_slice(data);
                input = rest;
                let left = left.saturating_sub(take);
                if left == 0 {
                    self.part_done(part, fields);
                } else {
                    self.stage = Stage::Raw(part, left);
                }
                continue;
            }
            input = rest;
            self.byte(byte, fields)?;
        }
        Ok(())
    }

    fn byte(&mut self, byte: u8, fields: &mut Vec<Field>) -> Result<(), Error> {
        match self.stage {
            Stage::Start => self.representation(byte, fields),
            Stage::Integer(target, mut integer) => match integer.push(byte)? {
                Some(value) => self.integer(target, value, fields),
                None => {
                    self.stage = Stage::Integer(target, integer);
                    Ok(())
                }
            },
            Stage::Length(part) => {
                let huffman = byte & 0x80 != 0;
                self.begin(Target::Length(part, huffman), byte, 7, fields)
            }
            Stage::Raw(part, left) => {
                let budget = self.budget(part)?;
                let buffer = self.buffer(part);
                if buffer.len() >= budget {
                    return Err(Error::HeaderListTooLarge);
                }
                buffer.push(byte);
                let left = left.saturating_sub(1);
                if left == 0 {
                    self.part_done(part, fields);
                } else {
                    self.stage = Stage::Raw(part, left);
                }
                Ok(())
            }
            Stage::Huffman(part, left, state) => {
                let budget = self.budget(part)?;
                let buffer = self.buffer(part);
                let state = huffman_byte(buffer, budget, state, byte)?;
                let left = left.saturating_sub(1);
                if left == 0 {
                    huffman::end(state)?;
                    self.part_done(part, fields);
                } else {
                    self.stage = Stage::Huffman(part, left, state);
                }
                Ok(())
            }
        }
    }

    /// A representation's first byte (RFC 7541 §6).
    fn representation(&mut self, byte: u8, fields: &mut Vec<Field>) -> Result<(), Error> {
        if byte & 0x80 != 0 {
            self.begin_field()?;
            self.begin(Target::Indexed, byte, 7, fields)
        } else if byte & 0x40 != 0 {
            self.begin_field()?;
            self.repr = Repr::Incremental;
            self.begin(Target::NameIndex, byte, 6, fields)
        } else if byte & 0x20 != 0 {
            if self.began {
                return Err(Error::TableSizeUpdateLate);
            }
            self.begin(Target::SizeUpdate, byte, 5, fields)
        } else {
            self.begin_field()?;
            self.repr = if byte & 0x10 != 0 {
                Repr::NeverIndexed
            } else {
                Repr::WithoutIndexing
            };
            self.begin(Target::NameIndex, byte, 4, fields)
        }
    }

    /// A field begins: no size update after it, one owed must have come, and
    /// the list must have room for a field's 32 bytes at least.
    fn begin_field(&mut self) -> Result<(), Error> {
        if self.update_required {
            return Err(Error::TableSizeUpdateMissing);
        }
        self.began = true;
        if field_size(0, 0) > self.remaining() {
            return Err(Error::HeaderListTooLarge);
        }
        Ok(())
    }

    /// An integer's first byte, of an N-bit prefix.
    fn begin(
        &mut self,
        target: Target,
        byte: u8,
        prefix: u8,
        fields: &mut Vec<Field>,
    ) -> Result<(), Error> {
        match Integer::start(byte, prefix) {
            Start::Done(value) => self.integer(target, value, fields),
            Start::More(integer) => {
                self.stage = Stage::Integer(target, integer);
                Ok(())
            }
        }
    }

    /// An integer read whole.
    fn integer(
        &mut self,
        target: Target,
        value: u32,
        fields: &mut Vec<Field>,
    ) -> Result<(), Error> {
        let value = usize::try_from(value).unwrap_or(usize::MAX);
        match target {
            Target::Indexed => {
                if value == 0 {
                    return Err(Error::ZeroIndex);
                }
                let (name, entry_value) = self.table.lookup(value).ok_or(Error::BadIndex)?;
                let size = field_size(name.len(), entry_value.len());
                if size > self.remaining() {
                    return Err(Error::HeaderListTooLarge);
                }
                let field = Field {
                    name: name.to_vec(),
                    value: entry_value.to_vec(),
                    never_indexed: false,
                };
                self.used = self.used.saturating_add(size);
                fields.push(field);
                self.stage = Stage::Start;
            }
            Target::NameIndex => {
                if value == 0 {
                    self.stage = Stage::Length(Part::Name);
                } else {
                    let (name, _) = self.table.lookup(value).ok_or(Error::BadIndex)?;
                    if field_size(name.len(), 0) > self.remaining() {
                        return Err(Error::HeaderListTooLarge);
                    }
                    let name = name.to_vec();
                    self.name = name;
                    self.stage = Stage::Length(Part::Value);
                }
            }
            Target::SizeUpdate => {
                if value > self.limits.header_table_size {
                    return Err(Error::TableSizeOverLimit);
                }
                self.table.set_capacity(value);
                self.update_required = false;
                self.stage = Stage::Start;
            }
            Target::Length(part, huffman) => self.length(part, huffman, value, fields)?,
        }
        Ok(())
    }

    /// A string's length: checked against what the list has left before a
    /// byte of it is kept.
    fn length(
        &mut self,
        part: Part,
        huffman: bool,
        length: usize,
        fields: &mut Vec<Field>,
    ) -> Result<(), Error> {
        let budget = self.budget(part)?;
        if huffman {
            // Each symbol is at most 30 bits and the padding at most 7, so
            // `length` bytes decode to at least this many.
            let least = length.saturating_mul(8).saturating_sub(7).div_ceil(30);
            if least > budget {
                return Err(Error::HeaderListTooLarge);
            }
            self.stage = Stage::Huffman(part, length, 0);
        } else {
            if length > budget {
                return Err(Error::HeaderListTooLarge);
            }
            self.buffer(part).reserve_exact(length);
            self.stage = Stage::Raw(part, length);
        }
        if length == 0 {
            self.part_done(part, fields);
        }
        Ok(())
    }

    /// A literal's string is whole.
    fn part_done(&mut self, part: Part, fields: &mut Vec<Field>) {
        match part {
            Part::Name => self.stage = Stage::Length(Part::Value),
            Part::Value => {
                let name = mem::take(&mut self.name);
                let value = mem::take(&mut self.value);
                self.used = self
                    .used
                    .saturating_add(field_size(name.len(), value.len()));
                if self.repr == Repr::Incremental {
                    self.table.insert(name.clone(), value.clone());
                }
                fields.push(Field {
                    name,
                    value,
                    never_indexed: self.repr == Repr::NeverIndexed,
                });
                self.stage = Stage::Start;
            }
        }
    }

    /// What the header list has left.
    fn remaining(&self) -> usize {
        self.limits.max_header_list_size.saturating_sub(self.used)
    }

    /// The most bytes `part` may decode to: what is left of the list after
    /// the field's 32 bytes and, for a value, its name.
    fn budget(&self, part: Part) -> Result<usize, Error> {
        let taken = match part {
            Part::Name => field_size(0, 0),
            Part::Value => field_size(self.name.len(), 0),
        };
        self.remaining()
            .checked_sub(taken)
            .ok_or(Error::HeaderListTooLarge)
    }

    fn buffer(&mut self, part: Part) -> &mut Vec<u8> {
        match part {
            Part::Name => &mut self.name,
            Part::Value => &mut self.value,
        }
    }
}

/// Decodes one byte of a Huffman string from `state` into `buffer`, which
/// may grow to `budget` bytes: the state after it.
fn huffman_byte(buffer: &mut Vec<u8>, budget: usize, state: u8, byte: u8) -> Result<u8, Error> {
    let mut state = state;
    for nibble in [byte >> 4, byte & 0x0f] {
        let step = huffman::step(state, nibble);
        if step.flags & Step::FAIL != 0 {
            return Err(Error::HuffmanEos);
        }
        if step.flags & Step::EMIT != 0 {
            if buffer.len() >= budget {
                return Err(Error::HeaderListTooLarge);
            }
            buffer.push(step.symbol);
        }
        state = step.next;
    }
    Ok(state)
}
