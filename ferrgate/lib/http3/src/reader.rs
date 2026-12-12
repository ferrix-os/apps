//! An incremental HTTP/3 frame reader (RFC 9114 §§4.1, 7).
use crate::{
    Error, Field, MAX_SKIPPED, Metadata, Section, Settings, settings, validate, varint::Varint,
};
use alloc::vec::Vec;
use ferrgate_http1::Limits;
use ferrgate_qpack::Decoder;

/// Semantic events, in wire order. A nonempty DATA frame may produce
/// multiple consecutive chunks. Empty DATA emits one empty chunk.
#[derive(Debug, PartialEq, Eq)]
pub enum Event<'a> {
    /// A valid initial or informational field section.
    Headers(Metadata, Vec<Field>),
    /// A valid trailing field section.
    Trailers(Vec<Field>),
    /// A borrowed part of the body.
    Data(&'a [u8]),
    /// Complete peer settings.
    Settings(Settings),
    /// GOAWAY from the client, carrying a push ID.
    GoAway(u64),
    /// An extension frame was skipped. Account for it in the flood meter.
    Ignored(u64),
}

#[derive(Default)]
enum Phase {
    #[default]
    Initial,
    Body(Metadata),
    Trailers,
    Control {
        settings: bool,
        goaway: Option<u64>,
        max_push: Option<u64>,
    },
}

enum Payload {
    Data,
    Fields(Section, Decoder),
    Settings(settings::Parser),
    Id(Varint, Option<u64>),
    Ignored,
}

impl Payload {
    fn feed<'a>(&mut self, part: &'a [u8], emit: &mut impl FnMut(Event<'a>)) -> Result<(), Error> {
        match self {
            Self::Data => emit(Event::Data(part)),
            Self::Fields(_, decoder) => decoder.feed(part)?,
            Self::Settings(parser) => parser.feed(part)?,
            Self::Id(integer, id) => {
                for &byte in part {
                    if id.is_some() {
                        return Err(Error::Frame);
                    }
                    *id = integer.push(byte);
                }
            }
            Self::Ignored => (),
        }
        Ok(())
    }
}

/// A reader for a single direction of a QUIC stream. No frame payload
/// length controls an allocation. Caller supplies a body limit.
pub struct Reader {
    initial: Section,
    phase: Phase,
    varint: Varint,
    kind: Option<u64>,
    payload: Option<Payload>,
    left: u64,
    body: u64,
    body_limit: u64,
    skipped: u64,
    informational: u8,
    failed: Option<Error>,
}

impl Reader {
    /// Read one request. Extended CONNECT is disabled unless advertised.
    #[must_use]
    pub fn request(extended_connect: bool, body_limit: u64) -> Self {
        Self::new(Section::Request { extended_connect }, body_limit)
    }

    /// Read informational messages followed by a final response. This
    /// profile does not authorize any server push.
    #[must_use]
    pub fn response(head: bool, connect: bool, body_limit: u64) -> Self {
        Self::new(Section::Response { head, connect }, body_limit)
    }

    fn new(initial: Section, body_limit: u64) -> Self {
        Self {
            initial,
            phase: Phase::Initial,
            varint: Varint::default(),
            kind: None,
            payload: None,
            left: 0,
            body: 0,
            body_limit: body_limit.min(Limits::CEILING.body),
            skipped: 0,
            informational: 0,
            failed: None,
        }
    }

    pub(crate) fn control() -> Self {
        let mut reader = Self::request(false, 0);
        reader.phase = Phase::Control {
            settings: false,
            goaway: None,
            max_push: None,
        };
        reader
    }

    /// Accept a stream fragment. An error is terminal, even for later
    /// fragments. DATA slices live only as long as their input.
    pub fn feed<'a>(
        &mut self,
        input: &'a [u8],
        mut emit: impl FnMut(Event<'a>),
    ) -> Result<(), Error> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        let result = self.read(input, &mut emit);
        self.failed = result.err();
        result
    }

    fn read<'a>(
        &mut self,
        mut input: &'a [u8],
        emit: &mut impl FnMut(Event<'a>),
    ) -> Result<(), Error> {
        while let Some((&byte, rest)) = input.split_first() {
            if let Some(payload) = &mut self.payload {
                let take = usize::try_from(self.left)
                    .unwrap_or(usize::MAX)
                    .min(input.len());
                let (part, remainder) = input.split_at_checked(take).ok_or(Error::Frame)?;
                payload.feed(part, emit)?;
                self.left = self.left.saturating_sub(take as u64);
                input = remainder;
                if self.left == 0 {
                    self.end_frame(emit)?;
                }
                continue;
            }

            input = rest;
            let Some(number) = self.varint.push(byte) else {
                continue;
            };
            if let Some(kind) = self.kind {
                self.payload = Some(self.begin_frame(kind, number)?);
                self.left = number;
                if number == 0 && kind == 0 {
                    emit(Event::Data(&[]));
                }
                if number == 0 {
                    self.end_frame(emit)?;
                }
            } else {
                self.check_type(number)?;
                self.kind = Some(number);
            }
        }
        Ok(())
    }

    fn check_type(&self, kind: u64) -> Result<(), Error> {
        match (&self.phase, kind) {
            (
                Phase::Control {
                    settings: false, ..
                },
                4,
            ) => Ok(()),
            (
                Phase::Control {
                    settings: false, ..
                },
                _,
            ) => Err(Error::MissingSettings),
            // These HTTP/2 types are reserved and always forbidden (§7.2.8).
            (_, 2 | 6 | 8 | 9) => Err(Error::Unexpected),
            (Phase::Control { .. }, 0 | 1 | 4 | 5) => Err(Error::Unexpected),
            (Phase::Control { .. }, _) => Ok(()),
            (_, 3 | 4 | 5 | 7 | 13) => Err(Error::Unexpected),
            (Phase::Initial, 0) | (Phase::Trailers, 0 | 1) => Err(Error::Unexpected),
            (Phase::Body(meta), 1) if meta.tunnel => Err(Error::Unexpected),
            _ => Ok(()),
        }
    }

    fn begin_frame(&mut self, kind: u64, length: u64) -> Result<Payload, Error> {
        match kind {
            0 => {
                let Phase::Body(meta) = self.phase else {
                    return Err(Error::Unexpected);
                };
                let total = self.body.checked_add(length).ok_or(Error::ExcessiveLoad)?;
                if (meta.no_content && total != 0)
                    || (!meta.no_content && meta.content_length.is_some_and(|n| total > n))
                {
                    return Err(Error::Message);
                }
                if total > self.body_limit {
                    return Err(Error::ExcessiveLoad);
                }
                self.body = total;
                Ok(Payload::Data)
            }
            1 => {
                let (section, limit) = if matches!(self.phase, Phase::Body(_)) {
                    self.check_length()?;
                    (Section::Trailers, Limits::DEFAULT.trailer_section)
                } else {
                    (self.initial, Limits::DEFAULT.header_section)
                };
                // A Huffman byte expands to at most 30 bits per input
                // symbol on encoding. The 32-byte charge covers each
                // field's representation, length prefixes and padding.
                if length > (limit as u64).saturating_mul(4).saturating_add(16) {
                    return Err(Error::ExcessiveLoad);
                }
                Ok(Payload::Fields(section, Decoder::new(limit)))
            }
            4 if length > settings::MAX_BYTES => Err(Error::ExcessiveLoad),
            4 => Ok(Payload::Settings(settings::Parser::default())),
            3 | 7 | 13 if matches!(length, 1 | 2 | 4 | 8) => {
                Ok(Payload::Id(Varint::default(), None))
            }
            3 | 7 | 13 => Err(Error::Frame),
            _ => {
                self.skipped = self.skipped.saturating_add(length);
                if self.skipped > MAX_SKIPPED {
                    return Err(Error::ExcessiveLoad);
                }
                Ok(Payload::Ignored)
            }
        }
    }

    fn end_frame<'a>(&mut self, emit: &mut impl FnMut(Event<'a>)) -> Result<(), Error> {
        let kind = self.kind.take().ok_or(Error::Frame)?;
        match self.payload.take().ok_or(Error::Frame)? {
            Payload::Data => (),
            Payload::Ignored => emit(Event::Ignored(kind)),
            Payload::Fields(section, decoder) => {
                let fields = decoder.finish()?;
                let meta = validate(section, &fields)?;
                if section == Section::Trailers {
                    self.phase = Phase::Trailers;
                    emit(Event::Trailers(fields));
                } else {
                    self.record_head(meta)?;
                    emit(Event::Headers(meta, fields));
                }
            }
            Payload::Settings(parser) => {
                let Phase::Control { settings, .. } = &mut self.phase else {
                    return Err(Error::Unexpected);
                };
                *settings = true;
                emit(Event::Settings(parser.finish()?));
            }
            Payload::Id(_, id) => {
                let id = id.ok_or(Error::Frame)?;
                let Phase::Control {
                    goaway, max_push, ..
                } = &mut self.phase
                else {
                    return Err(Error::Unexpected);
                };
                match kind {
                    // There are no promised push IDs to cancel.
                    3 => return Err(Error::Id),
                    7 if goaway.is_none_or(|old| id <= old) => {
                        *goaway = Some(id);
                        emit(Event::GoAway(id));
                    }
                    // Validate the advertised maximum but never issue a push.
                    13 if max_push.is_none_or(|old| id >= old) => *max_push = Some(id),
                    _ => return Err(Error::Id),
                }
            }
        }
        Ok(())
    }

    fn record_head(&mut self, meta: Metadata) -> Result<(), Error> {
        if meta.status.is_some_and(|status| status < 200) {
            self.informational = self.informational.saturating_add(1);
            if self.informational > 16 {
                return Err(Error::ExcessiveLoad);
            }
        } else {
            if !meta.no_content && meta.content_length.is_some_and(|n| n > self.body_limit) {
                return Err(Error::ExcessiveLoad);
            }
            self.phase = Phase::Body(meta);
        }
        Ok(())
    }

    fn check_length(&self) -> Result<(), Error> {
        if let Phase::Body(meta) = self.phase
            && !meta.no_content
            && meta.content_length.is_some_and(|n| n != self.body)
        {
            return Err(Error::Message);
        }
        Ok(())
    }

    /// A clean QUIC FIN. Do not feed a stream reset through this method.
    pub fn finish(self) -> Result<(), Error> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        if matches!(self.phase, Phase::Control { .. }) {
            return Err(Error::CriticalClosed);
        }
        if self.varint.pending() || self.kind.is_some() {
            return Err(Error::Frame);
        }
        match self.phase {
            Phase::Initial if matches!(self.initial, Section::Request { .. }) => {
                Err(Error::Incomplete)
            }
            Phase::Initial => Err(Error::Message),
            _ => self.check_length(),
        }
    }
}
