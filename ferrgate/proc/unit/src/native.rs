//! A unit's start, taken on a kernel's target.

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use ferrgate_latest::{Fetch, Got, What};
use ferrgate_proto::{MOST, Message, decode, encode};
use ferrgate_ring::{Reader, Shared, Writer};
use ferrgate_shm::{Region, size_for};
use ferrix_rt::native::channel::{Channel, ReadError};
use ferrix_rt::native::handle::{Deadline, Object as _, OwnedHandle};
use ferrix_rt::native::job::{Job, Resource};
use ferrix_rt::native::vmo::Vmo;
use ferrix_rt::native::{Error, Handle, Requested, Signals};
use ferrix_rt::{Bootstrap, Kernel};

use crate::{END, FACTS_LINK, HEAD, MOST_ENDS, encode_facts, parse};

/// The monotonic clock, in nanoseconds.
#[must_use]
pub fn now() -> u64 {
    ferrix_rt::native::lift_calls::clock_read(Kernel, 0).unwrap_or(0)
}

/// The wall clock in whole seconds since the epoch: `CLOCK_READ` question 1
/// (Ferrix's NATIVE-SERVICES.md §8, NS-11a), or `None` where the kernel refuses
/// it: unset (`BAD_STATE`), a kernel before NS-11a (`INVALID_ARGS`) or one that
/// does not answer `CLOCK_READ` (`ENOSYS`). Untrusted: the RTC's time at boot,
/// never corrected. Good for a `Date` header; never for a certificate or an
/// expiry another component relies on.
#[must_use]
pub fn wall_seconds() -> Option<u64> {
    // `CLOCK_REALTIME_SECONDS`, by number: the apps build against kernels
    // older than the constant.
    ferrix_rt::native::lift_calls::clock_read(Kernel, 1).ok()
}

/// The unit's sleeps so far, and how long they took in nanoseconds: one
/// program is one unit.
static WAKES: AtomicU64 = AtomicU64::new(0);
static ASLEEP: AtomicU64 = AtomicU64::new(0);

/// Sleep by `wait`, counted for the unit's facts.
pub fn asleep<T>(wait: impl FnOnce() -> T) -> T {
    let began = now();
    let woke = wait();
    let _ = ASLEEP.fetch_add(now().saturating_sub(began), Ordering::Relaxed);
    let _ = WAKES.fetch_add(1, Ordering::Relaxed);
    woke
}

/// Wait `nanos` on a channel nobody writes.
pub fn sleep(nanos: u64) {
    if let Ok((quiet, _other)) = ferrix_rt::native::channel::create(Kernel) {
        let _ = quiet.wait_one(Signals::READABLE, Deadline::At(now().saturating_add(nanos)));
    }
}

/// A unit, started: its number, its handed files, its channel ends by name.
#[derive(Debug)]
pub struct Unit {
    /// The service's start number.
    pub generation: u32,
    /// The handed files, sealed.
    pub handed: Vec<Vmo<Kernel>>,
    ends: Vec<(String, u8, Option<Channel<Kernel>>)>,
    job: Option<Job<Kernel>>,
}

impl Unit {
    /// Read the start from `bootstrap`, put the debug log to use, and take
    /// every handle.
    ///
    /// # Errors
    ///
    /// What was wrong with the start, for the log.
    pub fn start(bootstrap: Bootstrap) -> Result<Unit, &'static str> {
        let start = bootstrap.ok_or("no bootstrap channel: not started as a unit")?;
        start
            .wait_one(Signals::READABLE | Signals::PEER_CLOSED, Deadline::Never)
            .map_err(|_| "the bootstrap channel failed")?;
        let mut bytes = [0_u8; HEAD + MOST_ENDS * END];
        let mut handles = [Handle::INVALID; 2 + 4 + MOST_ENDS];
        let got = start
            .read(&mut bytes, &mut handles)
            .map_err(|_| "the start did not read")?;
        let take = |at: usize| {
            OwnedHandle::from_raw(Kernel, handles.get(at).copied().unwrap_or(Handle::INVALID))
        };
        let log = handles.get(1).copied().unwrap_or(Handle::INVALID);
        ferrix_rt::log::use_debug_log(log);
        let layout = parse(bytes.get(..got.bytes).unwrap_or(&[]), got.handles)
            .ok_or("the start is not a unit's")?;
        let job = Some(Job::from_owned(take(0)));
        let handed = (0..layout.handed)
            .map(|at| Vmo::from_owned(take(at.saturating_add(2))))
            .collect();
        let first_end = layout.handed.saturating_add(2);
        let ends = layout
            .ends
            .into_iter()
            .enumerate()
            .map(|(at, (name, to))| {
                let end = Channel::from_owned(take(first_end.saturating_add(at)));
                (name, to, Some(end))
            })
            .collect();
        Ok(Unit {
            generation: layout.generation,
            handed,
            ends,
            job,
        })
    }

    /// Take the unit's network end: the kernel's pair with netd (NS-6a),
    /// when its service declared ports.
    pub fn net_end(&mut self) -> Option<Channel<Kernel>> {
        self.ends
            .iter_mut()
            .find(|(_, side, end)| *side == 2 && end.is_some())
            .and_then(|(_, _, end)| end.take())
    }

    /// Only an isolated service with a test wire can grant UDP to fg-net.
    pub fn test_wire(&self) -> bool {
        self.ends.iter().any(|(name, _, _)| name == "wire")
            && !self.ends.iter().any(|(_, side, _)| *side == 2)
    }

    /// Take the channel end of the link named `name`.
    pub fn end(&mut self, name: &str) -> Option<Channel<Kernel>> {
        self.ends
            .iter_mut()
            .find(|(each, _, _)| each == name)
            .and_then(|(_, _, end)| end.take())
    }
}

impl Unit {
    /// What this unit says of itself on its `facts-` link, if its service
    /// gives it one; silent otherwise.
    pub fn facts(&mut self) -> Facts {
        let link = self
            .ends
            .iter_mut()
            .find(|(name, side, _)| *side == 0 && name.starts_with(FACTS_LINK))
            .and_then(|(_, _, end)| end.take());
        Facts {
            link,
            job: self.job.take(),
            began: now(),
            next: 0,
            peak: 0,
            generation: self.generation,
        }
    }

    /// The other units' ends of their `facts-` links, by what follows it.
    pub fn facts_of(&mut self) -> Vec<(String, Channel<Kernel>)> {
        self.ends
            .iter_mut()
            .filter(|(_, side, _)| *side == 1)
            .filter_map(|(name, _, end)| Some((name.strip_prefix(FACTS_LINK)?.into(), end.take()?)))
            .collect()
    }
}

/// A unit's facts, told at most once a second.
#[derive(Debug)]
pub struct Facts {
    link: Option<Channel<Kernel>>,
    /// Held for the process's life: dropping it would close it.
    job: Option<Job<Kernel>>,
    began: u64,
    next: u64,
    peak: u64,
    generation: u32,
}

impl Facts {
    /// Whether anybody listens: a unit that sleeps without end wakes for it.
    #[must_use]
    pub const fn told(&self) -> bool {
        self.link.is_some()
    }

    /// The link itself, for what a unit has to say to that one besides.
    #[must_use]
    pub const fn link(&self) -> Option<&Channel<Kernel>> {
        self.link.as_ref()
    }

    /// What every unit says ([`crate::COMMON`]), of this one now.
    pub fn common(&mut self) -> Vec<u64> {
        let quota = |resource| self.job.as_ref().and_then(|job| job.quota(resource).ok());
        let memory = quota(Resource::Memory);
        let objects = quota(Resource::Objects);
        let refused = [memory, objects, quota(Resource::Tasks)]
            .iter()
            .flatten()
            .fold(0_u64, |all, quota| all.saturating_add(quota.refused));
        let held = memory.map_or(0, |quota| quota.used);
        self.peak = self.peak.max(held);
        let ran = now().saturating_sub(self.began);
        let awake = ran.saturating_sub(ASLEEP.load(Ordering::Relaxed));
        alloc::vec![
            held,
            memory.map_or(0, |quota| quota.limit),
            ran.checked_div(1_000_000).unwrap_or(0),
            self.peak,
            objects.map_or(0, |quota| quota.used),
            refused,
            WAKES.load(Ordering::Relaxed),
            awake.checked_div(1_000_000).unwrap_or(0),
            u64::from(self.generation),
        ]
    }

    /// Whether to collect counters that need a walk of the unit's state.
    #[must_use]
    pub fn due(&self) -> bool {
        self.told() && now() >= self.next
    }

    /// Say this unit's `counters`, if a second has passed. A reader that is
    /// gone or behind costs nothing: the message is dropped.
    pub fn tell(&mut self, counters: &[u64]) {
        if self.link.is_none() {
            return;
        }
        if let Some(message) = self.message(counters)
            && let Some(link) = &self.link
        {
            let _ = link.write(&message);
        }
    }

    /// The message [`Self::tell`] sends, once a second: for a unit that has
    /// another link to who shows it, and says it there.
    pub fn message(&mut self, counters: &[u64]) -> Option<Vec<u8>> {
        let t = now();
        if t < self.next {
            return None;
        }
        self.next = t.saturating_add(1_000_000_000);
        let mut facts = self.common();
        facts.extend_from_slice(counters);
        Some(encode_facts(&facts))
    }
}

/// The doorbell a unit sleeps on: a port with one wait armed on each of its
/// links, so a message on any (a peer's [`ring`], or control) wakes it. The
/// platform has no user signal on an object; a channel message is the
/// doorbell, and the port waits on all the links at once.
pub struct Bell {
    port: ferrix_rt::native::port::Port<Kernel>,
    armed: Vec<bool>,
}

impl core::fmt::Debug for Bell {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Bell")
            .field("armed", &self.armed)
            .finish_non_exhaustive()
    }
}

impl Bell {
    /// A bell for up to `links` links.
    ///
    /// # Errors
    ///
    /// The kernel gave no port.
    pub fn new(links: usize) -> Result<Bell, &'static str> {
        let port = ferrix_rt::native::port::create(Kernel).map_err(|_| "no port for the bell")?;
        Ok(Bell {
            port,
            armed: alloc::vec![false; links],
        })
    }

    /// Its port: for netd's ring's doorbells too (NS-6a's READY gives netd
    /// a duplicate).
    #[must_use]
    pub const fn port(&self) -> &ferrix_rt::native::port::Port<Kernel> {
        &self.port
    }

    /// Sleep until a message is on one of `links` (by its place, as in
    /// [`Bell::new`]) or `deadline` passes: a ceiling, never the latency.
    pub fn wait(&mut self, links: &[&Channel<Kernel>], deadline: u64) {
        // A link past the bell's count would never be armed: grow to it.
        if self.armed.len() < links.len() {
            self.armed.resize(links.len(), false);
        }
        for (at, link) in links.iter().enumerate() {
            if let Some(armed) = self.armed.get_mut(at)
                && !*armed
            {
                let key = u64::try_from(at).unwrap_or(u64::MAX);
                *armed = link
                    .wait_async(&self.port, Signals::READABLE | Signals::PEER_CLOSED, key)
                    .is_ok();
            }
        }
        // A message already there: no sleep (an armed wait may fire only on
        // the next assertion).
        let waiting = links.iter().any(|link| {
            link.wait_one(Signals::READABLE | Signals::PEER_CLOSED, Deadline::At(0))
                .is_ok()
        });
        if waiting {
            return;
        }
        if let Ok(packet) = asleep(|| self.port.wait(Deadline::At(deadline)))
            && let Some(armed) = usize::try_from(packet.key)
                .ok()
                .and_then(|at| self.armed.get_mut(at))
        {
            *armed = false;
        }
    }
}

/// A newer `what` than the version `have`, from the unit at the other end of
/// `link`, if it has one and says so soon: everybody this unit serves waits
/// meanwhile.
///
/// # Errors
///
/// [`Mute`]: the other end answers in another protocol, as a key holder does
/// that watches for nothing. Ask it rarely, if at all.
pub fn newer(
    link: &Channel<Kernel>,
    what: What,
    have: u64,
) -> Result<Option<(u64, Vec<u8>)>, Mute> {
    let mut buffer = alloc::vec![0_u8; ferrgate_latest::LONGEST];
    let mut fetch = Fetch::new(what, have);
    loop {
        link.write(&fetch.ask().encode()).map_err(|_| Mute)?;
        let deadline = now().saturating_add(LATE);
        loop {
            let Some((length, _)) = read(link, &mut buffer).map_err(|_| Mute)? else {
                if now() >= deadline {
                    return Ok(None);
                }
                let signals = Signals::READABLE | Signals::PEER_CLOSED;
                let _ = link.wait_one(signals, Deadline::At(deadline));
                continue;
            };
            match fetch.take(buffer.get(..length).unwrap_or(&[])) {
                Got::Other if buffer.first() == Some(&ferrgate_latest::MARK) => {}
                Got::Other => return Err(Mute),
                Got::Nothing => return Ok(None),
                Got::More => break,
                Got::Whole(version, bytes) => return Ok(Some((version, bytes))),
            }
        }
    }
}

/// How long an answer to [`newer`] is waited for, nanoseconds.
const LATE: u64 = 300_000_000;
/// How often a unit asks, nanoseconds; and one that answered [`Mute`].
pub const ASK_EVERY: u64 = 15_000_000_000;
/// How long a mute one is left alone, nanoseconds.
pub const ASK_MUTE: u64 = 3_600_000_000_000;

/// The other end knows nothing of [`newer`]'s question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mute;

/// Ring the bell of `link`'s peer: records are in its ring.
pub fn ring(link: &Channel<Kernel>) {
    let mut bytes = [0_u8; MOST];
    if let Ok(length) = encode(&Message::Wake, &mut bytes) {
        let _ = link.write(bytes.get(..length).unwrap_or(&[]));
    }
}

/// The unit's plan, from its first handed file: `None`, each problem said
/// on the log under `who`, when there is none or it is not a good one.
#[must_use]
pub fn plan(unit: &Unit, who: &str) -> Option<ferrgate_fgconf::plan::Plan> {
    load(unit, who, false)
}

/// An isolated test service's UDP plan. fg-net checks for an actual test
/// wire and the absence of a netd grant before calling this.
pub fn quic_test_plan(unit: &Unit, who: &str) -> Option<ferrgate_fgconf::plan::Plan> {
    load(unit, who, true)
}

fn load(unit: &Unit, who: &str, wire: bool) -> Option<ferrgate_fgconf::plan::Plan> {
    let Some(file) = unit.handed.first() else {
        ferrix_rt::notice!("{who}: no configuration was handed to it");
        return None;
    };
    let size = file
        .size()
        .ok()
        .and_then(|size| usize::try_from(size).ok())
        .unwrap_or(0)
        .min(crate::config::MOST_BYTES.saturating_add(1));
    let mut bytes = alloc::vec![0_u8; size];
    if file.read(&mut bytes, 0).is_err() {
        ferrix_rt::notice!("{who}: its configuration did not read");
        return None;
    }
    match crate::config::read_for(&bytes, wire) {
        Ok(plan) => Some(plan),
        Err(problems) => {
            for problem in problems {
                ferrix_rt::notice!("{who}: the configuration is refused: {problem}");
            }
            None
        }
    }
}

/// A link's two rings, joined: the one this unit reads and the one it
/// writes.
pub struct Joined {
    /// This unit's side of the ring it reads.
    pub reader: Reader,
    /// This unit's side of the ring it writes.
    pub writer: Writer,
    incoming: Region,
    outgoing: Region,
}

impl Joined {
    /// The memory of the ring this unit reads.
    #[must_use]
    pub const fn incoming(&self) -> Shared<'static> {
        Shared(self.incoming.words())
    }

    /// The memory of the ring this unit writes.
    #[must_use]
    pub const fn outgoing(&self) -> Shared<'static> {
        Shared(self.outgoing.words())
    }
}

/// A message read: its length, and its one handle if it carried one.
pub type Message1 = (usize, Option<OwnedHandle<Kernel>>);

/// The next message on `link`, with at most one handle: `Ok(None)` when
/// there is none now.
///
/// # Errors
///
/// The peer closed the link, or a message did not fit.
pub fn read(link: &Channel<Kernel>, bytes: &mut [u8]) -> Result<Option<Message1>, &'static str> {
    let mut handles = [Handle::INVALID; 1];
    match link.read(bytes, &mut handles) {
        Ok(got) => {
            let handle = handles
                .first()
                .copied()
                .filter(|_| got.handles == 1)
                .map(|raw| OwnedHandle::from_raw(Kernel, raw));
            Ok(Some((got.bytes, handle)))
        }
        Err(ReadError::Failed(Error::ShouldWait)) => Ok(None),
        Err(ReadError::Failed(Error::PeerClosed)) => Err("the peer closed the link"),
        Err(_) => Err("a message did not fit"),
    }
}

/// Make the ring this unit reads, of `capacity` bytes, send it on `link`,
/// and map the one the peer sends back.
///
/// # Errors
///
/// What failed, for the log.
pub fn join(link: &Channel<Kernel>, capacity: usize) -> Result<Joined, &'static str> {
    let incoming = Region::create(capacity).map_err(|_| "no VMO for the ring")?;
    let reader = Reader::create(&mut Shared(incoming.words()), capacity)
        .map_err(|_| "the ring's header did not write")?;
    let copy = incoming
        .vmo()
        .as_owned()
        .duplicate(Requested::Same)
        .map_err(|_| "the ring's VMO did not duplicate")?;
    let mut message = [0_u8; MOST];
    let length = encode(
        &Message::Ring {
            capacity: u32::try_from(capacity).map_err(|_| "a ring too large")?,
        },
        &mut message,
    )
    .map_err(|_| "the Ring message did not encode")?;
    link.write_with(message.get(..length).unwrap_or(&[]), [copy])
        .map_err(|_| "the Ring message did not send")?;
    let deadline = Deadline::At(now().saturating_add(10_000_000_000));
    let _ = link.wait_one(Signals::READABLE | Signals::PEER_CLOSED, deadline);
    let (length, handle) = read(link, &mut message)?.ok_or("the peer sent no ring")?;
    let Ok(Message::Ring { capacity: theirs }) = decode(message.get(..length).unwrap_or(&[]))
    else {
        return Err("the peer's first message was not a ring");
    };
    let handle = handle.ok_or("the peer's ring came without its VMO")?;
    let bytes = usize::try_from(theirs)
        .ok()
        .and_then(size_for)
        .ok_or("the peer's ring is too large")?;
    let outgoing =
        Region::map(Vmo::from_owned(handle), bytes).map_err(|_| "the peer's ring did not map")?;
    let writer =
        Writer::attach(&Shared(outgoing.words())).map_err(|_| "the peer's ring is not a ring")?;
    Ok(Joined {
        reader,
        writer,
        incoming,
        outgoing,
    })
}

/// The largest bundle served.
const MOST_BUNDLE: usize = 268_435_456;

/// The bundle: the sealed data file handed `at` that place, mapped
/// read-only, cut to the length its header says (the rest of its last page
/// is zero).
#[must_use]
pub fn handed_bundle(unit: &Unit, at: usize, who: &str) -> Option<&'static [u8]> {
    let Some(file) = unit.handed.get(at) else {
        ferrix_rt::notice!("{who}: no bundle was handed to it");
        return None;
    };
    let size = file
        .size()
        .ok()
        .and_then(|size| usize::try_from(size).ok())
        .filter(|&size| size > 0 && size <= MOST_BUNDLE)?;
    let Ok(pages) = Region::map_read(file, size) else {
        ferrix_rt::notice!("{who}: the bundle did not map read-only");
        return None;
    };
    let Some(length) = ferrgate_bundle::length(pages) else {
        ferrix_rt::notice!("{who}: the handed file is not a bundle");
        return None;
    };
    let (bundle, rest) = pages.split_at_checked(length)?;
    if rest.iter().any(|&byte| byte != 0) {
        ferrix_rt::notice!("{who}: bytes after the bundle");
        return None;
    }
    Some(bundle)
}
