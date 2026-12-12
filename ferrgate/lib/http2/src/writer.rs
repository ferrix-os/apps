//! The frame writer: what a server sends, serialised into the caller's
//! `Vec<u8>` (RFC 9113 §4.1, §6). It keeps one thing, the peer's
//! `SETTINGS_MAX_FRAME_SIZE`, and splits DATA and field blocks by it.
//!
//! It never pads, never sends priority fields and never sends PUSH_PROMISE
//! (`docs/PROTOCOLS.md` §3.1: push is off).

use alloc::vec::Vec;

use crate::frame::{
    ErrorCode, FrameType, MAX_MAX_FRAME_SIZE, MAX_WINDOW, MIN_MAX_FRAME_SIZE, Settings, StreamId,
    flags,
};

/// Why a frame was not written. Nothing is written then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteError {
    /// A frame that belongs to a stream, for stream 0.
    StreamZero,
    /// A WINDOW_UPDATE increment of 0 or above 2^31-1 (§6.9).
    BadIncrement,
    /// A payload longer than the peer's maximum frame size: a GOAWAY's
    /// debug data.
    TooLarge,
    /// A `SETTINGS_MAX_FRAME_SIZE` outside 2^14..2^24-1 (§6.5.2).
    BadFrameSize,
}

/// A connection's frame writer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameWriter {
    peer_max_frame_size: u32,
}

impl Default for FrameWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameWriter {
    /// A writer for a peer whose maximum frame size is the initial one,
    /// 2^14 (§6.5.2).
    #[must_use]
    pub const fn new() -> FrameWriter {
        FrameWriter {
            peer_max_frame_size: MIN_MAX_FRAME_SIZE,
        }
    }

    /// The peer's maximum frame size.
    #[must_use]
    pub const fn peer_max_frame_size(&self) -> u32 {
        self.peer_max_frame_size
    }

    /// Take the peer's `SETTINGS_MAX_FRAME_SIZE`.
    ///
    /// # Errors
    ///
    /// [`WriteError::BadFrameSize`] outside 2^14..2^24-1; the reader refuses
    /// such a setting before it gets here.
    pub fn set_peer_max_frame_size(&mut self, size: u32) -> Result<(), WriteError> {
        if !(MIN_MAX_FRAME_SIZE..=MAX_MAX_FRAME_SIZE).contains(&size) {
            return Err(WriteError::BadFrameSize);
        }
        self.peer_max_frame_size = size;
        Ok(())
    }

    fn max(&self) -> usize {
        usize::try_from(self.peer_max_frame_size).unwrap_or(usize::MAX)
    }

    /// A SETTINGS frame of `settings`, each named value once (§6.5). Its
    /// largest is 7 entries, 42 bytes.
    pub fn settings(&self, settings: &Settings, out: &mut Vec<u8>) {
        let entries = settings.entries();
        let count = entries.iter().flatten().count();
        let len = count.saturating_mul(6);
        header(out, len, FrameType::Settings, 0, StreamId::ZERO);
        for (id, value) in entries.into_iter().flatten() {
            out.extend_from_slice(&id.to_be_bytes());
            out.extend_from_slice(&value.to_be_bytes());
        }
    }

    /// A SETTINGS acknowledgement (§6.5.3).
    pub fn settings_ack(&self, out: &mut Vec<u8>) {
        header(out, 0, FrameType::Settings, flags::ACK, StreamId::ZERO);
    }

    /// A PING: `ack` for the reply to a client's (§6.7), which carries its
    /// data back.
    pub fn ping(&self, data: [u8; 8], ack: bool, out: &mut Vec<u8>) {
        let flag = if ack { flags::ACK } else { 0 };
        header(out, 8, FrameType::Ping, flag, StreamId::ZERO);
        out.extend_from_slice(&data);
    }

    /// A GOAWAY (§6.8): the last stream processed, why, and debug data.
    ///
    /// # Errors
    ///
    /// [`WriteError::TooLarge`] when the debug data does not fit one frame.
    pub fn goaway(
        &self,
        last_stream: StreamId,
        code: ErrorCode,
        debug: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<(), WriteError> {
        let len = debug.len().checked_add(8).ok_or(WriteError::TooLarge)?;
        if len > self.max() {
            return Err(WriteError::TooLarge);
        }
        header(out, len, FrameType::GoAway, 0, StreamId::ZERO);
        out.extend_from_slice(&last_stream.get().to_be_bytes());
        out.extend_from_slice(&code.0.to_be_bytes());
        out.extend_from_slice(debug);
        Ok(())
    }

    /// A RST_STREAM (§6.4).
    ///
    /// # Errors
    ///
    /// [`WriteError::StreamZero`] for stream 0.
    pub fn rst_stream(
        &self,
        stream: StreamId,
        code: ErrorCode,
        out: &mut Vec<u8>,
    ) -> Result<(), WriteError> {
        if stream.is_zero() {
            return Err(WriteError::StreamZero);
        }
        header(out, 4, FrameType::RstStream, 0, stream);
        out.extend_from_slice(&code.0.to_be_bytes());
        Ok(())
    }

    /// A WINDOW_UPDATE (§6.9) for a stream, or for the connection on
    /// stream 0.
    ///
    /// # Errors
    ///
    /// [`WriteError::BadIncrement`] for 0 or above 2^31-1.
    pub fn window_update(
        &self,
        stream: StreamId,
        increment: u32,
        out: &mut Vec<u8>,
    ) -> Result<(), WriteError> {
        if increment == 0 || increment > MAX_WINDOW {
            return Err(WriteError::BadIncrement);
        }
        header(out, 4, FrameType::WindowUpdate, 0, stream);
        out.extend_from_slice(&increment.to_be_bytes());
        Ok(())
    }

    /// `data` as DATA frames (§6.1), each at most the peer's maximum frame
    /// size, `END_STREAM` on the last when `end_stream`. Empty data is one
    /// empty frame. Flow control is the caller's: this only frames.
    ///
    /// # Errors
    ///
    /// [`WriteError::StreamZero`] for stream 0.
    pub fn data(
        &self,
        stream: StreamId,
        data: &[u8],
        end_stream: bool,
        out: &mut Vec<u8>,
    ) -> Result<(), WriteError> {
        if stream.is_zero() {
            return Err(WriteError::StreamZero);
        }
        let mut pieces = data.chunks(self.max()).peekable();
        if pieces.peek().is_none() {
            let flag = if end_stream { flags::END_STREAM } else { 0 };
            header(out, 0, FrameType::Data, flag, stream);
            return Ok(());
        }
        while let Some(piece) = pieces.next() {
            let last = pieces.peek().is_none();
            let flag = if last && end_stream {
                flags::END_STREAM
            } else {
                0
            };
            header(out, piece.len(), FrameType::Data, flag, stream);
            out.extend_from_slice(piece);
        }
        Ok(())
    }

    /// An encoded field block as HEADERS and as many CONTINUATIONs as the
    /// peer's maximum frame size needs (§4.3, §6.2, §6.10): `END_STREAM` on
    /// the HEADERS when `end_stream`, `END_HEADERS` on the last frame. The
    /// frames are written together, so nothing can come between them.
    ///
    /// # Errors
    ///
    /// [`WriteError::StreamZero`] for stream 0.
    pub fn headers(
        &self,
        stream: StreamId,
        block: &[u8],
        end_stream: bool,
        out: &mut Vec<u8>,
    ) -> Result<(), WriteError> {
        if stream.is_zero() {
            return Err(WriteError::StreamZero);
        }
        let end = if end_stream { flags::END_STREAM } else { 0 };
        let mut pieces = block.chunks(self.max()).peekable();
        let first = pieces.next().unwrap_or(&[]);
        let only = pieces.peek().is_none();
        let flag = if only { end | flags::END_HEADERS } else { end };
        header(out, first.len(), FrameType::Headers, flag, stream);
        out.extend_from_slice(first);
        while let Some(piece) = pieces.next() {
            let flag = if pieces.peek().is_none() {
                flags::END_HEADERS
            } else {
                0
            };
            header(out, piece.len(), FrameType::Continuation, flag, stream);
            out.extend_from_slice(piece);
        }
        Ok(())
    }
}

/// A frame header (§4.1). `len` is at most the peer's maximum frame size,
/// which fits 24 bits.
fn header(out: &mut Vec<u8>, len: usize, kind: FrameType, flags: u8, stream: StreamId) {
    let [_, l0, l1, l2] = u32::try_from(len).unwrap_or(u32::MAX).to_be_bytes();
    let [s0, s1, s2, s3] = stream.get().to_be_bytes();
    out.extend_from_slice(&[l0, l1, l2, kind.byte(), flags, s0, s1, s2, s3]);
}
