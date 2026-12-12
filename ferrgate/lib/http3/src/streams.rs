//! Dispatch peer-initiated unidirectional streams (RFC 9114 §6.2).
use crate::{Error, Event, Reader, varint::Varint};
use alloc::boxed::Box;
use ferrgate_qpack::{DecoderStream, encoder_stream};

/// One set of critical stream registrations per QUIC connection.
/// Entries stay registered for the lifetime of that connection.
#[derive(Default)]
pub struct CriticalStreams {
    control: bool,
    encoder: bool,
    decoder: bool,
}

impl CriticalStreams {
    fn open(&mut self, kind: u64) -> Result<Role, Error> {
        let registered = match kind {
            0 => &mut self.control,
            1 => return Err(Error::StreamCreation),
            2 => &mut self.encoder,
            3 => &mut self.decoder,
            _ => return Ok(Role::Ignore),
        };
        if *registered {
            return Err(Error::StreamCreation);
        }
        *registered = true;
        Ok(match kind {
            0 => Role::Control(Box::new(Reader::control())),
            2 => Role::Encoder,
            _ => Role::Decoder(DecoderStream::default()),
        })
    }
}

enum Role {
    Control(Box<Reader>),
    Encoder,
    Decoder(DecoderStream),
    Ignore,
}

/// Read a peer stream type incrementally before dispatching its payload.
/// Unknown stream types are discarded without allocating or parsing.
#[derive(Default)]
pub struct UniStream {
    kind: Varint,
    role: Option<Role>,
    failed: Option<Error>,
}

impl UniStream {
    /// Supply the same connection's [`CriticalStreams`] to all its readers.
    pub fn feed<'a>(
        &mut self,
        streams: &mut CriticalStreams,
        input: &'a [u8],
        emit: impl FnMut(Event<'a>),
    ) -> Result<(), Error> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        let result = self.read(streams, input, emit);
        self.failed = result.err();
        result
    }

    fn read<'a>(
        &mut self,
        streams: &mut CriticalStreams,
        mut input: &'a [u8],
        emit: impl FnMut(Event<'a>),
    ) -> Result<(), Error> {
        while self.role.is_none() {
            let Some((&byte, rest)) = input.split_first() else {
                return Ok(());
            };
            if let Some(kind) = self.kind.push(byte) {
                self.role = Some(streams.open(kind)?);
            }
            input = rest;
        }
        match &mut self.role {
            Some(Role::Control(reader)) => reader.feed(input, emit),
            Some(Role::Encoder) => Ok(encoder_stream(input)?),
            Some(Role::Decoder(stream)) => Ok(stream.feed(input)?),
            Some(Role::Ignore) | None => Ok(()),
        }
    }

    /// FIN or RESET. A peer can end a stream before completing its type.
    pub fn finish(self) -> Result<(), Error> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        match self.role {
            Some(Role::Ignore) | None => Ok(()),
            _ => Err(Error::CriticalClosed),
        }
    }
}
