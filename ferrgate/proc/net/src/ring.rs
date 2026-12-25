//! A unit on the real network (Ferrix's NS-6a, `NATIVE-SERVICES-NET.md`
//! §2-§5): its `net` end, which the manager hands it as the kernel's pair
//! with `netd`. It says `UNIT_HELLO`, takes the fresh ring `netd` offers as a
//! partition's core takes one, and follows the lease: `ADDRESS` brings its
//! address up, `ADDRESS_GONE` takes it down. `netd` steers to it the frames
//! for the ports its service declared, and nothing else. Adapted from the
//! platform's `service-echo` unit, the reference for the unit's side.

use alloc::vec;
use alloc::vec::Vec;

use crate::{Lease, LeaseSix, Net};
use ferrix_blkclient::{Mapped, Shared, held_mapping};
use ferrix_native_abi::handle::Handle;
use ferrix_native_abi::rights::Requested;
use ferrix_native_abi::signals::Signals;
use ferrix_netring::control::{HELLO_RIGHTS, MAX_MESSAGE, Message, PORT_RIGHTS, VMO_RIGHTS};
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

/// fg-net's side of `netd`'s ring.
pub struct Ring {
    end: Channel<Kernel>,
    who: &'static str,
    side: KernelSide,
    memory: Memory,
    data: Shared,
    bell: Port<Kernel>,
    slot_bytes: usize,
    entries: u32,
    /// The interface's MAC, as `netd` gives it.
    pub mac: [u8; 6],
    /// Its MTU.
    pub mtu: u32,
    frame: Vec<u8>,
    /// Frames and bytes in, then out.
    pub moved: [u64; 4],
    done: [Completed; BUDGET],
    /// Kept: the ring and its memory are mapped for the process's life.
    _mapped: [Mapped<Kernel>; 2],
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
        let until = Deadline::At(now().saturating_add(PATIENCE));
        let _ = end
            .wait_one(Signals::READABLE | Signals::PEER_CLOSED, until)
            .map_err(|_| "no ring from netd")?;
        let mut bytes = [0_u8; MAX_MESSAGE];
        let mut handles = [Handle::INVALID; 3];
        let got = end
            .read(&mut bytes, &mut handles)
            .map_err(|_| "netd's ring did not read")?;
        let Ok(Message::Hello(hello)) = Message::decode(bytes.get(..got.bytes).unwrap_or(&[]))
        else {
            return Err("netd's first message is not its ring");
        };
        if got.handles != HELLO_RIGHTS.len() {
            return Err("netd's ring came without its handles");
        }
        let [ring, data, bell] = handles.map(|handle| OwnedHandle::from_raw(Kernel, handle));
        let ring = ring
            .replace(Requested::Exactly(VMO_RIGHTS))
            .map_err(|_| "the ring's rights")?;
        let data = data
            .replace(Requested::Exactly(VMO_RIGHTS))
            .map_err(|_| "the data's rights")?;
        let bell = bell
            .replace(Requested::Exactly(PORT_RIGHTS))
            .map_err(|_| "the bell's rights")?;
        let (ring_map, ring) = held_mapping(Vmo::from_owned(ring)).ok_or("the ring did not map")?;
        let (data_map, data) = held_mapping(Vmo::from_owned(data)).ok_or("the data did not map")?;
        let memory = Memory(ring);
        let side = KernelSide::attach(&memory, ring_map.bytes(), data_map.bytes())
            .map_err(|_| "the ring is not one")?;
        let given = port
            .as_owned()
            .duplicate(Requested::Exactly(PORT_RIGHTS))
            .map_err(|_| "no port to give netd")?;
        let mut out = [0_u8; MAX_MESSAGE];
        let length = Message::Ready
            .encode(&mut out)
            .map_err(|_| "no READY to say")?;
        end.write_with(out.get(..length).unwrap_or(&[]), [given])
            .map_err(|_| "READY was not taken")?;
        let slot_bytes = usize::try_from(hello.slot_bytes).unwrap_or(0);
        Ok(Ring {
            end,
            who,
            side,
            memory,
            data,
            bell: Port::from_owned(bell),
            slot_bytes,
            entries: hello.entries,
            mac: hello.interface.mac,
            mtu: hello.interface.mtu,
            frame: vec![0_u8; slot_bytes],
            moved: [0; 4],
            done: [Completed {
                slot: 0,
                op: Op::Receive,
                length: 0,
                status: Status::Ok,
            }; BUDGET],
            _mapped: [ring_map, data_map],
        })
    }

    /// The end `netd` speaks on, for the bell.
    #[must_use]
    pub const fn end(&self) -> &Channel<Kernel> {
        &self.end
    }

    /// The lease, as `netd` says it: whether anything was said.
    pub fn lease(&mut self, net: &mut Net) -> bool {
        let mut moved = false;
        let mut bytes = [0_u8; MAX_MESSAGE];
        let mut none = [Handle::INVALID; 0];
        while let Ok(got) = self.end.read(&mut bytes, &mut none) {
            moved = true;
            let bytes = bytes.get(..got.bytes).unwrap_or(&[]);
            if let Some(Six(known)) = Six::parse(bytes) {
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
                continue;
            }
            match Said::parse(bytes) {
                Some(Said::Address {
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
                Some(Said::Gone) => {
                    ferrix_rt::notice!("{}: netd's lease is gone", self.who);
                    net.lease_gone();
                }
                _ => {}
            }
        }
        moved
    }

    /// Frames from the ring into the stack, and receive slots given back:
    /// whether any came.
    ///
    /// # Errors
    ///
    /// The ring is broken.
    pub fn frames_in(&mut self, net: &mut Net, millis: u64) -> Result<bool, &'static str> {
        while self.side.outstanding() < self.entries / 2 {
            let Some(slot) = self.side.free_slot() else {
                break;
            };
            if self
                .side
                .submit(&mut self.memory, slot, Op::Receive, 0)
                .is_err()
            {
                break;
            }
        }
        let drained = self
            .side
            .drain(&mut self.memory, &mut self.done)
            .map_err(|_| "netd's ring broke")?;
        let mut moved = false;
        for one in self.done.iter().take(drained.taken) {
            if one.op != Op::Receive || one.status != Status::Ok {
                continue;
            }
            let length = usize::try_from(one.length)
                .unwrap_or(0)
                .min(self.slot_bytes);
            let offset = usize::try_from(one.slot)
                .unwrap_or(0)
                .saturating_mul(self.slot_bytes);
            let Some(room) = self.frame.get_mut(..length) else {
                continue;
            };
            if self.data.copy_out(offset, room) {
                let [frames, bytes, ..] = &mut self.moved;
                *frames = frames.saturating_add(1);
                *bytes = bytes.saturating_add(u64::from(one.length));
                net.frame_in(room, millis);
                moved = true;
            }
        }
        Ok(moved || drained.taken > 0)
    }

    /// Frames from the stack onto the ring: whether any went.
    pub fn frames_out(&mut self, net: &mut Net, millis: u64) -> bool {
        let mut moved = false;
        while let Some((_, frame)) = net.transmit(millis) {
            moved = true;
            let Some(slot) = self.side.free_slot() else {
                // The ring is full: the frame is dropped, as a wire drops
                // one, and TCP sends it again.
                break;
            };
            let offset = usize::try_from(slot)
                .unwrap_or(0)
                .saturating_mul(self.slot_bytes);
            if frame.len() <= self.slot_bytes && self.data.copy_in(offset, &frame) {
                let [_, _, frames, bytes] = &mut self.moved;
                *frames = frames.saturating_add(1);
                *bytes = bytes.saturating_add(u64::try_from(frame.len()).unwrap_or(0));
                let _ = self.side.submit(
                    &mut self.memory,
                    slot,
                    Op::Transmit,
                    u32::try_from(frame.len()).unwrap_or(0),
                );
            }
        }
        if let Some(bell) = self.side.publish(&mut self.memory) {
            let _ = self.bell.queue(bell.key(), bell.packet().data);
        }
        moved
    }

    /// Before a sleep: whether `netd` has already completed something, so
    /// the unit must not sleep.
    pub fn pending(&mut self) -> bool {
        matches!(
            self.side.prepare_to_sleep(&mut self.memory),
            Ok(Wait::Pending(_))
        )
    }

    /// After a sleep.
    pub fn woke(&mut self) {
        self.side.woke(&mut self.memory);
    }
}
