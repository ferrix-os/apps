//! `fg-keys-oci`: ferrgate's key holder on Oracle's cloud, in `fg-keys`'s
//! place. It holds the `to` end of `fg-tls`'s `keys` link and answers the same
//! protocol for the one key it serves: a transcript hash in, a signature out,
//! over the TLS 1.3 server content it builds itself. The key is in the vault's
//! HSM, and a signature is a request to it.
//!
//! It has a `net` end of its own, with a range of ports nothing listens on, so
//! `netd` steers it the replies to its own connections and nothing else, and
//! `fg-net`, which speaks to strangers, never carries its token.
//!
//! Handed: the settings (sealed), then the certificate chain (public).

#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use alloc::{format, vec};

use ferrgate_crypto::Random;
use ferrgate_heap as _;
use ferrgate_keyproto::{KeyId, Refusal, Request, encode_response, parse_request};
use ferrgate_keys_oci::{
    Client, Error, Link, Network, Result, Service, Session, Settings, Stream, dns, login,
};
use ferrgate_latest::Ask;
use ferrgate_net::ring::Ring;
use ferrgate_net::{Net, Plan, Read};
use ferrgate_proto::Endpoint;
use ferrgate_tls_unit::certificates;
use ferrgate_tls_unit::identity::RANDOM;
use ferrgate_unit::{Bell, Unit, encode_for, now, read, wall_seconds};
use ferrix_rt::Kernel;
use ferrix_rt::native::channel::Channel;
use ferrix_rt::native::vmo::Vmo;
use sha2::Digest as _;

mod errands;
use errands::Errands;

ferrix_rt::entry!(main);

/// The key's id at the holder, which `fg-tls` names it by.
const KEY: KeyId = 1;
/// The unit's ports, as its service declares them.
const PORTS: (u16, u16) = (61_100, 61_199);
/// The longest handed file.
const LONGEST: usize = 65_536;
/// How long a name's address is used, milliseconds.
const NAMED: u64 = 60_000;
/// How long a connection may take to be made, and one exchange on it,
/// milliseconds. `fg-tls` waits 10 s for a signature.
const CONNECT: u64 = 2_000;
const EXCHANGE: u64 = 4_000;
/// The vault's connection is used again within this of its last use and of
/// its making, milliseconds.
const QUIET: u64 = 50_000;
const AGE: u64 = 600_000;
/// The most signatures asked of the vault in one second: what its owner pays
/// and waits for is not a stranger's to choose.
const PER_SECOND: u32 = 16;
/// How long to wait after a failed login before the next, milliseconds.
const AGAIN: u64 = 5_000;
/// The longest sleep, nanoseconds.
const CEILING: u64 = 1_000_000_000;

fn millis() -> u64 {
    now() / 1_000_000
}

/// The unit's own network: `netd`'s ring, and a stack over it.
struct Wire {
    ring: Ring,
    net: Net,
    bell: Bell,
}

impl Wire {
    /// Move what is there to move.
    fn turn(&mut self) -> Result<bool> {
        let t = millis();
        let mut moved = self.ring.lease(&mut self.net);
        moved |= self.ring.frames_in(&mut self.net, t).map_err(Error::What)?;
        self.net.on_timer(t);
        moved |= self.ring.frames_out(&mut self.net, t);
        Ok(moved)
    }

    /// Sleep until a frame, a message on one of `links`, the stack's timer or
    /// `until`, nanoseconds.
    fn sleep(&mut self, links: &[Channel<Kernel>], until: u64) {
        if self.ring.pending() {
            return;
        }
        let timer = self
            .net
            .poll_at()
            .map_or(u64::MAX, |at| at.saturating_mul(1_000_000));
        let until = until.min(timer).max(now().saturating_add(1_000_000));
        let ends: Vec<&Channel<Kernel>> = core::iter::once(self.ring.end()).chain(links).collect();
        self.bell.wait(&ends, until);
        self.ring.woke();
    }

    /// A connection to `address`.
    fn connect(&mut self, address: [u8; 4], port: u16) -> Result<u32> {
        let mut whole = [0_u8; 16];
        for (to, from) in whole.iter_mut().zip(address) {
            *to = from;
        }
        let to = Endpoint {
            address: whole,
            v6: false,
            port,
        };
        self.net.set_upstreams(vec![to]);
        let end = millis() + CONNECT;
        let id = self
            .net
            .connect(to, millis())
            .map_err(|_| Error::What("no connection could be started"))?;
        loop {
            let moved = self.turn()?;
            if let Some((settled, from)) = self.net.connected()
                && settled == id
            {
                return from
                    .map(|_| id)
                    .ok_or(Error::What("the service refused the connection"));
            }
            if millis() >= end {
                self.net.close(id);
                return Err(Error::What("the service did not answer"));
            }
            if !moved {
                self.sleep(&[], end * 1_000_000);
            }
        }
    }
}

/// One connection's stream, closed with it unless it is kept.
struct Tcp<'a> {
    wire: &'a mut Wire,
    id: u32,
    end: u64,
    keep: bool,
}

impl Drop for Tcp<'_> {
    fn drop(&mut self) {
        if !self.keep {
            self.wire.net.close(self.id);
            let _ = self.wire.turn();
        }
    }
}

impl Tcp<'_> {
    fn turn(&mut self) -> Result<()> {
        if millis() >= self.end {
            return Err(Error::What("the service took too long"));
        }
        if !self.wire.turn()? {
            self.wire.sleep(&[], self.end * 1_000_000);
        }
        Ok(())
    }
}

impl Stream for Tcp<'_> {
    fn send(&mut self, mut data: &[u8]) -> Result<()> {
        while !data.is_empty() {
            let taken = self
                .wire
                .net
                .write(self.id, data, millis())
                .ok_or(Error::What("the connection failed"))?;
            data = data.get(taken..).unwrap_or(&[]);
            if taken == 0 {
                self.turn()?;
            } else {
                let _ = self.wire.turn()?;
            }
        }
        Ok(())
    }

    fn receive(&mut self, into: &mut [u8]) -> Result<usize> {
        loop {
            match self.wire.net.read(self.id, into) {
                Read::Bytes(count) => return Ok(count),
                Read::Ended => return Ok(0),
                Read::Failed => return Err(Error::What("the connection failed")),
                Read::Empty => self.turn()?,
            }
        }
    }
}

/// A service's addresses, and when they were asked for.
#[derive(Default)]
struct Named {
    addresses: Vec<[u8; 4]>,
    asked: u64,
}

/// The services, reached over the wire.
struct Reach<'s> {
    wire: Wire,
    settings: &'s Settings,
    named: [Named; 4],
}

impl Reach<'_> {
    /// `service`'s addresses, asked again when they are old. An old answer
    /// stands when the resolver gives no new one.
    fn addresses(&mut self, service: Service) -> Result<(Vec<[u8; 4]>, u16)> {
        let none = Error::What("the settings name no such service");
        let settings = self.settings;
        let [identity, vault, store, authority] = &mut self.named;
        let ((name, port), known) = match service {
            Service::Metadata => {
                let (address, port) = settings.metadata;
                return Ok((vec![address], port));
            }
            Service::Identity => (&settings.identity, identity),
            Service::Vault => (&settings.vault, vault),
            Service::Store => (&settings.store.as_ref().ok_or(none)?.host, store),
            Service::Authority => (&settings.authority.as_ref().ok_or(none)?.host, authority),
        };
        let t = millis();
        if known.addresses.is_empty() || t.saturating_sub(known.asked) >= NAMED {
            let (address, resolver) = self.settings.resolver;
            let asked = self.wire.connect(address, resolver).and_then(|id| {
                let mut question = [0_u8; 2];
                RANDOM
                    .fill(&mut question)
                    .map_err(|_| Error::What("no random bytes"))?;
                let mut stream = Tcp {
                    wire: &mut self.wire,
                    id,
                    end: t + EXCHANGE,
                    keep: false,
                };
                dns::ask(&mut stream, u16::from_ne_bytes(question), name)
            });
            match asked {
                Ok(addresses) => {
                    *known = Named {
                        addresses,
                        asked: t,
                    }
                }
                Err(why) if known.addresses.is_empty() => return Err(why),
                Err(_) => {}
            }
        }
        Ok((known.addresses.clone(), *port))
    }

    /// A connection to `service`, at the first of its addresses that answers.
    fn connect(&mut self, service: Service) -> Result<u32> {
        let (addresses, port) = self.addresses(service)?;
        let mut last = Error::What("the service has no address");
        for address in addresses.into_iter().take(3) {
            match self.wire.connect(address, port) {
                Ok(id) => return Ok(id),
                Err(why) => last = why,
            }
        }
        Err(last)
    }
}

impl Network for Reach<'_> {
    type Connection<'a>
        = Tcp<'a>
    where
        Self: 'a;

    fn open(&mut self, service: Service) -> Result<Tcp<'_>> {
        let id = self.connect(service)?;
        Ok(Tcp {
            wire: &mut self.wire,
            id,
            end: millis() + EXCHANGE,
            keep: false,
        })
    }

    fn clock(&self) -> u64 {
        wall_seconds().unwrap_or(0)
    }
}

/// The vault's connection between signatures.
struct Kept {
    id: u32,
    link: Link,
    made: u64,
    used: u64,
}

/// The vault, logged in to.
struct Vault<'s> {
    reach: Reach<'s>,
    client: Client,
    session: Option<Session>,
    kept: Option<Kept>,
    /// When the next login may be tried.
    login_at: u64,
    /// The second signatures were last asked in, and how many it had.
    second: (u64, u32),
    signed: u64,
    failed: u64,
    /// How long the last signature took, the longest, and all, milliseconds.
    took: u64,
    slowest: u64,
    total: u64,
    /// Logins, connections to the vault, and signatures refused for asking
    /// more than [`PER_SECOND`].
    logins: u64,
    connections: u64,
    limited: u64,
}

impl Vault<'_> {
    /// A token good to use now.
    fn session(&mut self) -> Result<()> {
        let clock = self.reach.clock();
        if self.session.as_ref().is_some_and(|had| had.fresh(clock)) {
            return Ok(());
        }
        if millis() < self.login_at {
            return Err(Error::What("waiting to log in again"));
        }
        self.login_at = millis() + AGAIN;
        self.client.set_time(clock)?;
        self.session = None;
        let settings = self.reach.settings;
        self.session = Some(login(&mut self.reach, &self.client, settings, &RANDOM)?);
        self.logins += 1;
        Ok(())
    }

    /// Between requests: the token renewed before it is needed, and the kept
    /// connection given up once it is too old to use.
    fn idle(&mut self) -> Result<()> {
        let t = millis();
        if self.kept.as_ref().is_some_and(|kept| !usable(kept, t)) {
            self.drop_kept();
        }
        self.session()
    }

    fn drop_kept(&mut self) {
        if let Some(kept) = self.kept.take() {
            self.reach.wire.net.close(kept.id);
            let _ = self.reach.wire.turn();
        }
    }

    /// A signature by `key` over `digest`; a token the vault no longer takes is replaced
    /// once, so that the visitor who meets it is served all the same.
    fn sign(&mut self, key: &str, digest: &[u8; 48]) -> Result<Vec<u8>> {
        self.session()?;
        match self.sign_once(key, digest) {
            Err(Error::Status(401)) => {
                self.session = None;
                self.session()?;
                self.sign_once(key, digest)
            }
            answered => answered,
        }
    }

    fn sign_once(&mut self, key: &str, digest: &[u8; 48]) -> Result<Vec<u8>> {
        let kept = self.kept.take();
        if let Some(kept) = kept {
            if usable(&kept, millis()) {
                match self.sign_on(kept.id, kept.link, kept.made, key, digest) {
                    // The vault had let go of it, or it failed: once more, anew.
                    Err(Error::What(_)) => {}
                    answered => return answered,
                }
            } else {
                self.reach.wire.net.close(kept.id);
            }
        }
        self.client.set_time(self.reach.clock())?;
        let link = self.client.link(&self.reach.settings.vault.0)?;
        let id = self.reach.connect(Service::Vault)?;
        self.connections += 1;
        self.sign_on(id, link, millis(), key, digest)
    }

    /// Sign over the connection `id`, and keep it if it lives on.
    fn sign_on(
        &mut self,
        id: u32,
        mut link: Link,
        made: u64,
        key: &str,
        digest: &[u8; 48],
    ) -> Result<Vec<u8>> {
        let clock = self.reach.clock();
        let settings = self.reach.settings;
        let mut stream = Tcp {
            wire: &mut self.reach.wire,
            id,
            end: millis() + EXCHANGE,
            keep: false,
        };
        let session = self.session.as_mut().ok_or(Error::What("no login"))?;
        let answered = session.sign_digest(settings, key, clock, digest, |request| {
            link.request(&mut stream, request)
        });
        stream.keep = answered.is_ok() && link.is_open();
        let keep = stream.keep;
        drop(stream);
        if keep {
            self.kept = Some(Kept {
                id,
                link,
                made,
                used: millis(),
            });
        }
        answered
    }
}

/// The holder's side of the `keys` link.
struct Holder<'s> {
    vault: Vault<'s>,
    spki: Vec<u8>,
}

impl Holder<'_> {
    /// The answer to one request.
    fn serve(&mut self, request: &[u8]) -> Vec<u8> {
        let answer = match parse_request(request) {
            Ok(Request::Public { key: KEY }) => Ok(self.spki.clone()),
            Ok(Request::SignTls13Server {
                key: KEY,
                transcript_hash,
            }) => self.sign(transcript_hash),
            Ok(_) => Err(Refusal::NotGranted),
            Err(refusal) => Err(refusal),
        };
        encode_response(answer.as_deref().map_err(|refusal| *refusal))
    }

    fn sign(&mut self, transcript_hash: &[u8]) -> core::result::Result<Vec<u8>, Refusal> {
        let vault = &mut self.vault;
        let began = millis();
        let second = began / 1000;
        if vault.second.0 != second {
            vault.second = (second, 0);
        }
        if vault.second.1 >= PER_SECOND {
            vault.limited += 1;
            return Err(Refusal::RateLimited);
        }
        vault.second.1 += 1;
        let content = ferrgate_keyproto::server_verify_content(transcript_hash);
        let digest: [u8; 48] = sha2::Sha384::digest(&content).into();
        match vault.sign(&vault.reach.settings.key, &digest) {
            Ok(signature) => {
                vault.signed += 1;
                vault.took = millis().saturating_sub(began);
                vault.slowest = vault.slowest.max(vault.took);
                vault.total += vault.took;
                if vault.signed == 1 {
                    ferrix_rt::notice!(
                        "fg-keys-oci: first signature by the vault, in {} ms",
                        vault.took
                    );
                }
                Ok(signature)
            }
            Err(why) => {
                vault.failed += 1;
                if vault.failed.is_power_of_two() {
                    ferrix_rt::notice!(
                        "fg-keys-oci: no signature, {} so far: {}",
                        vault.failed,
                        said(why)
                    );
                }
                Err(Refusal::SigningFailed)
            }
        }
    }
}

const fn usable(kept: &Kept, t: u64) -> bool {
    t.saturating_sub(kept.used) < QUIET && t.saturating_sub(kept.made) < AGE
}

fn said(why: Error) -> String {
    match why {
        Error::Status(status) => format!("the service answered {status}"),
        Error::What(what) => what.into(),
    }
}

/// A handed file as text.
pub fn text(file: Option<&Vmo<Kernel>>) -> Option<String> {
    let file = file?;
    let size = usize::try_from(file.size().ok()?).ok()?.min(LONGEST);
    let mut bytes = vec![0_u8; size];
    file.read(&mut bytes, 0).ok()?;
    let end = bytes.iter().rposition(|&byte| byte != 0)? + 1;
    bytes.truncate(end);
    String::from_utf8(bytes).ok()
}

fn main(bootstrap: ferrix_rt::Bootstrap) -> i32 {
    match run(bootstrap) {
        Ok(never) => match never {},
        Err(why) => {
            ferrix_rt::notice!("fg-keys-oci: {why}");
            1
        }
    }
}

fn run(bootstrap: ferrix_rt::Bootstrap) -> core::result::Result<core::convert::Infallible, String> {
    let mut unit = Unit::start(bootstrap)?;
    let settings = text(unit.handed.first()).ok_or("no settings were handed to it")?;
    let settings =
        Settings::parse(&settings).map_err(|why| format!("its settings are refused: {}", why.0))?;
    let chain = text(unit.handed.get(1)).ok_or("no certificate chain was handed to it")?;
    let leaf = certificates(&chain)
        .into_iter()
        .next()
        .ok_or("the chain is empty")?;
    let spki = ferrgate_keys::csr::certificate_spki(&leaf)
        .map_err(|_| "the chain's leaf did not read")?
        .to_vec();
    // fg-tls's, and fg-quic's where the service has one.
    let keys: Vec<Channel<Kernel>> = ["keys", "keys-quic"]
        .into_iter()
        .filter_map(|name| unit.end(name))
        .collect();
    if keys.is_empty() {
        return Err("no `keys` link".into());
    }
    // fg-files', which asks for a newer site and says its facts.
    let mut links = keys;
    let content = unit.end("content").map(|link| {
        links.push(link);
        links.len() - 1
    });
    let end = unit.net_end().ok_or("no `net` end: it has no ports")?;
    let bell = Bell::new(3)?;
    let ring = Ring::take(end, bell.port(), "fg-keys-oci")?;
    let plan = Plan {
        mac: ring.mac,
        mtu: ring.mtu,
        steered: Vec::new(),
        steered_udp: Vec::new(),
        listeners: Vec::new(),
        upstreams: Vec::new(),
        outbound: Some(PORTS),
    };
    let mut secret = [0_u8; 32];
    RANDOM.fill(&mut secret).map_err(|_| "no random bytes")?;
    let net = Net::new(plan, &secret).map_err(|_| "its network plan was refused")?;
    let client =
        Client::new(&RANDOM, &settings.root, wall_seconds().unwrap_or(0), false).map_err(said)?;
    let vault = Vault {
        reach: Reach {
            wire: Wire { ring, net, bell },
            settings: &settings,
            named: Default::default(),
        },
        client,
        session: None,
        kept: None,
        login_at: 0,
        second: (0, 0),
        signed: 0,
        failed: 0,
        took: 0,
        slowest: 0,
        total: 0,
        logins: 0,
        connections: 0,
        limited: 0,
    };
    if ferrgate_keyproto::p384_point_of_spki(&spki).is_none() {
        return Err("the leaf's key is not P-384".into());
    }
    let mut errands = Errands::new(&settings, &chain, &leaf)?;
    let mut holder = Holder { vault, spki };
    ferrix_rt::notice!(
        "fg-keys-oci start {}: the web key is in the vault at {}; serving fg-tls",
        unit.generation,
        settings.vault.0
    );
    let mut facts = unit.facts();
    let mut request = vec![0_u8; 4096];
    let mut lines = vec![0_u8; 65_536];
    let (mut logged_in, mut refused) = (false, 0_u64);
    loop {
        let mut moved = false;
        // One of each in turn, so that neither starves the other.
        for (at, link) in links.iter().enumerate() {
            let Some((length, _)) = read(link, &mut request)? else {
                continue;
            };
            moved = true;
            let asked = request.get(..length).unwrap_or(&[]);
            if let Some(ask) = Ask::decode(asked) {
                let _ = link.write(&ask.answer(errands.latest(ask.what)));
            } else if content != Some(at) {
                let _ = link.write(&holder.serve(asked));
            } else if let Some(status) = facts.link() {
                let _ = status.write(&encode_for("files", asked));
            }
        }
        // The access log's lines, by way of fg-status.
        if let Some(status) = facts.link() {
            while let Some((length, _)) = read(status, &mut lines)? {
                errands.log(lines.get(..length).unwrap_or(&[]));
            }
        }
        let vault = &mut holder.vault;
        errands.read_journal(vault.reach.clock());
        let errand = errands.facts();
        let mut own = vec![
            vault.signed,
            vault.failed,
            vault.took,
            vault.slowest,
            vault.total,
            vault.logins,
            vault.connections,
            vault.limited,
        ];
        own.extend_from_slice(&errand);
        facts.tell(&own);
        moved |= vault.reach.wire.turn().map_err(said)?;
        if vault.reach.wire.net.current_lease().is_some() {
            let waiting = millis() < vault.login_at;
            match vault.idle() {
                Ok(()) if !logged_in => {
                    logged_in = true;
                    ferrix_rt::notice!("fg-keys-oci: logged in as this machine");
                }
                Err(why) if !waiting => {
                    logged_in = false;
                    refused += 1;
                    if refused.is_power_of_two() {
                        ferrix_rt::notice!(
                            "fg-keys-oci: no login, {refused} so far: {}",
                            said(why)
                        );
                    }
                }
                _ => {}
            }
            // Visitors first: an errand only when nobody asked for anything.
            if logged_in && !moved {
                errands.run(vault, facts.link());
            }
        }
        if !moved {
            vault
                .reach
                .wire
                .sleep(&links, now().saturating_add(CEILING));
        }
    }
}
