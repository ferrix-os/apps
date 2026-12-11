//! The client's own TCP/IP stack on fg-net's `wire` link, in netd's place:
//! a Ferrix stack at 10.0.2.2 asking 10.0.2.15, in cleartext or over TLS 1.3.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use ferrgate_unit::{now, read};
use ferrix_net::iface::Address;
use ferrix_net::route::Origin;
use ferrix_net::{
    Config, Endpoint, Error, Family, Interface, IpAddress, IpCidr, Ipv4, Route, SocketId, Stack,
};
use ferrix_rt::Kernel;
use ferrix_rt::native::Signals;
use ferrix_rt::native::channel::Channel;
use ferrix_rt::native::handle::{Deadline, Object as _};

use crate::tls::Client;

/// The client's MAC.
const MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x00, 0x00, 0x02];
/// The client's address.
const CLIENT: [u8; 4] = [10, 0, 2, 2];
/// ferrgate's.
const SERVER: [u8; 4] = [10, 0, 2, 15];
/// How long one ask may take, in nanoseconds.
const ASK: u64 = 5_000_000_000;

/// Milliseconds on the monotonic clock.
fn millis() -> u64 {
    now().checked_div(1_000_000).unwrap_or(0)
}

/// The stack and the wire it runs on.
pub struct Wire {
    stack: Stack,
    link: u32,
    wire: Channel<Kernel>,
    frame: Vec<u8>,
    /// Connections opened and left idle, never a byte sent.
    held: Vec<SocketId>,
}

impl core::fmt::Debug for Wire {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Wire").finish_non_exhaustive()
    }
}

impl Wire {
    /// The stack on `wire`: one interface, its address, a route.
    #[must_use]
    pub fn new(wire: Channel<Kernel>) -> Self {
        let mut stack = Stack::new(Config::default());
        stack.seed(now());
        let link = stack.add_interface(Interface::ethernet(0, b"eth0", MAC, 1500));
        let _ = stack.set_up(link, true);
        let _ = stack.add_address(
            link,
            Address {
                cidr: IpCidr::new(IpAddress::V4(Ipv4::new(CLIENT)), 24),
                peer: None,
            },
        );
        stack.routes_mut().add(Route {
            destination: IpCidr::new(IpAddress::V4(Ipv4::UNSPECIFIED), 0),
            gateway: None,
            interface: link,
            metric: 100,
            origin: Origin::Static,
        });
        Self {
            stack,
            link,
            wire,
            frame: vec![0_u8; 2048],
            held: Vec::new(),
        }
    }

    /// Move frames between the stack and the wire, and the stack's timers.
    fn pump(&mut self) {
        let at = millis();
        while let Some(out) = self.stack.poll_transmit(at) {
            let _ = self.wire.write(&out.frame);
        }
        while let Ok(Some((length, _))) = read(&self.wire, &mut self.frame) {
            self.stack
                .receive(self.link, self.frame.get(..length).unwrap_or(&[]), at);
        }
        if self.stack.poll_at().is_some_and(|due| due <= at) {
            self.stack.on_timer(at);
        }
    }

    /// Wait a little for the wire.
    fn idle(&self) {
        let _ = self.wire.wait_one(
            Signals::READABLE,
            Deadline::At(now().saturating_add(5_000_000)),
        );
    }

    /// Close `socket` and let its last segments go.
    fn close(&mut self, socket: SocketId) {
        self.stack.close(socket);
        for _ in 0..20 {
            self.pump();
        }
    }

    /// Send what of `bytes` the socket takes; drained from `bytes`. Whether
    /// it took any.
    fn send(&mut self, socket: SocketId, bytes: &mut Vec<u8>) -> bool {
        if bytes.is_empty() {
            return false;
        }
        match self.stack.send(socket, bytes, None, millis()) {
            Ok(taken) if taken > 0 => {
                let _ = bytes.drain(..taken.min(bytes.len()));
                true
            }
            _ => false,
        }
    }

    /// One request in cleartext to port 80: what came back, within 5 s.
    pub fn get(&mut self, request: &[u8]) -> Vec<u8> {
        let socket = self.connect(80);
        let mut chunk = vec![0_u8; 4096];
        let mut answer = Vec::new();
        let mut pending = request.to_vec();
        let deadline = now().saturating_add(ASK);
        while now() < deadline {
            self.pump();
            let _ = self.send(socket, &mut pending);
            match self.stack.recv(socket, &mut chunk, false) {
                Ok(received) if received.bytes > 0 => {
                    answer.extend_from_slice(chunk.get(..received.bytes).unwrap_or(&[]));
                    continue;
                }
                Ok(_) if pending.is_empty() && self.established(socket) => break,
                Ok(_) | Err(Error::WouldBlock) => {}
                // Refused or reset: no answer will come.
                Err(_) => break,
            }
            self.idle();
        }
        self.close(socket);
        answer
    }

    /// One request over TLS 1.3 to port 443 with `client`: the plaintext
    /// answer, within 5 s, or why the handshake failed.
    ///
    /// # Errors
    ///
    /// The client's refusal or failure, as text, or that the server closed
    /// before the handshake ended.
    pub fn get_tls(&mut self, client: &mut Client, request: &[u8]) -> Result<Vec<u8>, String> {
        let socket = self.connect(443);
        client.send = request.to_vec();
        let mut chunk = vec![0_u8; 4096];
        let deadline = now().saturating_add(ASK);
        let mut outcome = Err(String::from("no answer within 5 s"));
        // Whether the stream is open: a socket still connecting reads as
        // ended (ferrix-net answers a read of zero bytes before it can
        // receive), so an end counts only once the ClientHello went.
        let mut open = false;
        while now() < deadline {
            self.pump();
            if let Err(why) = client.step() {
                outcome = Err(why);
                break;
            }
            let mut outgoing = core::mem::take(&mut client.outgoing);
            let _ = self.send(socket, &mut outgoing);
            open |= self.established(socket);
            client.outgoing = outgoing;
            match self.stack.recv(socket, &mut chunk, false) {
                Ok(received) if received.bytes > 0 => {
                    client
                        .incoming
                        .extend_from_slice(chunk.get(..received.bytes).unwrap_or(&[]));
                    continue;
                }
                // The server's end of the stream.
                Ok(_) if open => {
                    outcome = ended(client);
                    break;
                }
                Ok(_) | Err(Error::WouldBlock) => {}
                Err(error) => {
                    outcome = Err(alloc::format!("the connection failed: {error:?}"));
                    break;
                }
            }
            if client.closed {
                outcome = Ok(core::mem::take(&mut client.received));
                break;
            }
            self.idle();
        }
        if outcome
            .as_ref()
            .is_err_and(|why| why.starts_with("no answer"))
        {
            // Where it stopped, for a trace: the TCP stream, the handshake,
            // what came back.
            let ready = self.stack.readiness(socket);
            outcome = Err(alloc::format!(
                "no answer within 5 s (tcp {}, tls {}, {} plaintext and {} ciphertext bytes in, {} out unsent, ms {})",
                if open {
                    "open"
                } else if ready.error {
                    "failed"
                } else {
                    "never open"
                },
                if client.established {
                    "established"
                } else {
                    "in its handshake"
                },
                client.received.len(),
                client.incoming.len(),
                client.outgoing.len(),
                now().checked_div(1_000_000).unwrap_or(0)
            ));
        }
        self.close(socket);
        outcome
    }

    /// Requests over TLS 1.3 to port 443 at once, each with its own client
    /// on its own connection: each's answer (or why not) and how long it
    /// took, in milliseconds, within 8 s.
    pub fn get_tls_all(
        &mut self,
        clients: &mut [Client],
        requests: &[&[u8]],
    ) -> Vec<(Result<Vec<u8>, String>, u64)> {
        let started = now();
        let mut sessions: Vec<Session> = clients
            .iter_mut()
            .zip(requests)
            .map(|(client, request)| {
                client.send = request.to_vec();
                Session {
                    socket: self.connect(443),
                    open: false,
                    done: None,
                }
            })
            .collect();
        let mut chunk = vec![0_u8; 4096];
        let deadline = started.saturating_add(8_000_000_000);
        while now() < deadline && sessions.iter().any(|session| session.done.is_none()) {
            self.pump();
            let mut moved = false;
            for (session, client) in sessions.iter_mut().zip(clients.iter_mut()) {
                moved |= self.advance(session, client, &mut chunk, started);
            }
            if !moved {
                self.idle();
            }
        }
        sessions
            .into_iter()
            .map(|session| {
                self.close(session.socket);
                session
                    .done
                    .unwrap_or_else(|| (Err(String::from("no answer within 8 s")), 8_000))
            })
            .collect()
    }

    /// One step of one session: whether it moved.
    fn advance(
        &mut self,
        session: &mut Session,
        client: &mut Client,
        chunk: &mut [u8],
        started: u64,
    ) -> bool {
        if session.done.is_some() {
            return false;
        }
        let took = now()
            .saturating_sub(started)
            .checked_div(1_000_000)
            .unwrap_or(0);
        if let Err(why) = client.step() {
            session.done = Some((Err(why), took));
            return true;
        }
        let mut outgoing = core::mem::take(&mut client.outgoing);
        let _ = self.send(session.socket, &mut outgoing);
        session.open |= self.established(session.socket);
        client.outgoing = outgoing;
        let result = match self.stack.recv(session.socket, chunk, false) {
            Ok(received) if received.bytes > 0 => {
                client
                    .incoming
                    .extend_from_slice(chunk.get(..received.bytes).unwrap_or(&[]));
                return true;
            }
            Ok(_) if session.open => Some(ended(client)),
            Ok(_) | Err(Error::WouldBlock) => None,
            Err(error) => Some(Err(alloc::format!("the connection failed: {error:?}"))),
        };
        let result = result.or_else(|| {
            client
                .closed
                .then(|| Ok(core::mem::take(&mut client.received)))
        });
        match result {
            Some(result) => {
                session.done = Some((result, took));
                true
            }
            None => false,
        }
    }

    /// Whether `socket` is established: ferrix-net reads a connecting
    /// socket as ended (and takes bytes to send on one), so an end counts
    /// only once this holds (d11f-tr-4: two of three concurrent sessions
    /// taken as closed in 53 ms).
    fn established(&self, socket: SocketId) -> bool {
        // Writable once established; a hangup only after it (never in
        // SYN_SENT, as ferrix-net reports it).
        let ready = self.stack.readiness(socket);
        ready.writable || ready.hangup
    }

    /// Hold `count` connections to port 443 open and idle, opening again
    /// those the server closed: a client holding places, as one that would
    /// deny service to the rest.
    pub fn hold(&mut self, count: usize) {
        // Those the server closed are opened again: the places stay held.
        let mut kept = Vec::new();
        for socket in core::mem::take(&mut self.held) {
            let ready = self.stack.readiness(socket);
            if ready.hangup || ready.error {
                self.stack.close(socket);
            } else {
                kept.push(socket);
            }
        }
        self.held = kept;
        while self.held.len() < count {
            let socket = self.connect(443);
            self.held.push(socket);
        }
        for _ in 0..50 {
            self.pump();
            self.idle();
        }
    }

    /// A handshake cut: a connection to port 443, the first `part` bytes of
    /// `client`'s ClientHello sent, then closed without a word more.
    pub fn cut(&mut self, client: &mut Client, part: usize) {
        let socket = self.connect(443);
        let _ = client.step();
        let mut hello: Vec<u8> = client
            .outgoing
            .get(..part.min(client.outgoing.len()))
            .unwrap_or(&[])
            .to_vec();
        let deadline = now().saturating_add(1_000_000_000);
        while now() < deadline && !hello.is_empty() {
            self.pump();
            let _ = self.send(socket, &mut hello);
            self.idle();
        }
        self.close(socket);
    }

    /// Clients that ask and read nothing: a TLS 1.3 handshake on port 443
    /// for each, then `count` copies of `request` pipelined on every one at
    /// once, their receive windows left to fill, for `millis`; then all
    /// closed. How many handshakes ended.
    pub fn flood(
        &mut self,
        clients: &mut [Client],
        request: &[u8],
        count: usize,
        millis: u64,
    ) -> usize {
        let mut chunk = vec![0_u8; 4096];
        let mut open: Vec<(SocketId, Vec<u8>)> = Vec::new();
        for client in clients.iter_mut() {
            let socket = self.connect(443);
            let deadline = now().saturating_add(ASK);
            // The handshake: read until it ends.
            while now() < deadline && !client.established {
                self.pump();
                if client.step().is_err() {
                    break;
                }
                let mut outgoing = core::mem::take(&mut client.outgoing);
                let _ = self.send(socket, &mut outgoing);
                client.outgoing = outgoing;
                match self.stack.recv(socket, &mut chunk, false) {
                    Ok(received) if received.bytes > 0 => {
                        client
                            .incoming
                            .extend_from_slice(chunk.get(..received.bytes).unwrap_or(&[]));
                        continue;
                    }
                    Ok(_) | Err(Error::WouldBlock) => {}
                    Err(_) => break,
                }
                self.idle();
            }
            if !client.established {
                self.close(socket);
                continue;
            }
            // In batches that fit one encryption's 4 KiB.
            let batch = (3000 / request.len().max(1)).max(1);
            let mut left = count;
            while left > 0 {
                let now_sent = left.min(batch);
                let mut some = Vec::new();
                for _ in 0..now_sent {
                    some.extend_from_slice(request);
                }
                client.send = some;
                let _ = client.step();
                left = left.saturating_sub(now_sent);
            }
            open.push((socket, core::mem::take(&mut client.outgoing)));
        }
        // Sent, and never read: the windows fill and stay full.
        let until = now().saturating_add(millis.saturating_mul(1_000_000));
        while now() < until {
            self.pump();
            for (socket, outgoing) in &mut open {
                let _ = self.send(*socket, outgoing);
            }
            self.idle();
        }
        let established = open.len();
        for (socket, _) in open {
            self.close(socket);
        }
        established
    }

    /// How many idle connections it holds.
    #[must_use]
    pub fn holding(&self) -> usize {
        self.held.len()
    }

    /// A TCP connection being opened to the server's `port`.
    fn connect(&mut self, port: u16) -> SocketId {
        let socket = self.stack.open_tcp(Family::V4);
        let server = Endpoint::new(IpAddress::V4(Ipv4::new(SERVER)), port);
        let _ = self.stack.connect(socket, server, millis());
        socket
    }
}

/// The server's end of the stream: what `client` read, if its handshake
/// ended.
fn ended(client: &mut Client) -> Result<Vec<u8>, String> {
    // Records that came with the end.
    let _ = client.step();
    if client.established {
        Ok(core::mem::take(&mut client.received))
    } else {
        Err(String::from("the server closed before the handshake ended"))
    }
}

/// One TLS session of [`Wire::get_tls_all`].
struct Session {
    socket: SocketId,
    open: bool,
    done: Option<(Result<Vec<u8>, String>, u64)>,
}
