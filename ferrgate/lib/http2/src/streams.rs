//! HTTP/2 server stream lifecycle and DATA credit (RFC 9113 §§5, 6.9).
//!
//! A single high-water mark covers skipped and closed client identifiers.
//! The table contains only active streams. Even a refused stream consumes
//! its identifier. HPACK decoding must continue on refused streams to keep
//! the connection's compression context synchronized.
//!
//! Debit the full DATA payload, including padding. Return credit only once
//! the application has consumed or discarded the corresponding bytes.

use alloc::collections::BTreeMap;

use crate::frame::{DEFAULT_WINDOW, MAX_WINDOW};
use crate::{ErrorCode as Code, H2Error, Reason, StreamId};

/// A newly opened request or the trailing fields of an existing request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Block {
    /// Initial request fields.
    Request,
    /// Final fields, always carrying END_STREAM.
    Trailers,
}

#[derive(Debug)]
struct Stream {
    remote_closed: bool,
    local_closed: bool,
    remaining: Option<u64>,
    received: u32,
    send: i64,
}

/// Both directions of flow control for one connection without server push.
#[derive(Debug)]
pub struct Streams {
    active: BTreeMap<StreamId, Stream>,
    highest: StreamId,
    limit: usize,
    receive: u32,
    receive_limit: u32,
    retired: u32,
    stream_limit: u32,
    peer_initial: u32,
    send: u32,
}

fn idle() -> H2Error {
    H2Error::connection(Code::PROTOCOL_ERROR, Reason::IdleStream)
}

fn closed(id: StreamId) -> H2Error {
    H2Error::stream(Code::STREAM_CLOSED, id, Reason::ClosedStream)
}

fn flow_error() -> H2Error {
    H2Error::connection(Code::FLOW_CONTROL_ERROR, Reason::FlowControl)
}

fn bad_length(id: StreamId) -> H2Error {
    H2Error::stream(Code::PROTOCOL_ERROR, id, Reason::BodyLength)
}

impl Streams {
    /// Use the receive windows advertised in the server's initial
    /// WINDOW_UPDATE and SETTINGS. The peer initially allows 65,535 bytes.
    ///
    /// # Errors
    /// Rejects limits that cannot be advertised.
    pub fn new(limit: usize, connection: u32, stream: u32) -> Result<Self, H2Error> {
        if !(DEFAULT_WINDOW..=MAX_WINDOW).contains(&connection) || stream > MAX_WINDOW {
            return Err(flow_error());
        }
        Ok(Self {
            active: BTreeMap::new(),
            highest: StreamId::ZERO,
            limit,
            receive: connection,
            receive_limit: connection,
            retired: 0,
            stream_limit: stream,
            peer_initial: DEFAULT_WINDOW,
            send: DEFAULT_WINDOW,
        })
    }

    /// The number of streams still open in at least one direction.
    #[must_use]
    pub fn open(&self) -> usize {
        self.active.len()
    }

    /// Admit a complete decoded field section. Trailers never carry a
    /// Content-Length. Reset a stream after any stream-scoped error.
    ///
    /// # Errors
    /// Rejects invalid identifiers, too many streams and malformed requests.
    pub fn headers(
        &mut self,
        id: StreamId,
        end: bool,
        length: Option<u64>,
    ) -> Result<Block, H2Error> {
        if !id.is_client() {
            return Err(idle());
        }
        if let Some(stream) = self.active.get_mut(&id) {
            if stream.remote_closed {
                return Err(closed(id));
            }
            if !end || length.is_some() {
                return Err(H2Error::stream(Code::PROTOCOL_ERROR, id, Reason::Trailers));
            }
            if stream.remaining.is_some_and(|n| n != 0) {
                return Err(bad_length(id));
            }
            stream.remote_closed = true;
            self.reap(id);
            return Ok(Block::Trailers);
        }
        if id <= self.highest {
            return Err(H2Error::connection(
                Code::PROTOCOL_ERROR,
                Reason::ReusedStream,
            ));
        }
        self.highest = id;
        if self.active.len() >= self.limit {
            return Err(H2Error::stream(
                Code::REFUSED_STREAM,
                id,
                Reason::Concurrency,
            ));
        }
        if end && length.is_some_and(|n| n != 0) {
            return Err(bad_length(id));
        }
        self.active.insert(
            id,
            Stream {
                remote_closed: end,
                local_closed: false,
                remaining: length,
                received: 0,
                send: i64::from(self.peer_initial),
            },
        );
        Ok(Block::Request)
    }

    fn reap(&mut self, id: StreamId) {
        if self
            .active
            .get(&id)
            .is_some_and(|s| s.remote_closed && s.local_closed)
        {
            self.retire(id);
        }
    }

    /// Charge DATA once, at its header. Deliver the end only after the
    /// frame reader has validated every byte. Even discarded DATA on a
    /// closed stream consumes connection credit.
    ///
    /// # Errors
    /// Reports an invalid stream, exhausted window or Content-Length mismatch.
    pub fn data(&mut self, id: StreamId, flow: u32, body: u32, end: bool) -> Result<(), H2Error> {
        if !id.is_client() || id > self.highest || body > flow {
            return Err(idle());
        }
        self.receive = self.receive.checked_sub(flow).ok_or_else(flow_error)?;
        // Until admitted to an active stream, discarded bytes are owed
        // only to the connection. The connection window bounds the sum.
        self.retired = self.retired.saturating_add(flow);
        let s = self.active.get_mut(&id).ok_or_else(|| closed(id))?;
        if s.remote_closed {
            return Err(closed(id));
        }
        let received = s
            .received
            .checked_add(flow)
            .filter(|n| *n <= self.stream_limit)
            .ok_or_else(|| H2Error::stream(Code::FLOW_CONTROL_ERROR, id, Reason::FlowControl))?;
        if let Some(n) = s.remaining {
            let left = n
                .checked_sub(u64::from(body))
                .ok_or_else(|| bad_length(id))?;
            if end && left != 0 {
                return Err(bad_length(id));
            }
            s.remaining = Some(left);
        }
        self.retired = self.retired.saturating_sub(flow);
        s.received = received;
        s.remote_closed = end;
        self.reap(id);
        Ok(())
    }

    /// Restore connection credit as bytes leave the receive buffer. Returns
    /// true if a stream WINDOW_UPDATE must accompany the connection update.
    /// For discarded data after reset only the connection is credited.
    ///
    /// # Errors
    /// Rejects zero or duplicate credit without changing either window.
    pub fn consumed(&mut self, id: StreamId, bytes: u32) -> Result<bool, H2Error> {
        if bytes == 0 || !id.is_client() || id > self.highest {
            return Err(flow_error());
        }
        let total = self
            .receive
            .checked_add(bytes)
            .filter(|n| *n <= self.receive_limit)
            .ok_or_else(flow_error)?;
        let mut update = false;
        if let Some(s) = self.active.get_mut(&id) {
            s.received = s.received.checked_sub(bytes).ok_or_else(flow_error)?;
            update = !s.remote_closed;
        } else {
            self.retired = self.retired.checked_sub(bytes).ok_or_else(flow_error)?;
        }
        self.receive = total;
        Ok(update)
    }

    /// Remaining connection-level send credit, independent of stream windows.
    #[must_use]
    pub fn connection_credit(&self) -> u32 {
        self.send
    }

    /// Return the maximum DATA payload allowed in both outgoing windows.
    /// Empty END_STREAM frames need no credit.
    #[must_use]
    pub fn writable(&self, id: StreamId) -> Option<u32> {
        let s = self.active.get(&id)?;
        if s.local_closed {
            return None;
        }
        Some(self.send.min(u32::try_from(s.send).unwrap_or(0)))
    }

    /// Commit response DATA or a zero-byte END_STREAM on HEADERS.
    ///
    /// # Errors
    /// Rejects a closed send side or a write past either window.
    pub fn sent(&mut self, id: StreamId, bytes: u32, end: bool) -> Result<(), H2Error> {
        if self.writable(id).ok_or_else(|| closed(id))? < bytes {
            return Err(flow_error());
        }
        let s = self.active.get_mut(&id).ok_or_else(|| closed(id))?;
        self.send = self.send.saturating_sub(bytes);
        s.send = s.send.saturating_sub(i64::from(bytes));
        s.local_closed = end;
        self.reap(id);
        Ok(())
    }

    /// Apply SETTINGS_INITIAL_WINDOW_SIZE atomically. Outstanding writes
    /// may leave a negative balance until the peer restores credit.
    ///
    /// # Errors
    /// A window larger than 2^31-1 ends the connection.
    pub fn initial_window(&mut self, value: u32) -> Result<(), H2Error> {
        let delta = i64::from(value).saturating_sub(i64::from(self.peer_initial));
        if value > MAX_WINDOW
            || self
                .active
                .values()
                .any(|s| !s.local_closed && s.send.saturating_add(delta) > i64::from(MAX_WINDOW))
        {
            return Err(flow_error());
        }
        for s in self.active.values_mut().filter(|s| !s.local_closed) {
            s.send = s.send.saturating_add(delta);
        }
        self.peer_initial = value;
        Ok(())
    }

    /// Apply a WINDOW_UPDATE, ignoring updates racing with stream closure.
    ///
    /// # Errors
    /// Rejects updates on idle streams, zero increments and overflows.
    pub fn update(&mut self, id: StreamId, bytes: u32) -> Result<(), H2Error> {
        if bytes == 0 {
            return Err(if id.is_zero() {
                H2Error::connection(Code::PROTOCOL_ERROR, Reason::ZeroIncrement)
            } else {
                H2Error::stream(Code::PROTOCOL_ERROR, id, Reason::ZeroIncrement)
            });
        }
        if id.is_zero() {
            self.send = self
                .send
                .checked_add(bytes)
                .filter(|n| *n <= MAX_WINDOW)
                .ok_or_else(flow_error)?;
        } else if !id.is_client() || id > self.highest {
            return Err(idle());
        } else if let Some(s) = self.active.get_mut(&id).filter(|s| !s.local_closed) {
            let next = s.send.saturating_add(i64::from(bytes));
            if next > i64::from(MAX_WINDOW) || bytes > MAX_WINDOW {
                return Err(H2Error::stream(
                    Code::FLOW_CONTROL_ERROR,
                    id,
                    Reason::FlowControl,
                ));
            }
            s.send = next;
        }
        Ok(())
    }

    /// Forget a reset stream. Returns whether it was still active.
    ///
    /// # Errors
    /// RST_STREAM on an idle stream is a connection error.
    pub fn reset(&mut self, id: StreamId) -> Result<bool, H2Error> {
        if !id.is_client() || id > self.highest {
            return Err(idle());
        }
        Ok(self.retire(id))
    }

    fn retire(&mut self, id: StreamId) -> bool {
        if let Some(stream) = self.active.remove(&id) {
            self.retired = self.retired.saturating_add(stream.received);
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Scope;
    const A: StreamId = StreamId::from_wire(1);
    const B: StreamId = StreamId::from_wire(3);

    fn streams() -> Streams {
        Streams::new(2, DEFAULT_WINDOW, DEFAULT_WINDOW).unwrap()
    }

    #[test]
    fn active_streams_can_finish_out_of_order() {
        let mut s = streams();
        assert_eq!(s.headers(A, false, Some(3)), Ok(Block::Request));
        assert_eq!(s.headers(B, true, None), Ok(Block::Request));
        s.sent(B, 20, true).unwrap();
        assert_eq!(s.open(), 1);
        s.sent(A, 0, true).unwrap();
        assert_eq!(s.open(), 1);
        s.data(A, 8, 3, false).unwrap();
        assert!(s.consumed(A, 8).unwrap());
        assert_eq!(s.headers(A, true, None), Ok(Block::Trailers));
        assert_eq!(s.open(), 0);
        assert!(s.headers(A, true, None).unwrap_err().is_connection());
    }

    #[test]
    fn skipped_even_idle_and_refused_ids_never_allocate() {
        let mut s = Streams::new(1, DEFAULT_WINDOW, 100).unwrap();
        for id in [StreamId::ZERO, StreamId::from_wire(2)] {
            assert!(s.headers(id, false, None).unwrap_err().is_connection());
        }
        assert!(s.data(A, 1, 1, false).unwrap_err().is_connection());
        assert!(s.reset(B).unwrap_err().is_connection());
        assert!(s.update(A, 1).unwrap_err().is_connection());
        s.headers(B, false, None).unwrap();
        assert!(s.headers(A, false, None).unwrap_err().is_connection());
        assert_eq!(
            s.headers(StreamId::MAX, false, None).unwrap_err().code,
            Code::REFUSED_STREAM
        );
        assert_eq!(s.open(), 1);
        assert!(s.reset(B).unwrap());
        assert!(!s.reset(B).unwrap());
        assert!(
            s.headers(StreamId::MAX, false, None)
                .unwrap_err()
                .is_connection()
        );
        assert_eq!(s.open(), 0);
    }

    #[test]
    fn data_padding_counts_against_both_windows_but_not_content_length() {
        let mut s = Streams::new(2, DEFAULT_WINDOW, 8).unwrap();
        s.headers(A, false, Some(3)).unwrap();
        s.data(A, 8, 3, false).unwrap();
        assert_eq!(s.data(A, 1, 0, false).unwrap_err().scope, Scope::Stream(A));
        assert!(s.reset(A).unwrap());
        assert!(!s.consumed(A, 9).unwrap());
        assert_eq!(s.receive, DEFAULT_WINDOW);
        assert!(s.consumed(A, 1).is_err());
        s.headers(B, false, Some(3)).unwrap();
        s.data(B, 8, 3, true).unwrap();
        assert!(!s.consumed(B, 8).unwrap());
        assert_eq!(
            s.data(B, 1, 1, false).unwrap_err().code,
            Code::STREAM_CLOSED
        );
    }

    #[test]
    fn one_stream_cannot_borrow_or_restore_anothers_credit() {
        let mut s = streams();
        s.headers(A, false, None).unwrap();
        s.headers(B, false, None).unwrap();
        s.data(A, 40_000, 40_000, false).unwrap();
        assert!(s.consumed(B, 1).is_err());
        assert!(s.reset(B).unwrap());
        assert!(s.consumed(B, 1).is_err());
        let next = StreamId::from_wire(5);
        s.headers(next, false, None).unwrap();
        assert_eq!(s.data(next, 25_536, 25_536, false), Err(flow_error()));
    }

    #[test]
    fn settings_debt_survives_incremental_updates() {
        let mut s = streams();
        s.headers(A, true, None).unwrap();
        s.sent(A, 500, false).unwrap();
        s.initial_window(100).unwrap();
        s.headers(B, true, None).unwrap();
        assert_eq!(s.writable(A), Some(0));
        assert_eq!(s.writable(B), Some(100));
        s.update(A, 400).unwrap();
        assert!(s.sent(A, 1, false).is_err());
        s.update(A, 1).unwrap();
        s.sent(A, 1, true).unwrap();
        assert_eq!(s.writable(A), None);
        s.sent(B, 0, true).unwrap();
        assert_eq!(s.open(), 0);
    }

    #[test]
    fn updates_and_settings_overflow_have_distinct_scopes() {
        let mut s = streams();
        s.headers(A, true, None).unwrap();
        s.headers(B, true, None).unwrap();
        s.update(B, MAX_WINDOW - DEFAULT_WINDOW).unwrap();
        assert_eq!(s.update(B, 1).unwrap_err().scope, Scope::Stream(B));
        assert_eq!(s.initial_window(DEFAULT_WINDOW + 1), Err(flow_error()));
        assert_eq!(s.writable(A), Some(DEFAULT_WINDOW));
        assert_eq!(s.update(StreamId::ZERO, MAX_WINDOW), Err(flow_error()));
        s.sent(A, DEFAULT_WINDOW, false).unwrap();
        assert_eq!(s.writable(B), Some(0));
        s.update(StreamId::ZERO, 12).unwrap();
        assert_eq!(s.writable(B), Some(12));
        assert_eq!(s.writable(A), Some(0));
    }

    #[test]
    fn request_length_and_trailers_are_checked() {
        for (length, bytes) in [(0, 1), (3, 2)] {
            let mut s = streams();
            s.headers(A, false, Some(length)).unwrap();
            assert_eq!(s.data(A, bytes, bytes, true), Err(bad_length(A)));
        }
        let mut s = streams();
        assert_eq!(s.headers(A, true, Some(1)), Err(bad_length(A)));
        s.headers(B, false, Some(1)).unwrap();
        assert_eq!(
            s.headers(B, false, None).unwrap_err().reason,
            Reason::Trailers
        );
        assert_eq!(
            s.headers(B, true, Some(0)).unwrap_err().reason,
            Reason::Trailers
        );
        assert_eq!(s.headers(B, true, None), Err(bad_length(B)));
    }
}
