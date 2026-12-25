//! One TLS connection, sans-IO: what `fg-tls`'s event loop drives for each
//! connection `fg-net` hands it (PROCESSES.md §4.2).
//!
//! The boundary, both ways:
//!
//! * from `fg-net`: [`TlsConnection::receive`] with the ciphertext that
//!   arrived; to `fg-net`: [`TlsConnection::take_outgoing`], the ciphertext
//!   to send;
//! * to `fg-http`: [`TlsConnection::take_plaintext`], the bytes the client
//!   sent, once the handshake is done, with [`TlsConnection::server_name`]
//!   and [`TlsConnection::alpn`] to route by; from `fg-http`:
//!   [`TlsConnection::send`] and [`TlsConnection::close`].
//!
//! Every buffer is bounded: [`MAX_INCOMING`] of ciphertext not yet read,
//! [`MAX_SEND_QUEUE`] of plaintext not yet encrypted. Past either, the call
//! is refused and the caller stops reading (credits, PROCESSES.md §4.3).

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use rustls::server::{ServerConnectionData, UnbufferedServerConnection};
use rustls::unbuffered::{
    ConnectionState, EncodeError, EncryptError, InsufficientSizeError, ReadTraffic,
    UnbufferedStatus, WriteTraffic,
};
use rustls::{NamedGroup, ServerConfig};

use crate::hello::{self, Peek};

/// The most ciphertext held unread: two records of the largest size with
/// their headers and expansion.
pub const MAX_INCOMING: usize = 2 * (hello::HEADER + hello::MAX_RECORD + 256);

/// The most plaintext held before the handshake ends or encryption catches
/// up.
pub const MAX_SEND_QUEUE: usize = 64 * 1024;

/// The most plaintext received and not yet taken by the HTTP side.
pub const MAX_PLAINTEXT: usize = 64 * 1024;

/// Where a connection stands.
#[derive(Debug, Clone, PartialEq)]
pub enum Phase {
    /// The handshake is under way.
    Handshaking,
    /// The handshake is done: data flows both ways.
    Open,
    /// The client sent close_notify; we may still send.
    PeerClosed,
    /// Both sides closed.
    Closed,
    /// Refused or failed: the reason. Any alert is in the outgoing bytes.
    Failed(Failure),
}

/// Why a connection ended badly.
#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    /// The first record was refused by our own look at it.
    Hello(&'static str),
    /// rustls refused the peer or failed: its error.
    Tls(rustls::Error),
    /// The peer sent more than the bounds allow before we read it.
    Overflow,
}

/// One server connection.
pub struct TlsConnection {
    /// rustls's state.
    conn: UnbufferedServerConnection,
    /// Ciphertext received and not yet consumed.
    incoming: Vec<u8>,
    /// Ciphertext to send.
    outgoing: Vec<u8>,
    /// Plaintext received, for the HTTP side.
    plaintext: Vec<u8>,
    /// Plaintext to send once it may be.
    send_queue: Vec<u8>,
    /// Whether the HTTP side asked to close.
    close_wanted: bool,
    /// Whether our close_notify is queued.
    close_sent: bool,
    /// The server name from our own look at the ClientHello.
    server_name: Option<String>,
    /// Whether the first record has been looked at.
    peeked: bool,
    /// Where it stands.
    phase: Phase,
}

impl core::fmt::Debug for TlsConnection {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("TlsConnection")
            .field("phase", &self.phase)
            .field("server_name", &self.server_name)
            .finish_non_exhaustive()
    }
}

impl TlsConnection {
    /// A new connection under `config`.
    ///
    /// # Errors
    ///
    /// rustls's, if it refuses the configuration.
    pub fn new(config: Arc<ServerConfig>) -> Result<Self, rustls::Error> {
        Ok(Self {
            conn: UnbufferedServerConnection::new(config)?,
            incoming: Vec::new(),
            outgoing: Vec::new(),
            plaintext: Vec::new(),
            send_queue: Vec::new(),
            close_wanted: false,
            close_sent: false,
            server_name: None,
            peeked: false,
            phase: Phase::Handshaking,
        })
    }

    /// Where the connection stands.
    #[must_use]
    pub const fn phase(&self) -> &Phase {
        &self.phase
    }

    /// The server name the client asked for (lowercase), once its
    /// ClientHello has been read.
    #[must_use]
    pub fn server_name(&self) -> Option<&str> {
        self.server_name.as_deref()
    }

    /// The application protocol agreed, once the handshake is done.
    #[must_use]
    pub fn alpn(&self) -> Option<&[u8]> {
        self.conn.alpn_protocol()
    }

    /// The key exchange group agreed: always `X25519MLKEM768` (D-4).
    #[must_use]
    pub fn key_exchange_group(&self) -> Option<NamedGroup> {
        self.conn
            .negotiated_key_exchange_group()
            .map(|group| group.name())
    }

    /// The cipher suite agreed.
    #[must_use]
    pub fn cipher_suite(&self) -> Option<rustls::CipherSuite> {
        self.conn
            .negotiated_cipher_suite()
            .map(|suite| suite.suite())
    }

    /// Whether the client came back to an earlier session.
    #[must_use]
    pub fn resumed(&self) -> bool {
        self.conn.handshake_kind() == Some(rustls::HandshakeKind::Resumed)
    }

    /// Ciphertext from the client.
    pub fn receive(&mut self, ciphertext: &[u8]) {
        if self.is_over() {
            return;
        }
        if self.incoming.len() + ciphertext.len() > MAX_INCOMING {
            self.phase = Phase::Failed(Failure::Overflow);
            return;
        }
        self.incoming.extend_from_slice(ciphertext);
        if !self.peeked {
            match hello::peek(&self.incoming) {
                Peek::NeedMore => return,
                Peek::Refused(why) => {
                    self.phase = Phase::Failed(Failure::Hello(why));
                    return;
                }
                Peek::Hello { server_name } => {
                    self.server_name = server_name;
                    self.peeked = true;
                }
            }
        }
        self.drive();
    }

    /// Plaintext for the client, encrypted as soon as the handshake allows.
    ///
    /// # Errors
    ///
    /// [`Full`] when the queue would pass [`MAX_SEND_QUEUE`],
    /// or the connection is over: nothing is queued.
    pub fn send(&mut self, plaintext: &[u8]) -> Result<(), Full> {
        if self.is_over() || self.close_wanted {
            return Err(Full);
        }
        if self.send_queue.len() + plaintext.len() > MAX_SEND_QUEUE {
            return Err(Full);
        }
        self.send_queue.extend_from_slice(plaintext);
        self.drive();
        Ok(())
    }

    /// Close: what is queued is sent, then close_notify.
    pub fn close(&mut self) {
        self.close_wanted = true;
        self.drive();
    }

    /// The ciphertext to send to the client, taken.
    pub fn take_outgoing(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.outgoing)
    }

    /// The plaintext the client sent, taken.
    pub fn take_plaintext(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.plaintext)
    }

    /// Whether the connection has ended, well or badly.
    #[must_use]
    pub const fn is_over(&self) -> bool {
        matches!(self.phase, Phase::Closed | Phase::Failed(_))
    }

    /// Run rustls until it needs more from either side.
    fn drive(&mut self) {
        // A failed connection is driven once more, to encode its alert.
        let mut flushing = false;
        loop {
            let Self {
                conn,
                incoming,
                outgoing,
                plaintext,
                send_queue,
                close_wanted,
                close_sent,
                phase,
                ..
            } = &mut *self;
            let UnbufferedStatus { mut discard, state } = conn.process_tls_records(incoming);
            let mut again = true;
            match state {
                Ok(ConnectionState::EncodeTlsData(mut encode)) => {
                    encode_into(outgoing, |buffer| encode.encode(buffer));
                }
                Ok(ConnectionState::TransmitTlsData(transmit)) => {
                    // The bytes are already in `outgoing` for the caller.
                    transmit.done();
                }
                Ok(ConnectionState::BlockedHandshake) => again = false,
                Ok(ConnectionState::ReadTraffic(mut read)) => {
                    match read_records(&mut read, plaintext) {
                        Ok(read_discard) => discard += read_discard,
                        Err((read_discard, Failure::Overflow)) => {
                            discard += read_discard;
                            *phase = Phase::Failed(Failure::Overflow);
                            again = false;
                        }
                        Err((read_discard, failure)) => {
                            discard += read_discard;
                            *phase = Phase::Failed(failure);
                            flushing = true;
                        }
                    }
                }
                Ok(ConnectionState::WriteTraffic(mut write)) => {
                    if *phase == Phase::Handshaking {
                        *phase = Phase::Open;
                    }
                    write_pending(&mut write, send_queue, outgoing);
                    if *close_wanted && !*close_sent {
                        *close_sent = true;
                        write_close(&mut write, outgoing);
                    }
                    again = false;
                }
                Ok(ConnectionState::PeerClosed) => *phase = Phase::PeerClosed,
                Ok(ConnectionState::Closed) => {
                    *phase = Phase::Closed;
                    again = false;
                }
                // 0-RTT is off (max_early_data_size 0): never reached.
                Ok(_) => {
                    *phase = Phase::Failed(Failure::Tls(rustls::Error::General(
                        "unexpected early data".into(),
                    )));
                    again = false;
                }
                Err(error) => {
                    let first = !matches!(phase, Phase::Failed(_));
                    if first {
                        *phase = Phase::Failed(Failure::Tls(error));
                    }
                    // Once more, to encode the alert rustls queued; then stop.
                    again = first && !flushing;
                    flushing = true;
                }
            }
            let discard = discard.min(incoming.len());
            let _ = incoming.drain(..discard);
            if !again {
                break;
            }
        }
    }
}

/// Every application data record `read` holds into `plaintext`: the bytes
/// to discard, and on failure why.
fn read_records(
    read: &mut ReadTraffic<'_, '_, ServerConnectionData>,
    plaintext: &mut Vec<u8>,
) -> Result<usize, (usize, Failure)> {
    let mut discard = 0;
    while let Some(record) = read.next_record() {
        let record = record.map_err(|error| (discard, Failure::Tls(error)))?;
        discard += record.discard;
        if plaintext.len() + record.payload.len() > MAX_PLAINTEXT {
            return Err((discard, Failure::Overflow));
        }
        plaintext.extend_from_slice(record.payload);
    }
    Ok(discard)
}

/// Encrypt the queued plaintext into `outgoing`, a record at most per
/// 2^14 bytes.
fn write_pending(
    write: &mut WriteTraffic<'_, ServerConnectionData>,
    send_queue: &mut Vec<u8>,
    outgoing: &mut Vec<u8>,
) {
    let data = core::mem::take(send_queue);
    for chunk in data.chunks(hello::MAX_RECORD) {
        encode_into(outgoing, |buffer| {
            write.encrypt(chunk, buffer).map_err(encrypt_to_encode)
        });
    }
}

/// Our close_notify into `outgoing`.
fn write_close(write: &mut WriteTraffic<'_, ServerConnectionData>, outgoing: &mut Vec<u8>) {
    encode_into(outgoing, |buffer| {
        write.queue_close_notify(buffer).map_err(encrypt_to_encode)
    });
}

/// The send queue is full, or the connection is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Full;

/// Encryption's size error as encoding's, to share [`encode_into`].
fn encrypt_to_encode(error: EncryptError) -> EncodeError {
    match error {
        EncryptError::InsufficientSize(size) => EncodeError::InsufficientSize(size),
        // Exhausted keys: nothing more is written.
        EncryptError::EncryptExhausted => EncodeError::AlreadyEncoded,
    }
}

/// Append what `write` writes to `outgoing`, growing the space it gets until
/// it fits.
fn encode_into(
    outgoing: &mut Vec<u8>,
    mut write: impl FnMut(&mut [u8]) -> Result<usize, EncodeError>,
) {
    let mut space = 4096;
    loop {
        let start = outgoing.len();
        outgoing.resize(start + space, 0);
        let result = write(outgoing.get_mut(start..).unwrap_or_default());
        match result {
            Ok(written) => {
                outgoing.truncate(start + written);
                return;
            }
            Err(EncodeError::InsufficientSize(InsufficientSizeError { required_size })) => {
                outgoing.truncate(start);
                if required_size <= space {
                    return;
                }
                space = required_size;
            }
            Err(EncodeError::AlreadyEncoded) => {
                outgoing.truncate(start);
                return;
            }
        }
    }
}
