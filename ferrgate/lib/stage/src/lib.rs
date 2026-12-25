//! The skeleton of a ferrgate child process (`docs/PROCESSES.md` §4-§5): what
//! every child does the same way, so a process is its [`Stage`] and nothing
//! else.
//!
//! A child sits between two sides, each a pair of `fgring`s and a control
//! channel of `ferrgate-proto` messages (the boundary agreed for TLS):
//!
//! ```text
//!   network side                    the child                   application side
//!   fg-net  ══ring in══►  [ Child<Stage> ]  ══ring out══►  fg-http
//!           ◄═ring out══                     ◄═ring in═══
//!   control: Accepted, Closed ►            ► Opened, Closed
//!            ◄ Close, Credit                ◄ Close, Credit
//! ```
//!
//! `fg-tls` is a [`Stage`]: ciphertext records from the network side in,
//! plaintext records to the application side out, and back; [`Cleartext`] is
//! the stage of a cleartext listener, passing bytes as they are, and the
//! reference a TLS stage is tested against.
//!
//! [`Child`] does the rest, sans-IO, so the host drives every state:
//!
//! * **The supervisor's control**: READY once started, PONG for each PING
//!   (the watchdog of `docs/PROCESSES.md` §5.2), and a STOP's drain.
//! * **The rings**: every record read from a side is handed to the stage;
//!   every record the stage writes goes to its ring, and waits in a bounded
//!   queue while the ring is full, so a slow peer slows its own side and
//!   never grows memory past [`MOST_QUEUED`]; past it the connection is
//!   reset rather than buffered.
//! * **A hostile peer**: a ring a peer corrupts (`ferrgate_ring::Corrupt`)
//!   ends that side, and every connection with it.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![deny(clippy::arithmetic_side_effects)]

extern crate alloc;

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use ferrgate_proto::{Alpn, Message, Name, Why};
use ferrgate_ring::{Kind, MOST_PAYLOAD, Memory, Reader, Writer};

/// The most bytes waiting for one side's full ring before connections are
/// reset: 256 KiB.
pub const MOST_QUEUED: usize = 262_144;

/// One record, as a stage sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Record<'a> {
    /// The connection.
    pub connection: u32,
    /// What it is.
    pub kind: Kind,
    /// Its bytes: empty for an end or a reset.
    pub payload: &'a [u8],
}

/// What a stage says back: records and control messages for each side.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Out {
    /// Records for the network side's outgoing ring.
    pub to_network: Vec<(u32, Kind, Vec<u8>)>,
    /// Records for the application side's outgoing ring.
    pub to_application: Vec<(u32, Kind, Vec<u8>)>,
    /// Control messages for the network side.
    pub control_to_network: Vec<Message>,
    /// Control messages for the application side.
    pub control_to_application: Vec<Message>,
}

impl Out {
    /// Bytes for the network side, cut into records.
    pub fn network(&mut self, connection: u32, bytes: &[u8]) {
        for chunk in bytes.chunks(MOST_PAYLOAD) {
            self.to_network
                .push((connection, Kind::Data, chunk.to_vec()));
        }
    }

    /// Bytes for the application side, cut into records.
    pub fn application(&mut self, connection: u32, bytes: &[u8]) {
        for chunk in bytes.chunks(MOST_PAYLOAD) {
            self.to_application
                .push((connection, Kind::Data, chunk.to_vec()));
        }
    }
}

/// What a child does with the bytes of its connections: `fg-tls`'s TLS, or
/// [`Cleartext`].
pub trait Stage {
    /// The network side accepted `accepted` (a [`Message::Accepted`]).
    fn accepted(&mut self, accepted: &Message, out: &mut Out);
    /// A record from the network side.
    fn network_record(&mut self, record: Record<'_>, out: &mut Out);
    /// A record from the application side.
    fn application_record(&mut self, record: Record<'_>, out: &mut Out);
    /// A connection ended on either side, or was reset by the child: forget
    /// it.
    fn forget(&mut self, connection: u32);

    /// The time is `now_ms` (monotonic): a stage with deadlines acts on them.
    fn tick(&mut self, now_ms: u64, out: &mut Out) {
        let _ = (now_ms, out);
    }
}

/// The stage of a cleartext listener: bytes pass as they are, and the
/// application side is told the connection is not TLS.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Cleartext;

impl Stage for Cleartext {
    fn accepted(&mut self, accepted: &Message, out: &mut Out) {
        if let Message::Accepted {
            connection,
            listener,
            peer,
            ..
        } = *accepted
        {
            out.control_to_application.push(Message::Opened {
                connection,
                listener,
                peer,
                tls: false,
                alpn: Alpn::None,
                sni: Name::EMPTY,
            });
        }
    }

    fn network_record(&mut self, record: Record<'_>, out: &mut Out) {
        out.to_application
            .push((record.connection, record.kind, record.payload.to_vec()));
    }

    fn application_record(&mut self, record: Record<'_>, out: &mut Out) {
        out.to_network
            .push((record.connection, record.kind, record.payload.to_vec()));
    }

    fn forget(&mut self, _connection: u32) {}
}

/// One side's two rings, as the child holds them.
#[derive(Debug)]
pub struct Side {
    /// The ring the peer writes and the child reads.
    pub incoming: Reader,
    /// The ring the child writes and the peer reads.
    pub outgoing: Writer,
    /// Records waiting for room in `outgoing`.
    queue: VecDeque<(u32, Kind, Vec<u8>)>,
    /// Bytes in `queue`.
    queued: usize,
    /// Whether the side is given up.
    dead: bool,
}

impl Side {
    /// A side of these two rings.
    #[must_use]
    pub const fn new(incoming: Reader, outgoing: Writer) -> Side {
        Side {
            incoming,
            outgoing,
            queue: VecDeque::new(),
            queued: 0,
            dead: false,
        }
    }

    /// Whether the side was given up, its peer having corrupted a ring.
    #[must_use]
    pub const fn dead(&self) -> bool {
        self.dead
    }

    /// Queue records, resetting the connections past the bound: answers the
    /// connections reset.
    fn queue(&mut self, records: Vec<(u32, Kind, Vec<u8>)>) -> Vec<u32> {
        let mut reset = Vec::new();
        for (connection, kind, payload) in records {
            if reset.contains(&connection) {
                continue;
            }
            let size = payload.len();
            if self.queued.saturating_add(size) > MOST_QUEUED {
                // Past the bound: what this connection had waiting goes, and
                // a reset takes its place.
                self.queue.retain(|(waiting, _, _)| *waiting != connection);
                self.queued = self.queue.iter().fold(0_usize, |sum, (_, _, payload)| {
                    sum.saturating_add(payload.len())
                });
                self.queue.push_back((connection, Kind::Reset, Vec::new()));
                reset.push(connection);
                continue;
            }
            self.queued = self.queued.saturating_add(size);
            self.queue.push_back((connection, kind, payload));
        }
        reset
    }

    /// Write what is queued while the ring has room.
    fn flush<M: Memory>(&mut self, memory: &mut M) {
        while let Some((connection, kind, payload)) = self.queue.front() {
            match self.outgoing.send(memory, *connection, *kind, payload) {
                Ok(true) => {
                    self.queued = self.queued.saturating_sub(payload.len());
                    self.queue.pop_front();
                }
                Ok(false) => return,
                Err(_) => {
                    self.dead = true;
                    self.queue.clear();
                    self.queued = 0;
                    return;
                }
            }
        }
    }
}

/// The four rings' memories: what the child reads from and writes to on
/// each side.
#[derive(Debug)]
pub struct Rings<M> {
    /// The network side's ring to the child.
    pub network_in: M,
    /// The child's ring to the network side.
    pub network_out: M,
    /// The application side's ring to the child.
    pub application_in: M,
    /// The child's ring to the application side.
    pub application_out: M,
}

/// Where a child is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Life {
    /// Built; READY not said.
    Starting,
    /// READY said; working.
    Ready,
    /// Asked to stop: no new connection, the old ones drained.
    Stopping,
}

/// A child: its stage, its two sides, and its life.
#[derive(Debug)]
pub struct Child<S: Stage> {
    stage: S,
    network: Side,
    application: Side,
    life: Life,
    /// Records the last read took.
    taken: usize,
    /// How far each ring was written at the last [`Child::look`].
    seen: [u64; 2],
    /// Whether the last read took records from a ring that was full.
    freed: bool,
}

impl<S: Stage> Child<S> {
    /// A child running `stage` between its two sides.
    pub const fn new(stage: S, network: Side, application: Side) -> Child<S> {
        Child {
            stage,
            network,
            application,
            life: Life::Starting,
            taken: 0,
            seen: [u64::MAX; 2],
            freed: false,
        }
    }

    /// Whether records wait for room in a peer's ring: the owner then wakes
    /// soon to flush them, as a reader rings no bell when it frees room.
    #[must_use]
    pub fn waiting(&self) -> bool {
        self.network.queued > 0 || self.application.queued > 0
    }

    /// Whether the last [`Child::read`] took records from a ring that was
    /// full: its writer may wait for room, and is rung.
    #[must_use]
    pub const fn freed(&self) -> bool {
        self.freed
    }

    /// How many records the last [`Child::read`] took, both sides.
    #[must_use]
    pub const fn taken(&self) -> usize {
        self.taken
    }

    /// Its stage.
    pub const fn stage(&self) -> &S {
        &self.stage
    }

    /// Its stage, to change.
    pub const fn stage_mut(&mut self) -> &mut S {
        &mut self.stage
    }

    /// Where it is.
    pub const fn life(&self) -> Life {
        self.life
    }

    /// Started: READY to the supervisor.
    pub fn started(&mut self) -> Message {
        self.life = Life::Ready;
        Message::Ready
    }

    /// A message from the supervisor, and the answer: PONG for PING;
    /// anything else is not the supervisor's to send, and gets no answer.
    pub fn supervisor_said(&mut self, message: &Message) -> Option<Message> {
        match *message {
            Message::Ping { nonce } => Some(Message::Pong { nonce }),
            _ => None,
        }
    }

    /// A control message from the network side.
    pub fn network_control(&mut self, message: &Message) -> Out {
        let mut out = Out::default();
        match *message {
            Message::Accepted { connection, .. } => {
                if self.life == Life::Stopping {
                    out.control_to_network.push(Message::Close {
                        connection,
                        graceful: false,
                    });
                } else {
                    self.stage.accepted(message, &mut out);
                }
            }
            Message::Closed { connection, why } => {
                self.stage.forget(connection);
                out.control_to_application
                    .push(Message::Closed { connection, why });
            }
            _ => {}
        }
        out
    }

    /// A control message from the application side.
    pub fn application_control(&mut self, message: &Message) -> Out {
        let mut out = Out::default();
        match *message {
            Message::Close {
                connection,
                graceful,
            } => {
                out.control_to_network.push(Message::Close {
                    connection,
                    graceful,
                });
            }
            Message::Closed { connection, why } => {
                self.stage.forget(connection);
                out.control_to_network
                    .push(Message::Closed { connection, why });
            }
            _ => {}
        }
        out
    }

    /// Asked to stop: take no new connection.
    pub fn stop(&mut self) {
        self.life = Life::Stopping;
    }

    /// One turn over the rings: read every record each side has (at most
    /// `budget` a side, the fairness of `docs/PROCESSES.md` §6.2), hand each
    /// to the stage, and write what it said, queued where a ring is full.
    /// Answers the control messages the turn earned, and the connections it
    /// reset.
    pub fn turn<M: Memory>(&mut self, rings: &mut Rings<M>, budget: usize) -> Out {
        let out = self.read(rings, budget);
        self.flush(rings);
        out
    }

    /// Before the control messages are read: what is in the rings now is all
    /// the next [`Child::read`] takes, since a record written later may be of a
    /// connection whose `Accepted` is not read yet.
    pub fn look<M: Memory>(&mut self, rings: &Rings<M>) {
        let written = |side: &Side, memory: &M| side.incoming.written(memory).unwrap_or(u64::MAX);
        self.seen = [
            written(&self.network, &rings.network_in),
            written(&self.application, &rings.application_in),
        ];
    }

    /// The first half of [`Child::turn`]: read and queue, write nothing to
    /// the rings. A process sends the control messages this answers (an
    /// `Opened` above all) before it calls [`Child::flush`], so the peer
    /// hears of a connection before any of its records.
    pub fn read<M: Memory>(&mut self, rings: &mut Rings<M>, budget: usize) -> Out {
        let mut out = Out::default();
        let mut buffer = [0_u8; MOST_PAYLOAD];
        self.taken = 0;
        let [seen_network, seen_application] = core::mem::replace(&mut self.seen, [u64::MAX; 2]);
        let network_pressed = self
            .network
            .incoming
            .pressed(&rings.network_in)
            .unwrap_or(false);
        let application_pressed = self
            .application
            .incoming
            .pressed(&rings.application_in)
            .unwrap_or(false);
        for _ in 0..budget {
            if self.network.dead {
                break;
            }
            match self.network.incoming.receive_until(
                &mut rings.network_in,
                &mut buffer,
                seen_network,
            ) {
                Ok(Some(received)) => {
                    let record = Record {
                        connection: received.connection,
                        kind: received.kind,
                        payload: buffer.get(..received.length).unwrap_or(&[]),
                    };
                    self.stage.network_record(record, &mut out);
                    self.taken = self.taken.saturating_add(1);
                }
                Ok(None) => break,
                Err(_) => self.network.dead = true,
            }
        }
        for _ in 0..budget {
            if self.application.dead {
                break;
            }
            match self.application.incoming.receive_until(
                &mut rings.application_in,
                &mut buffer,
                seen_application,
            ) {
                Ok(Some(received)) => {
                    let record = Record {
                        connection: received.connection,
                        kind: received.kind,
                        payload: buffer.get(..received.length).unwrap_or(&[]),
                    };
                    self.stage.application_record(record, &mut out);
                    self.taken = self.taken.saturating_add(1);
                }
                Ok(None) => break,
                Err(_) => self.application.dead = true,
            }
        }
        self.freed = self.taken > 0 && (network_pressed || application_pressed);
        self.settle(&mut out);
        out
    }

    /// The time is `now_ms`: the stage's deadlines, their records queued
    /// as a read's are.
    pub fn tick(&mut self, now_ms: u64) -> Out {
        let mut out = Out::default();
        self.stage.tick(now_ms, &mut out);
        self.settle(&mut out);
        out
    }

    /// Queue `out`'s records on their sides; a connection a side cannot
    /// take is forgotten and its peer told.
    fn settle(&mut self, out: &mut Out) {
        let to_network = core::mem::take(&mut out.to_network);
        for connection in self.network.queue(to_network) {
            self.stage.forget(connection);
            out.control_to_application.push(Message::Closed {
                connection,
                why: Why::Reset,
            });
        }
        let to_application = core::mem::take(&mut out.to_application);
        for connection in self.application.queue(to_application) {
            self.stage.forget(connection);
            out.control_to_network.push(Message::Close {
                connection,
                graceful: false,
            });
        }
    }

    /// The second half of [`Child::turn`]: write what is queued while the
    /// rings have room.
    pub fn flush<M: Memory>(&mut self, rings: &mut Rings<M>) {
        self.network.flush(&mut rings.network_out);
        self.application.flush(&mut rings.application_out);
    }

    /// Whether a side was given up.
    pub const fn sides_dead(&self) -> (bool, bool) {
        (self.network.dead, self.application.dead)
    }
}

#[cfg(test)]
mod tests;
