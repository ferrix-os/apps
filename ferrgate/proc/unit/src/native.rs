//! A unit's start, taken on a kernel's target.

use alloc::string::String;
use alloc::vec::Vec;

use ferrgate_proto::{MOST, Message, decode, encode};
use ferrgate_ring::{Reader, Shared, Writer};
use ferrgate_shm::{Region, size_for};
use ferrix_rt::native::channel::{Channel, ReadError};
use ferrix_rt::native::handle::{Deadline, Object as _, OwnedHandle};
use ferrix_rt::native::vmo::Vmo;
use ferrix_rt::native::{Error, Handle, Requested, Signals};
use ferrix_rt::{Bootstrap, Kernel};

use crate::{END, HEAD, MOST_ENDS, parse};

/// The monotonic clock, in nanoseconds.
#[must_use]
pub fn now() -> u64 {
    ferrix_rt::native::lift_calls::clock_read(Kernel, 0).unwrap_or(0)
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
    ends: Vec<(String, bool, Option<Channel<Kernel>>)>,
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
        // The job is held for the process's life: dropping it would close it.
        core::mem::forget(take(0));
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
        })
    }

    /// Take the channel end of the next link named `name` not yet taken: a
    /// unit may have several of one name (fg-http's `plain` from fg-tls and
    /// from a cleartext listener's fg-net).
    pub fn end(&mut self, name: &str) -> Option<Channel<Kernel>> {
        self.ends
            .iter_mut()
            .find(|(each, _, end)| each == name && end.is_some())
            .and_then(|(_, _, end)| end.take())
    }
}

/// The unit's plan, from its first handed file: `None`, each problem said
/// on the log under `who`, when there is none or it is not a good one.
#[must_use]
pub fn plan(unit: &Unit, who: &str) -> Option<ferrgate_fgconf::plan::Plan> {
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
    match crate::config::read_plan(&bytes) {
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
