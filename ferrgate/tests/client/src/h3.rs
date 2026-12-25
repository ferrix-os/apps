//! Test-only QUIC v1 client on the guest's private Ethernet wire.
#![no_std]
#![no_main]
extern crate alloc;
use alloc::{sync::Arc, vec, vec::Vec};
use core::time::Duration;
use ferrgate_crypto::{Random, RandomFailed};
use ferrgate_heap as _;
use ferrgate_http3::{Event, Reader};
use ferrgate_provider_a::PROVIDER;
use ferrgate_quic::{
    Level, Packet,
    frames::{self, Frame},
    put,
    reassembly::Buffer,
};
use ferrgate_quic_unit::Error;
use ferrgate_test_client::{
    native::Wire,
    tls::{NAME, pem, pinned},
};
use ferrgate_unit::{Unit, now, sleep};
use ferrix_net::SocketId;
use ferrix_rt::{Kernel, native::lift_calls};
use rustls::{
    CipherSuite, Side, SupportedCipherSuite,
    pki_types::UnixTime,
    quic::{ClientConnection, KeyChange, Space as TlsSpace, Version},
    time_provider::TimeProvider,
};
#[path = "../../../proc/quic/src/packet.rs"]
mod packet;
use packet::Space;
ferrix_rt::entry!(main);

/// The kernel's generator.
#[derive(Debug)]
struct KernelRandom;

impl Random for KernelRandom {
    fn fill(&self, out: &mut [u8]) -> Result<(), RandomFailed> {
        lift_calls::random_fill(Kernel, out).map_err(|_| RandomFailed)
    }
}

static RANDOM: KernelRandom = KernelRandom;

/// The realtime clock.
#[derive(Debug)]
struct KernelClock;

impl TimeProvider for KernelClock {
    fn current_time(&self) -> Option<UnixTime> {
        // The pinned verifier takes no time from it; rustls asks all the
        // same. The day the test chain was made, inside its validity: the
        // kernel's wall clock is for `Date` alone (ledger 12243 W8).
        Some(UnixTime::since_unix_epoch(Duration::from_nanos(CHAIN_MADE)))
    }
}

/// 2026-12-11 00:00 UTC, in nanoseconds: the test chain's making.
const CHAIN_MADE: u64 = 1_796_947_200_000_000_000;

fn main(bootstrap: ferrix_rt::Bootstrap) -> i32 {
    let Ok(mut unit) = Unit::start(bootstrap) else {
        return 1;
    };
    let Some(wire) = unit.end("wire") else {
        return 2;
    };
    let mut wire = Wire::new(wire);
    for port in 41000..41200 {
        let Some(id) = wire.udp(port) else { return 3 };
        let result = ask(&mut wire, id);
        wire.release(id);
        match result {
            Ok(()) => ferrix_rt::notice!(
                "fg-test-client-h3: HTTP/3 GET 200, Retry, hybrid TLS and sealed page verified"
            ),
            Err(e) => ferrix_rt::notice!("fg-test-client-h3: {e:?}"),
        }
        sleep(3_000_000_000);
    }
    loop {
        sleep(1_000_000_000)
    }
}

fn initial(cfg: &rustls::ClientConfig, cid: &[u8]) -> Result<Space, Error> {
    let suite = cfg
        .crypto_provider()
        .cipher_suites
        .iter()
        .find_map(|s| match s {
            SupportedCipherSuite::Tls13(s)
                if s.common.suite == CipherSuite::TLS13_AES_128_GCM_SHA256 =>
            {
                s.quic_suite()
            }
            _ => None,
        })
        .ok_or(Error::Crypto)?;
    Ok(Space::new(Some(suite.keys(cid, Side::Client, Version::V1))))
}

fn transmit(w: &mut Wire, id: SocketId, packet: Vec<u8>) -> Result<(), Error> {
    w.transmit(id, &packet).then_some(()).ok_or(Error::Limit)
}

fn crypto(space: &mut Space, bytes: &[u8]) -> Result<Vec<u8>, Error> {
    let mut data = vec![6];
    put(&mut data, space.offset)?;
    put(&mut data, bytes.len() as u64)?;
    data.extend_from_slice(bytes);
    space.offset += bytes.len() as u64;
    Ok(data)
}

fn ask(w: &mut Wire, id: SocketId) -> Result<(), Error> {
    let mut src = [0; 16];
    let mut original = [0; 16];
    RANDOM.fill(&mut src).map_err(|_| Error::Crypto)?;
    RANDOM.fill(&mut original).map_err(|_| Error::Crypto)?;
    let provider = ferrgate_tlsglue::provider(&PROVIDER, &RANDOM);
    let mut config = pinned(
        provider,
        Arc::new(KernelClock),
        pem(include_str!("../../../proc/tls/tests/data/leaf.pem")),
    )
    .map_err(|_| Error::Crypto)?;
    config.alpn_protocols = vec![b"h3".to_vec()];
    let config = Arc::new(config);
    let mut params = vec![15, 16];
    params.extend(src);
    params.extend([
        4, 4, 0x80, 2, 0, 0, 5, 4, 0x80, 1, 0, 0, 7, 4, 0x80, 1, 0, 0, 9, 1, 3,
    ]);
    let mut tls = ClientConnection::new(
        config.clone(),
        Version::V1,
        NAME.try_into().map_err(|_| Error::Parameter)?,
        params,
    )
    .map_err(|_| Error::Crypto)?;
    let mut hello = Vec::new();
    if tls.write_hs(&mut hello).is_some() {
        return Err(Error::Crypto);
    }
    let mut first = initial(&config, &original)?;
    let probe = crypto(
        &mut first,
        hello.get(..hello.len().min(1024)).ok_or(Error::Crypto)?,
    )?;
    transmit(w, id, first.seal(Level::Initial, &original, &src, probe)?)?;
    let until = now().saturating_add(5_000_000_000);
    let retry = w.datagram(id, until).ok_or(Error::Closed)?;
    let (prefix, tag) = retry.split_last_chunk::<16>().ok_or(Error::Framing)?;
    if prefix.get(..23)
        != Some(
            packet::long(0xf0, &src, &[0; 16])
                .get(..23)
                .ok_or(Error::Framing)?,
        )
        || ferrgate_tlsglue::quic::retry_integrity_tag(&PROVIDER, &original, prefix)
            .map_err(|_| Error::Crypto)?
            != *tag
    {
        return Err(Error::Crypto);
    }
    let dst = prefix.get(23..39).ok_or(Error::Framing)?;
    let token = prefix.get(39..).ok_or(Error::Framing)?;
    let mut early = initial(&config, dst)?;
    early.sent = first.sent;
    for chunk in hello.chunks(1024) {
        let data = crypto(&mut early, chunk)?;
        transmit(
            w,
            id,
            early.seal_with_token(Level::Initial, dst, &src, data, token)?,
        )?;
    }
    let mut peer = Peer {
        tls,
        early,
        handshake: Space::new(None),
        app: Space::new(None),
        local: src,
        remote: None,
        sent: false,
        reply: Buffer::new(65536),
        response: Vec::new(),
    };
    loop {
        let bytes = w.datagram(id, until).ok_or(Error::Closed)?;
        let p = Packet::parse(&mut bytes.as_slice())?;
        if p.dst != src {
            return Err(Error::Framing);
        }
        for packet in peer.consume(&p)? {
            transmit(w, id, packet)?;
        }
        if peer.reply.finished() {
            return verify(&peer.response);
        }
    }
}

struct Peer {
    tls: ClientConnection,
    early: Space,
    handshake: Space,
    app: Space,
    local: [u8; 16],
    remote: Option<Vec<u8>>,
    sent: bool,
    reply: Buffer,
    response: Vec<u8>,
}
impl Peer {
    fn consume(&mut self, p: &Packet<'_>) -> Result<Vec<Vec<u8>>, Error> {
        let (space, level) = match p.level {
            Level::Initial => (&mut self.early, TlsSpace::Initial),
            Level::Handshake => (&mut self.handshake, TlsSpace::Handshake),
            Level::Application => (&mut self.app, TlsSpace::ApplicationData),
        };
        let Some((_, body)) = space.open(p)? else {
            return Err(Error::Crypto);
        };
        let dst = self.remote.get_or_insert_with(|| p.src.to_vec());
        if (!p.src.is_empty() && p.src != dst) || dst.len() != 16 {
            return Err(Error::Framing);
        }
        let mut input = body.as_slice();
        while !input.is_empty() {
            match frames::next(&mut input)? {
                Frame::Crypto { offset, data } => {
                    let bytes = space
                        .crypto
                        .insert(offset, data, false)
                        .map_err(|_| Error::Framing)?;
                    self.tls
                        .read_hs_in_space(&bytes, level)
                        .map_err(|_| Error::Crypto)?;
                }
                Frame::Stream {
                    id: 0,
                    offset,
                    fin,
                    data,
                } => {
                    self.response.extend(
                        self.reply
                            .insert(offset, data, fin)
                            .map_err(|_| Error::Framing)?,
                    );
                }
                Frame::Close => return Err(Error::Closed),
                _ => (),
            }
        }
        let mut packets = Vec::new();
        loop {
            let mut out = Vec::new();
            let change = self.tls.write_hs(&mut out);
            if !out.is_empty() {
                let frame = crypto(&mut self.handshake, &out)?;
                packets.push(
                    self.handshake
                        .seal(Level::Handshake, dst, &self.local, frame)?,
                );
            }
            match change {
                Some(KeyChange::Handshake { keys }) => self.handshake.keys = Some(keys),
                Some(KeyChange::OneRtt { keys, next }) => self.app.ready(keys, next),
                None => break,
            }
        }
        if !self.sent && !self.tls.is_handshaking() {
            if self.tls.alpn_protocol() != Some(b"h3")
                || self.tls.negotiated_key_exchange_group().map(|g| g.name())
                    != Some(rustls::NamedGroup::X25519MLKEM768)
            {
                return Err(Error::Crypto);
            }
            self.sent = true;
            // Client control stream and a static-QPACK GET on stream zero.
            let mut frame = vec![
                10, 2, 3, 0, 4, 0, 11, 0, 22, 1, 20, 0, 0, 0xd1, 0xd7, 0xc1, 0x50, 13,
            ];
            frame.extend_from_slice(NAME.as_bytes());
            packets.push(self.app.seal(Level::Application, dst, &self.local, frame)?);
        }
        Ok(packets)
    }
}

fn verify(bytes: &[u8]) -> Result<(), Error> {
    let mut ok = false;
    let mut body = Vec::new();
    let mut reader = Reader::response(false, false, 65536);
    reader
        .feed(bytes, |event| match event {
            Event::Headers(_, fields) => {
                ok = fields
                    .iter()
                    .any(|f| f.name == b":status" && f.value == b"200")
            }
            Event::Data(bytes) => body.extend_from_slice(bytes),
            _ => (),
        })
        .map_err(|_| Error::Http)?;
    reader.finish().map_err(|_| Error::Http)?;
    if !ok || body != include_bytes!("../../site/index.html") {
        return Err(Error::Http);
    }
    Ok(())
}
