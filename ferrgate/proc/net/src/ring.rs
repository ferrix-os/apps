//! A unit on the real network (Ferrix's NS-6a, `NATIVE-SERVICES-NET.md`
//! §2-§5): its `net` end, which the manager hands it as the kernel's pair
//! with `netd`. It says `UNIT_HELLO`, takes the fresh ring `netd` offers as a
//! partition's core takes one, and follows the lease: `ADDRESS` brings its
//! address up, `ADDRESS_GONE` takes it down. `netd` steers to it the frames
//! for the ports its service declared, and nothing else. A `netd` that is
//! started again says `AGAIN` and offers its own ring, and the connections
//! stay (`NATIVE-SERVICES-NET.md` §2). Adapted from the
//! platform's `service-echo` unit, the reference for the unit's side.

use alloc::vec::Vec;

use crate::{Lease, LeaseSix, Net};
use ferrix_blkclient::{Mapped, Shared, held_mapping};
use ferrix_native_abi::handle::Handle;
use ferrix_native_abi::rights::Requested;
use ferrix_native_abi::signals::Signals;
use ferrix_netring::control::{Hello, MAX_MESSAGE, Message, PORT_RIGHTS, VMO_RIGHTS};
use ferrix_netring::kernel::{Completed, KernelSide};
use ferrix_netring::layout::{Op, Status};
use ferrix_netring::{RingMemory, Wait};
use ferrix_netswitch::unit::{Said, Six};
use ferrix_rt::Kernel;
use ferrix_rt::native::channel::Channel;
use ferrix_rt::native::handle::{Deadline, Object as _, OwnedHandle};
use ferrix_rt::native::port::Port;
use ferrix_rt::native::vmo::Vmo;

use ferrgate_unit::now;

/// How long to wait for `netd`'s ring, in nanoseconds.
const PATIENCE: u64 = 60_000_000_000;
/// Completions taken a turn.
const BUDGET: usize = 32;

/// The ring's memory, in the net ring's trait.
struct Memory(Shared);

impl RingMemory for Memory {
    fn read_u8(&self, offset: usize) -> u8 {
        ferrix_blkclient::RingMemory::read_u8(&self.0, offset)
    }

    fn write_u8(&mut self, offset: usize, value: u8) {
        ferrix_blkclient::RingMemory::write_u8(&mut self.0, offset, value);
    }

    fn barrier(&self) {
        ferrix_blkclient::RingMemory::barrier(&self.0);
    }

    fn read_u16(&self, offset: usize) -> u16 {
        ferrix_blkclient::RingMemory::read_u16(&self.0, offset)
    }

    fn read_u32(&self, offset: usize) -> u32 {
        ferrix_blkclient::RingMemory::read_u32(&self.0, offset)
    }

    fn write_u16(&mut self, offset: usize, value: u16) {
        ferrix_blkclient::RingMemory::write_u16(&mut self.0, offset, value);
    }

    fn write_u32(&mut self, offset: usize, value: u32) {
        ferrix_blkclient::RingMemory::write_u32(&mut self.0, offset, value);
    }
}

/// The memory of the ring this process has, mapped here for its life. A unit
/// has no way to unmap it, so a `netd` that takes another's place is given it
/// for its own ring.
struct Room {
    /// The ring's object and its data's, to give again.
    own: [OwnedHandle<Kernel>; 2],
    mapped: [Mapped<Kernel>; 2],
    /// Both as memory, while no ring is in them.
    free: Option<[Shared; 2]>,
}

impl Room {
    /// What `netd` offered, held and mapped.
    fn take(ring: OwnedHandle<Kernel>, data: OwnedHandle<Kernel>) -> Result<Room, &'static str> {
        let map = |one: &OwnedHandle<Kernel>| {
            let copy = one
                .duplicate(Requested::Exactly(VMO_RIGHTS))
                .map_err(|_| "the ring's rights")?;
            held_mapping(Vmo::from_owned(copy)).ok_or("the ring did not map")
        };
        let ((ring_map, ring_memory), (data_map, data_memory)) = (map(&ring)?, map(&data)?);
        Ok(Room {
            own: [ring, data],
            mapped: [ring_map, data_map],
            free: Some([ring_memory, data_memory]),
        })
    }

    /// Copies of both, for the `netd` that asks.
    fn again(&self) -> Option<[OwnedHandle<Kernel>; 2]> {
        let copy = |one: &OwnedHandle<Kernel>| one.duplicate(Requested::Exactly(VMO_RIGHTS)).ok();
        let [ring, data] = &self.own;
        Some([copy(ring)?, copy(data)?])
    }
}

/// A ring in use.
struct Live {
    side: KernelSide,
    memory: Memory,
    data: Shared,
    bell: Port<Kernel>,
    slot_bytes: usize,
    entries: u32,
}

/// What `netd` said of the machine's addresses.
enum News {
    Four(Said),
    Six(Six),
}

/// One message, its handles owned.
struct Heard {
    bytes: [u8; MAX_MESSAGE],
    length: usize,
    handles: [Option<OwnedHandle<Kernel>>; 3],
}

impl Heard {
    /// The next message on `channel`, if one is there.
    fn on(channel: &Channel<Kernel>) -> Option<Heard> {
        let mut bytes = [0_u8; MAX_MESSAGE];
        let mut handles = [Handle::INVALID; 3];
        let got = channel.read(&mut bytes, &mut handles).ok()?;
        let mut left = got.handles;
        let handles = handles.map(|handle| {
            left = left.checked_sub(1)?;
            Some(OwnedHandle::from_raw(Kernel, handle))
        });
        Some(Heard {
            bytes,
            length: got.bytes,
            handles,
        })
    }

    fn said(&self) -> &[u8] {
        self.bytes.get(..self.length).unwrap_or(&[])
    }
}

/// The key a `netd`'s own channel wakes the unit's port with: no link's, and
/// neither of the ring's doorbells.
const KEY_OWN: u64 = 3;
/// How often the first ring is looked for while it is waited for: it may come
/// on either of two channels.
const LOOK: u64 = 10_000_000;

/// fg-net's side of `netd`'s ring, whichever `netd` is running. One that takes
/// another's place says `AGAIN`, and its ring follows: until then there is no
/// wire, and the stack above keeps its connections, as over a cable pulled and
/// put back.
pub struct Ring {
    /// The kernel's pair: where the machine's first `netd` speaks, and where a
    /// later one only says `AGAIN`.
    pair: Channel<Kernel>,
    /// A later `netd`'s own channel: the last `AGAIN`'s.
    own: Option<Channel<Kernel>>,
    /// The unit's port: for the ring's doorbells, and `own`'s messages.
    port: Port<Kernel>,
    who: &'static str,
    live: Option<Live>,
    /// The ring's memory, whoever it is shared with.
    room: Option<Room>,
    news: Vec<News>,
    /// Why no ring can be used any more.
    broke: Option<&'static str>,
    /// The interface's MAC, as `netd` gives it.
    pub mac: [u8; 6],
    /// Its MTU.
    pub mtu: u32,
    frame: Vec<u8>,
    /// Frames and bytes in, then out.
    pub moved: [u64; 4],
    done: [Completed; BUDGET],
}

impl Ring {
    /// Say `UNIT_HELLO` on `end` and take the ring `netd` answers with,
    /// its doorbells to `port`; the log calls the unit `who`.
    ///
    /// # Errors
    ///
    /// What failed, for the log.
    pub fn take(
        end: Channel<Kernel>,
        port: &Port<Kernel>,
        who: &'static str,
    ) -> Result<Ring, &'static str> {
        end.write(&Said::Hello.encode())
            .map_err(|_| "its UNIT_HELLO was not taken")?;
        let port = port
            .as_owned()
            .duplicate(Requested::Same)
            .map_err(|_| "no port for the ring")?;
        let mut ring = Ring {
            pair: end,
            own: None,
            port: Port::from_owned(port),
            who,
            live: None,
            room: None,
            news: Vec::new(),
            broke: None,
            mac: [0; 6],
            mtu: 0,
            frame: Vec::new(),
            moved: [0; 4],
            done: [Completed {
                slot: 0,
                op: Op::Receive,
                length: 0,
                status: Status::Ok,
            }; BUDGET],
        };
        let until = now().saturating_add(PATIENCE);
        loop {
            let _ = ring.hear();
            if let Some(why) = ring.broke {
                return Err(why);
            }
            if ring.live.is_some() {
                return Ok(ring);
            }
            let at = now();
            if at >= until {
                return Err("no ring from netd");
            }
            let _ = ring
                .own
                .as_ref()
                .unwrap_or(&ring.pair)
                .wait_one(Signals::READABLE, Deadline::At(at.saturating_add(LOOK)));
        }
    }

    /// The end the kernel's pair gives this unit, for the bell. What a later
    /// `netd` says on its own channel rings the unit's port by itself.
    #[must_use]
    pub const fn end(&self) -> &Channel<Kernel> {
        &self.pair
    }

    /// What `netd` said, on the pair and on its own channel: whether anything.
    fn hear(&mut self) -> bool {
        let mut any = false;
        while let Some(heard) = Heard::on(&self.pair) {
            any = true;
            if Said::parse(heard.said()) == Some(Said::Again) {
                let [Some(own), ..] = heard.handles else {
                    continue;
                };
                self.again(Channel::from_owned(own));
            } else {
                self.take_in(heard);
            }
        }
        let mut more = false;
        while let Some(heard) = self.own.as_ref().and_then(Heard::on) {
            more = true;
            self.take_in(heard);
        }
        if more {
            self.arm();
        }
        any || more
    }

    /// Another `netd` than before, which speaks on `own`: nothing the last one
    /// said stands. Its ring is over, its memory the next one's.
    fn again(&mut self, own: Channel<Kernel>) {
        self.let_go();
        self.news.clear();
        self.own = Some(own);
        self.arm();
        let hello = Said::Hello.encode();
        let sent = match (self.room.as_ref().and_then(Room::again), &self.own) {
            (Some(memory), Some(own)) => own.write_with(&hello, memory).is_ok(),
            (None, Some(own)) => own.write(&hello).is_ok(),
            (_, None) => false,
        };
        ferrix_rt::notice!("{}: another netd, answered: {sent}", self.who);
    }

    /// The ring in use, if any, is over: its memory is free for the next.
    fn let_go(&mut self) {
        if let (Some(live), Some(room)) = (self.live.take(), &mut self.room) {
            room.free = Some([live.memory.0, live.data]);
        }
    }

    /// Wake the unit's port at the next message on `own`: once for each time
    /// it was read empty, since a wait fires once.
    fn arm(&self) {
        if let Some(own) = &self.own {
            let _ = own.wait_async(&self.port, Signals::READABLE, KEY_OWN);
        }
    }

    /// One message from the `netd` that runs: its ring, or news of an address.
    fn take_in(&mut self, heard: Heard) {
        if let Some(six) = Six::parse(heard.said()) {
            self.news.push(News::Six(six));
        } else if let Some(said @ (Said::Address { .. } | Said::Gone)) = Said::parse(heard.said()) {
            self.news.push(News::Four(said));
        } else if let Ok(Message::Hello(hello)) = Message::decode(heard.said())
            && let Err(why) = self.take_ring(&hello, heard.handles)
        {
            self.broke = Some(why);
        }
    }

    /// The ring `netd` offers as `hello`: with its memory, or with the bell
    /// alone, in the memory this unit gave it.
    fn take_ring(
        &mut self,
        hello: &Hello,
        handles: [Option<OwnedHandle<Kernel>>; 3],
    ) -> Result<(), &'static str> {
        self.let_go();
        let bell = match handles {
            [Some(ring), Some(data), Some(bell)] => {
                self.room = Some(Room::take(ring, data)?);
                bell
            }
            [Some(bell), None, None] => bell,
            _ => return Err("netd's ring came without its handles"),
        };
        let room = self.room.as_mut().ok_or("netd's ring has no memory")?;
        let [ring, data] = room.free.take().ok_or("netd's ring has no memory")?;
        let bell = bell
            .replace(Requested::Exactly(PORT_RIGHTS))
            .map_err(|_| "the bell's rights")?;
        // The stack above has its interface for good.
        if self.mtu != 0 && (self.mac, self.mtu) != (hello.interface.mac, hello.interface.mtu) {
            return Err("netd's ring is another interface's");
        }
        let [ring_map, data_map] = &room.mapped;
        let memory = Memory(ring);
        let side = KernelSide::attach(&memory, ring_map.bytes(), data_map.bytes())
            .map_err(|_| "the ring is not one")?;
        let given = self
            .port
            .as_owned()
            .duplicate(Requested::Exactly(PORT_RIGHTS))
            .map_err(|_| "no port to give netd")?;
        let mut out = [0_u8; MAX_MESSAGE];
        let length = Message::Ready
            .encode(&mut out)
            .map_err(|_| "no READY to say")?;
        // Not taken only by a `netd` that has ended since: the next one says
        // `AGAIN`.
        let _ = self
            .own
            .as_ref()
            .unwrap_or(&self.pair)
            .write_with(out.get(..length).unwrap_or(&[]), [given]);
        let slot_bytes = usize::try_from(hello.slot_bytes).unwrap_or(0);
        self.frame.resize(slot_bytes, 0);
        (self.mac, self.mtu) = (hello.interface.mac, hello.interface.mtu);
        self.live = Some(Live {
            side,
            memory,
            data,
            bell: Port::from_owned(bell),
            slot_bytes,
            entries: hello.entries,
        });
        Ok(())
    }

    /// What `netd` said since the last turn, the lease told to `net`: whether
    /// anything was said.
    pub fn lease(&mut self, net: &mut Net) -> bool {
        let any = self.hear();
        for news in core::mem::take(&mut self.news) {
            match news {
                News::Six(Six(known)) => {
                    match known {
                        Some(known) => ferrix_rt::notice!(
                            "{}: netd's IPv6 address: {}",
                            self.who,
                            core::net::Ipv6Addr::from(known.address)
                        ),
                        None => ferrix_rt::notice!("{}: netd's IPv6 address is gone", self.who),
                    }
                    net.lease_six(known.map(|known| LeaseSix {
                        address: known.address,
                        router: known.router,
                    }));
                }
                News::Four(Said::Address {
                    address,
                    prefix,
                    router,
                }) => {
                    let [a, b, c, d] = address;
                    ferrix_rt::notice!("{}: netd's lease: {a}.{b}.{c}.{d}/{prefix}", self.who);
                    net.lease(Lease {
                        address,
                        prefix,
                        router: (router != [0; 4]).then_some(router),
                    });
                }
                News::Four(_) => {
                    ferrix_rt::notice!("{}: netd's lease is gone", self.who);
                    net.lease_gone();
                }
            }
        }
        any
    }

    /// Frames from the ring into the stack, and receive slots given back:
    /// whether any came.
    ///
    /// # Errors
    ///
    /// The ring is broken.
    pub fn frames_in(&mut self, net: &mut Net, millis: u64) -> Result<bool, &'static str> {
        if let Some(why) = self.broke {
            return Err(why);
        }
        let Some(live) = &mut self.live else {
            return Ok(false);
        };
        while live.side.outstanding() < live.entries / 2 {
            let Some(slot) = live.side.free_slot() else {
                break;
            };
            if live
                .side
                .submit(&mut live.memory, slot, Op::Receive, 0)
                .is_err()
            {
                break;
            }
        }
        let drained = live
            .side
            .drain(&mut live.memory, &mut self.done)
            .map_err(|_| "netd's ring broke")?;
        let mut moved = false;
        for one in self.done.iter().take(drained.taken) {
            if one.op != Op::Receive || one.status != Status::Ok {
                continue;
            }
            let length = usize::try_from(one.length)
                .unwrap_or(0)
                .min(live.slot_bytes);
            let offset = usize::try_from(one.slot)
                .unwrap_or(0)
                .saturating_mul(live.slot_bytes);
            let Some(room) = self.frame.get_mut(..length) else {
                continue;
            };
            if live.data.copy_out(offset, room) {
                let [frames, bytes, ..] = &mut self.moved;
                *frames = frames.saturating_add(1);
                *bytes = bytes.saturating_add(u64::from(one.length));
                net.frame_in(room, millis);
                moved = true;
            }
        }
        Ok(moved || drained.taken > 0)
    }

    /// Frames from the stack onto the ring: whether any went. Between two
    /// `netd`s they are dropped, as a cable pulled drops them, and TCP sends
    /// them again.
    pub fn frames_out(&mut self, net: &mut Net, millis: u64) -> bool {
        let mut moved = false;
        while let Some((_, frame)) = net.transmit(millis) {
            moved = true;
            let Some(live) = &mut self.live else {
                continue;
            };
            let Some(slot) = live.side.free_slot() else {
                // The ring is full: the frame is dropped, as a wire drops
                // one, and TCP sends it again.
                break;
            };
            let offset = usize::try_from(slot)
                .unwrap_or(0)
                .saturating_mul(live.slot_bytes);
            if frame.len() <= live.slot_bytes && live.data.copy_in(offset, &frame) {
                let [_, _, frames, bytes] = &mut self.moved;
                *frames = frames.saturating_add(1);
                *bytes = bytes.saturating_add(u64::try_from(frame.len()).unwrap_or(0));
                let _ = live.side.submit(
                    &mut live.memory,
                    slot,
                    Op::Transmit,
                    u32::try_from(frame.len()).unwrap_or(0),
                );
            }
        }
        if let Some(live) = &mut self.live
            && let Some(bell) = live.side.publish(&mut live.memory)
        {
            let _ = live.bell.queue(bell.key(), bell.packet().data);
        }
        moved
    }

    /// Before a sleep: whether `netd` has already completed something, so
    /// the unit must not sleep.
    pub fn pending(&mut self) -> bool {
        self.live.as_mut().is_some_and(|live| {
            matches!(
                live.side.prepare_to_sleep(&mut live.memory),
                Ok(Wait::Pending(_))
            )
        })
    }

    /// After a sleep.
    pub fn woke(&mut self) {
        if let Some(live) = &mut self.live {
            live.side.woke(&mut live.memory);
        }
    }
}
