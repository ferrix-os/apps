//! `fgring` (`docs/PROCESSES.md` §4.3): byte streams between two of ferrgate's
//! processes (ciphertext between `fg-net` and `fg-tls`, plaintext between
//! `fg-tls` and `fg-http`, bodies between `fg-http` and `fg-files`) through a
//! single-producer, single-consumer ring in shared memory, with the net
//! ring's discipline (Ferrix's `docs/NET-RING.md` §3-§5):
//!
//! * each side keeps its own index privately and publishes it; the peer's
//!   index is read once per operation and checked (never behind, never more
//!   than a ring ahead) before anything is read or written by it;
//! * a record's header and payload are **copied out before they are
//!   checked**: the peer can change shared memory at any moment, so nothing
//!   is decided on bytes still in it;
//! * a record is a connection id, a kind and a length, padded to eight
//!   bytes, so one ring carries many connections, and the records of one
//!   connection keep their order with its end;
//! * how much of the ring one connection may hold is the reader's to grant
//!   ([`Credits`]), so one stalled connection cannot fill it for the others.
//!
//! The memory is a [`Memory`]: a mapped VMO in a process, a `Vec` in the
//! host's tests. The ring is made by its reader and the writer holds it with
//! `VMO_HOLD` (BTRFSD BD.2); the doorbells are the processes' business.
//!
//! The layout, little-endian:
//!
//! ```text
//! 0   "FGRING01"             8 bytes
//! 8   capacity               u64, a power of two, the data area's size
//! 16  written                u64, the writer's index: bytes ever written
//! 24  read                   u64, the reader's index: bytes ever read
//! 32  (reserved)             32 bytes
//! 64  data                   capacity bytes
//! record: connection u32, kind u8, 0 u8, length u16, payload, padding to 8
//! datagram payload: endpoint (family u8, address, port u16), datagram
//! ```
//!
//! A [`Kind::Datagram`] record carries one UDP datagram and its peer (the
//! source of one received, the destination of one to send), for `fg-quic`
//! (PROCESSES.md §5.3): its payload begins with the encoded [`Endpoint`] and
//! the rest is the datagram. **Datagram records are never merged or split**:
//! one record is one UDP datagram, its boundaries kept from the socket to the
//! peer and back, unlike [`Kind::Data`], whose records are pieces of a byte
//! stream any process may cut or join. A datagram whose payload with its
//! endpoint would exceed [`MOST_PAYLOAD`] is refused at write, never cut.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![deny(clippy::arithmetic_side_effects)]

use core::fmt;
use core::sync::atomic::{AtomicU64, Ordering};

/// The magic a ring begins with.
pub const MAGIC: &[u8; 8] = b"FGRING01";
/// The header's size.
pub const HEADER: usize = 64;
/// A record header's size.
pub const RECORD: usize = 8;
/// The longest payload of one record.
pub const MOST_PAYLOAD: usize = 16_384;
/// The room a writer needs for the largest record and its header: less
/// left and the ring is pressed ([`Reader::pressed`]).
pub const SLACK: usize = MOST_PAYLOAD + 64;

/// The smallest capacity.
pub const SMALLEST: usize = 4096;
/// The largest capacity.
pub const LARGEST: usize = 16_777_216;

/// Where the writer's index lives.
const WRITTEN: usize = 16;
/// Where the reader's index lives.
const READ: usize = 24;

/// Shared memory, as a ring sees it: bytes it reads and writes, which the
/// peer may change at any moment.
pub trait Memory {
    /// Its size in bytes.
    fn size(&self) -> usize;
    /// Copy `into.len()` bytes from `at` out; nothing outside it is read.
    fn read(&self, at: usize, into: &mut [u8]);
    /// Copy `bytes` in at `at`; nothing outside it is written.
    fn write(&mut self, at: usize, bytes: &[u8]);
    /// An index at `at` (eight-aligned), read whole, and every write the
    /// peer made before publishing it visible after (acquire).
    fn load_index(&self, at: usize) -> u64;
    /// Publish an index at `at` (eight-aligned), whole, every write before it
    /// visible to a peer that loads it (release).
    fn store_index(&mut self, at: usize, value: u64);
}

/// A mutable byte slice as [`Memory`]: a ring over bytes the caller owns.
#[derive(Debug)]
pub struct Bytes<'a>(pub &'a mut [u8]);

impl Memory for Bytes<'_> {
    fn size(&self) -> usize {
        self.0.len()
    }

    fn read(&self, at: usize, into: &mut [u8]) {
        let end = at.saturating_add(into.len());
        if let Some(from) = self.0.get(at..end) {
            into.copy_from_slice(from);
        }
    }

    fn write(&mut self, at: usize, bytes: &[u8]) {
        let end = at.saturating_add(bytes.len());
        if let Some(into) = self.0.get_mut(at..end) {
            into.copy_from_slice(bytes);
        }
    }

    fn load_index(&self, at: usize) -> u64 {
        let mut bytes = [0; 8];
        self.read(at, &mut bytes);
        u64::from_le_bytes(bytes)
    }

    fn store_index(&mut self, at: usize, value: u64) {
        self.write(at, &value.to_le_bytes());
    }
}

/// Shared memory as words: what a mapped VMO is between two processes. Every
/// access is atomic, so a peer writing at the same time is a value read,
/// never undefined behaviour; the indices are whole words, published with
/// release and read with acquire, so a record is visible before its index
/// says so. Records are eight-aligned and whole words apart, so a byte write
/// that reads and writes back its word touches only its own side's bytes.
#[derive(Debug, Clone, Copy)]
pub struct Shared<'a>(pub &'a [AtomicU64]);

impl Shared<'_> {
    /// The word holding byte `at`, and the byte's place in it.
    fn word(&self, at: usize) -> Option<(&AtomicU64, usize)> {
        let word = self.0.get(at.checked_div(8)?)?;
        Some((word, at.checked_rem(8)?))
    }
}

impl Memory for Shared<'_> {
    fn size(&self) -> usize {
        self.0.len().saturating_mul(8)
    }

    fn read(&self, at: usize, into: &mut [u8]) {
        for (offset, slot) in into.iter_mut().enumerate() {
            if let Some((word, place)) = self.word(at.saturating_add(offset)) {
                let bytes = word.load(Ordering::Relaxed).to_le_bytes();
                *slot = bytes.get(place).copied().unwrap_or(0);
            }
        }
    }

    fn write(&mut self, at: usize, bytes: &[u8]) {
        for (offset, &byte) in bytes.iter().enumerate() {
            if let Some((word, place)) = self.word(at.saturating_add(offset)) {
                let mut value = word.load(Ordering::Relaxed).to_le_bytes();
                if let Some(slot) = value.get_mut(place) {
                    *slot = byte;
                }
                word.store(u64::from_le_bytes(value), Ordering::Relaxed);
            }
        }
    }

    fn load_index(&self, at: usize) -> u64 {
        match self.word(at) {
            Some((word, 0)) => word.load(Ordering::Acquire),
            _ => 0,
        }
    }

    fn store_index(&mut self, at: usize, value: u64) {
        if let Some((word, 0)) = self.word(at) {
            word.store(value, Ordering::Release);
        }
    }
}

/// What a record is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Stream bytes of the connection.
    Data,
    /// The writer's side of the connection ended cleanly: no more data.
    End,
    /// The connection is to be dropped at once.
    Reset,
    /// One UDP datagram, its payload an encoded [`Endpoint`] and the
    /// datagram ([`encode_datagram`], [`decode_datagram`]). Never merged with
    /// another, never split. A stream's connection refuses it.
    Datagram,
}

impl Kind {
    const fn code(self) -> u8 {
        match self {
            Kind::Data => 1,
            Kind::End => 2,
            Kind::Reset => 3,
            Kind::Datagram => 4,
        }
    }

    const fn of(code: u8) -> Option<Kind> {
        match code {
            1 => Some(Kind::Data),
            2 => Some(Kind::End),
            3 => Some(Kind::Reset),
            4 => Some(Kind::Datagram),
            _ => None,
        }
    }
}

/// Why a ring is given up: the peer broke the protocol, and the connections
/// on it are dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Corrupt {
    /// The header is not a ring's, or the capacity is not a power of two
    /// within bounds, or the memory is smaller than it says.
    Header,
    /// The peer's index is behind ours or more than a ring ahead.
    Index,
    /// A record's kind is unknown, its padding not zero, its length over the
    /// limit or past what was written, an end with a payload, or a datagram
    /// whose endpoint does not decode.
    Record,
}

impl fmt::Display for Corrupt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Corrupt::Header => "ring header bad",
            Corrupt::Index => "ring index bad",
            Corrupt::Record => "ring record bad",
        })
    }
}

/// A UDP peer: an IPv4 or IPv6 address and a port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endpoint {
    /// IPv4: the address in network order.
    V4 {
        /// The address, as on the wire.
        address: [u8; 4],
        /// The port.
        port: u16,
    },
    /// IPv6: the address in network order.
    V6 {
        /// The address, as on the wire.
        address: [u8; 16],
        /// The port.
        port: u16,
    },
}

/// An IPv4 endpoint's family byte.
const FAMILY_V4: u8 = 4;
/// An IPv6 endpoint's family byte.
const FAMILY_V6: u8 = 6;
/// An encoded IPv4 endpoint's size: family, address, port.
pub const ENDPOINT_V4: usize = 7;
/// An encoded IPv6 endpoint's size: family, address, port.
pub const ENDPOINT_V6: usize = 19;

impl Endpoint {
    /// Its encoded size.
    #[must_use]
    pub const fn encoded_len(&self) -> usize {
        match self {
            Endpoint::V4 { .. } => ENDPOINT_V4,
            Endpoint::V6 { .. } => ENDPOINT_V6,
        }
    }

    /// The longest datagram a record can carry to or from this endpoint.
    #[must_use]
    pub const fn most_datagram(&self) -> usize {
        MOST_PAYLOAD.saturating_sub(self.encoded_len())
    }

    /// Whether it can be a datagram's peer: not port 0, not the unspecified
    /// address.
    fn usable(&self) -> bool {
        match self {
            Endpoint::V4 { address, port } => *port != 0 && *address != [0; 4],
            Endpoint::V6 { address, port } => *port != 0 && *address != [0; 16],
        }
    }

    /// The encoding: family (4 or 6), address in network order, port
    /// little-endian. `into` holds at least [`ENDPOINT_V6`] bytes.
    fn encode(&self, into: &mut [u8; ENDPOINT_V6]) -> usize {
        let (family, address, port): (u8, &[u8], u16) = match self {
            Endpoint::V4 { address, port } => (FAMILY_V4, address, *port),
            Endpoint::V6 { address, port } => (FAMILY_V6, address, *port),
        };
        let mut at = 0;
        for byte in core::iter::once(family)
            .chain(address.iter().copied())
            .chain(port.to_le_bytes())
        {
            if let Some(slot) = into.get_mut(at) {
                *slot = byte;
            }
            at = at.saturating_add(1);
        }
        at
    }

    /// The endpoint at the front of `bytes`, and what follows it.
    fn decode(bytes: &[u8]) -> Result<(Endpoint, &[u8]), Corrupt> {
        let (&family, rest) = bytes.split_first().ok_or(Corrupt::Record)?;
        let endpoint = match family {
            FAMILY_V4 => {
                let (address, rest) = rest.split_first_chunk::<4>().ok_or(Corrupt::Record)?;
                let (port, rest) = rest.split_first_chunk::<2>().ok_or(Corrupt::Record)?;
                let endpoint = Endpoint::V4 {
                    address: *address,
                    port: u16::from_le_bytes(*port),
                };
                (endpoint, rest)
            }
            FAMILY_V6 => {
                let (address, rest) = rest.split_first_chunk::<16>().ok_or(Corrupt::Record)?;
                let (port, rest) = rest.split_first_chunk::<2>().ok_or(Corrupt::Record)?;
                let endpoint = Endpoint::V6 {
                    address: *address,
                    port: u16::from_le_bytes(*port),
                };
                (endpoint, rest)
            }
            _ => return Err(Corrupt::Record),
        };
        if !endpoint.0.usable() {
            return Err(Corrupt::Record);
        }
        Ok(endpoint)
    }
}

/// A [`Kind::Datagram`] record's payload for `datagram` and its peer
/// `endpoint`, into the front of `into`: its length.
///
/// # Errors
///
/// [`Corrupt::Record`] for an endpoint that cannot be a peer (port 0, the
/// unspecified address) or a datagram longer than
/// [`Endpoint::most_datagram`]: never cut.
pub fn encode_datagram(
    endpoint: &Endpoint,
    datagram: &[u8],
    into: &mut [u8; MOST_PAYLOAD],
) -> Result<usize, Corrupt> {
    if !endpoint.usable() || datagram.len() > endpoint.most_datagram() {
        return Err(Corrupt::Record);
    }
    let mut head = [0; ENDPOINT_V6];
    let at = endpoint.encode(&mut head);
    let end = at.checked_add(datagram.len()).ok_or(Corrupt::Record)?;
    into.get_mut(..at)
        .ok_or(Corrupt::Record)?
        .copy_from_slice(head.get(..at).ok_or(Corrupt::Record)?);
    into.get_mut(at..end)
        .ok_or(Corrupt::Record)?
        .copy_from_slice(datagram);
    Ok(end)
}

/// A [`Kind::Datagram`] record's payload read: the peer and the datagram.
///
/// # Errors
///
/// [`Corrupt::Record`] for an unknown family, an endpoint cut short, port 0
/// or the unspecified address, or a payload over [`MOST_PAYLOAD`].
pub fn decode_datagram(payload: &[u8]) -> Result<(Endpoint, &[u8]), Corrupt> {
    if payload.len() > MOST_PAYLOAD {
        return Err(Corrupt::Record);
    }
    Endpoint::decode(payload)
}

/// A little-endian `u64` of the memory at `at`.
fn load<M: Memory>(memory: &M, at: usize) -> u64 {
    let mut bytes = [0; 8];
    memory.read(at, &mut bytes);
    u64::from_le_bytes(bytes)
}

/// `value` into the memory at `at`, little-endian.
fn store<M: Memory>(memory: &mut M, at: usize, value: u64) {
    memory.write(at, &value.to_le_bytes());
}

/// The record's size in the ring: its header and payload, padded to eight.
fn footprint(length: usize) -> usize {
    RECORD
        .saturating_add(length)
        .checked_next_multiple_of(8)
        .unwrap_or(usize::MAX)
}

/// Read the ring's header: its capacity.
fn capacity_of<M: Memory>(memory: &M) -> Result<usize, Corrupt> {
    let mut magic = [0; 8];
    memory.read(0, &mut magic);
    let capacity = usize::try_from(load(memory, 8)).map_err(|_| Corrupt::Header)?;
    let fits = HEADER
        .checked_add(capacity)
        .is_some_and(|size| size <= memory.size());
    if &magic != MAGIC
        || !capacity.is_power_of_two()
        || !(SMALLEST..=LARGEST).contains(&capacity)
        || !fits
    {
        return Err(Corrupt::Header);
    }
    Ok(capacity)
}

/// Copy `bytes` into the data area from `index`, wrapping.
fn put<M: Memory>(memory: &mut M, capacity: usize, index: u64, bytes: &[u8]) {
    let mask = u64::try_from(capacity.saturating_sub(1)).unwrap_or(0);
    let start = usize::try_from(index & mask).unwrap_or(0);
    let first = bytes.len().min(capacity.saturating_sub(start));
    let (head, tail) = bytes.split_at(first);
    memory.write(HEADER.saturating_add(start), head);
    memory.write(HEADER, tail);
}

/// Copy `into.len()` bytes out of the data area from `index`, wrapping.
fn get<M: Memory>(memory: &M, capacity: usize, index: u64, into: &mut [u8]) {
    let mask = u64::try_from(capacity.saturating_sub(1)).unwrap_or(0);
    let start = usize::try_from(index & mask).unwrap_or(0);
    let first = into.len().min(capacity.saturating_sub(start));
    let (head, tail) = into.split_at_mut(first);
    memory.read(HEADER.saturating_add(start), head);
    memory.read(HEADER, tail);
}

/// Lay a new ring out in `memory`: the reader makes it.
///
/// # Errors
///
/// [`Corrupt::Header`] for a capacity that is not a power of two within
/// bounds or does not fit the memory.
pub fn create<M: Memory>(memory: &mut M, capacity: usize) -> Result<(), Corrupt> {
    let fits = HEADER
        .checked_add(capacity)
        .is_some_and(|size| size <= memory.size());
    if !capacity.is_power_of_two() || !(SMALLEST..=LARGEST).contains(&capacity) || !fits {
        return Err(Corrupt::Header);
    }
    memory.write(0, MAGIC);
    store(
        memory,
        8,
        u64::try_from(capacity).map_err(|_| Corrupt::Header)?,
    );
    memory.store_index(WRITTEN, 0);
    memory.store_index(READ, 0);
    memory.write(32, &[0; 32]);
    Ok(())
}

/// The writing side of a ring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Writer {
    capacity: usize,
    /// Bytes ever written: ours alone.
    written: u64,
}

impl Writer {
    /// Attach to a ring the reader made.
    ///
    /// # Errors
    ///
    /// [`Corrupt::Header`] for memory that is not a fresh ring.
    pub fn attach<M: Memory>(memory: &M) -> Result<Writer, Corrupt> {
        let capacity = capacity_of(memory)?;
        Ok(Writer {
            capacity,
            written: memory.load_index(WRITTEN),
        })
    }

    /// The reader's index, read once and checked against ours.
    fn peer<M: Memory>(&self, memory: &M) -> Result<u64, Corrupt> {
        let read = memory.load_index(READ);
        let behind = self.written.checked_sub(read).ok_or(Corrupt::Index)?;
        if behind > u64::try_from(self.capacity).unwrap_or(u64::MAX) {
            return Err(Corrupt::Index);
        }
        Ok(read)
    }

    /// Bytes free for records now.
    ///
    /// # Errors
    ///
    /// [`Corrupt::Index`] when the reader's index is impossible.
    pub fn room<M: Memory>(&self, memory: &M) -> Result<usize, Corrupt> {
        let read = self.peer(memory)?;
        let used =
            usize::try_from(self.written.saturating_sub(read)).map_err(|_| Corrupt::Index)?;
        Ok(self.capacity.saturating_sub(used))
    }

    /// Write a record of `kind` for `connection` with `payload`, if it fits
    /// now: `Ok(false)` when it does not, and nothing is written. An
    /// [`Kind::End`] or [`Kind::Reset`] carries no payload.
    ///
    /// # Errors
    ///
    /// [`Corrupt::Index`] when the reader's index is impossible;
    /// [`Corrupt::Record`] for a payload over [`MOST_PAYLOAD`], one on an
    /// end or a reset, or a datagram's that [`decode_datagram`] refuses
    /// ([`Writer::send_datagram`] encodes one).
    pub fn send<M: Memory>(
        &mut self,
        memory: &mut M,
        connection: u32,
        kind: Kind,
        payload: &[u8],
    ) -> Result<bool, Corrupt> {
        let carries = matches!(kind, Kind::Data | Kind::Datagram);
        if payload.len() > MOST_PAYLOAD || (!carries && !payload.is_empty()) {
            return Err(Corrupt::Record);
        }
        if kind == Kind::Datagram {
            decode_datagram(payload)?;
        }
        self.put_record(memory, connection, kind, &[payload])
    }

    /// Write a record whose payload is `parts` joined, checked by the
    /// caller, if it fits now.
    fn put_record<M: Memory>(
        &mut self,
        memory: &mut M,
        connection: u32,
        kind: Kind,
        parts: &[&[u8]],
    ) -> Result<bool, Corrupt> {
        let total = parts
            .iter()
            .try_fold(0_usize, |total, part| total.checked_add(part.len()))
            .filter(|&total| total <= MOST_PAYLOAD)
            .ok_or(Corrupt::Record)?;
        let size = footprint(total);
        if size > self.room(memory)? {
            return Ok(false);
        }
        let length = u16::try_from(total).map_err(|_| Corrupt::Record)?;
        let [c0, c1, c2, c3] = connection.to_le_bytes();
        let [l0, l1] = length.to_le_bytes();
        let header = [c0, c1, c2, c3, kind.code(), 0, l0, l1];
        put(memory, self.capacity, self.written, &header);
        let mut body = self.written.saturating_add(8);
        for part in parts {
            put(memory, self.capacity, body, part);
            body = body.saturating_add(u64::try_from(part.len()).unwrap_or(u64::MAX));
        }
        self.written = self
            .written
            .saturating_add(u64::try_from(size).unwrap_or(u64::MAX));
        memory.store_index(WRITTEN, self.written);
        Ok(true)
    }
}

impl Writer {
    /// Write one UDP datagram for `connection` (the socket it goes out on)
    /// to `endpoint`, as one [`Kind::Datagram`] record, if it fits now:
    /// `Ok(false)` when it does not, and nothing is written.
    ///
    /// # Errors
    ///
    /// [`Corrupt::Index`] when the reader's index is impossible;
    /// [`Corrupt::Record`] for an endpoint [`encode_datagram`] refuses or a
    /// datagram longer than [`Endpoint::most_datagram`], which is never cut.
    pub fn send_datagram<M: Memory>(
        &mut self,
        memory: &mut M,
        connection: u32,
        endpoint: &Endpoint,
        datagram: &[u8],
    ) -> Result<bool, Corrupt> {
        if !endpoint.usable() || datagram.len() > endpoint.most_datagram() {
            return Err(Corrupt::Record);
        }
        let mut head = [0; ENDPOINT_V6];
        let at = endpoint.encode(&mut head);
        let head = head.get(..at).ok_or(Corrupt::Record)?;
        self.put_record(memory, connection, Kind::Datagram, &[head, datagram])
    }
}

/// A record read out of a ring: its payload was copied into the caller's
/// buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Received {
    /// The connection.
    pub connection: u32,
    /// What it is.
    pub kind: Kind,
    /// How many bytes of the buffer are its payload.
    pub length: usize,
}

/// The reading side of a ring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reader {
    capacity: usize,
    /// Bytes ever read: ours alone.
    read: u64,
}

impl Reader {
    /// Make a ring in `memory` and read from it.
    ///
    /// # Errors
    ///
    /// [`Corrupt::Header`] for a capacity [`create`] refuses.
    pub fn create<M: Memory>(memory: &mut M, capacity: usize) -> Result<Reader, Corrupt> {
        create(memory, capacity)?;
        Ok(Reader { capacity, read: 0 })
    }

    /// The writer's index, read once and checked against ours.
    fn peer<M: Memory>(&self, memory: &M) -> Result<u64, Corrupt> {
        let written = memory.load_index(WRITTEN);
        let ahead = written.checked_sub(self.read).ok_or(Corrupt::Index)?;
        if ahead > u64::try_from(self.capacity).unwrap_or(u64::MAX) {
            return Err(Corrupt::Index);
        }
        Ok(written)
    }

    /// Whether the ring is nearly full: too little room for the largest
    /// record, so its writer may be waiting. A reader that takes records
    /// from a pressed ring rings the writer's bell: room is free.
    ///
    /// # Errors
    ///
    /// [`Corrupt::Index`] for a writer's index that cannot be.
    pub fn pressed<M: Memory>(&self, memory: &M) -> Result<bool, Corrupt> {
        let written = self.peer(memory)?;
        let used =
            usize::try_from(written.saturating_sub(self.read)).map_err(|_| Corrupt::Index)?;
        Ok(self.capacity.saturating_sub(used) < SLACK)
    }

    /// How far the ring is written now, for [`Self::receive_until`].
    ///
    /// A writer says on another channel what a record is about before it writes
    /// the record. Who reads that channel empty and then the ring can still meet
    /// a record whose message came in between. So: look here first, then read
    /// the channel, then the ring up to here.
    ///
    /// # Errors
    ///
    /// [`Corrupt::Index`] for a writer's index that cannot be.
    pub fn written<M: Memory>(&self, memory: &M) -> Result<u64, Corrupt> {
        self.peer(memory)
    }

    /// [`Self::receive`], for the records written when [`Self::written`] said
    /// `until`, and no later one.
    ///
    /// # Errors
    ///
    /// As [`Self::receive`]'s.
    pub fn receive_until<M: Memory>(
        &mut self,
        memory: &mut M,
        buffer: &mut [u8; MOST_PAYLOAD],
        until: u64,
    ) -> Result<Option<Received>, Corrupt> {
        if self.read >= until {
            return Ok(None);
        }
        self.receive(memory, buffer)
    }

    /// Read the next record into `buffer` ([`MOST_PAYLOAD`] bytes is always
    /// enough), or `None` when there is none.
    ///
    /// # Errors
    ///
    /// [`Corrupt`] when the writer broke the protocol: the ring is given up.
    pub fn receive<M: Memory>(
        &mut self,
        memory: &mut M,
        buffer: &mut [u8; MOST_PAYLOAD],
    ) -> Result<Option<Received>, Corrupt> {
        let written = self.peer(memory)?;
        let ready = written.saturating_sub(self.read);
        if ready == 0 {
            return Ok(None);
        }
        if ready < 8 {
            return Err(Corrupt::Record);
        }
        // Copied out before it is checked.
        let mut header = [0_u8; RECORD];
        get(memory, self.capacity, self.read, &mut header);
        let [c0, c1, c2, c3, code, padding, l0, l1] = header;
        let connection = u32::from_le_bytes([c0, c1, c2, c3]);
        let kind = Kind::of(code).ok_or(Corrupt::Record)?;
        let length = usize::from(u16::from_le_bytes([l0, l1]));
        let size = footprint(length);
        let fits = u64::try_from(size).is_ok_and(|size| size <= ready);
        let carries = matches!(kind, Kind::Data | Kind::Datagram);
        if padding != 0 || length > MOST_PAYLOAD || !fits || (!carries && length != 0) {
            return Err(Corrupt::Record);
        }
        let payload = buffer.get_mut(..length).ok_or(Corrupt::Record)?;
        get(memory, self.capacity, self.read.saturating_add(8), payload);
        // Checked in the copy, never in the ring.
        if kind == Kind::Datagram {
            decode_datagram(payload)?;
        }
        self.read = self
            .read
            .saturating_add(u64::try_from(size).unwrap_or(u64::MAX));
        memory.store_index(READ, self.read);
        Ok(Some(Received {
            connection,
            kind,
            length,
        }))
    }
}

/// The reader's grants: how many bytes each connection may still put in the
/// ring. The reader grants a connection more as it takes its bytes (over
/// the control channel), and the writer spends them, so a connection whose
/// consumer is stalled holds at most its grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Credits {
    left: u32,
    ceiling: u32,
}

impl Credits {
    /// A connection's first grant, which is also the most it may hold.
    #[must_use]
    pub const fn new(grant: u32) -> Credits {
        Credits {
            left: grant,
            ceiling: grant,
        }
    }

    /// Bytes the connection may still send.
    #[must_use]
    pub const fn left(&self) -> u32 {
        self.left
    }

    /// Spend `bytes`, if the grant covers them.
    pub fn spend(&mut self, bytes: usize) -> bool {
        match u32::try_from(bytes) {
            Ok(bytes) if bytes <= self.left => {
                self.left = self.left.saturating_sub(bytes);
                true
            }
            _ => false,
        }
    }

    /// The reader took `bytes`: grant them again, never past the ceiling (a
    /// grant the peer forged past it is cut).
    pub fn grant(&mut self, bytes: u32) {
        self.left = self.left.saturating_add(bytes).min(self.ceiling);
    }
}

#[cfg(test)]
mod tests;
