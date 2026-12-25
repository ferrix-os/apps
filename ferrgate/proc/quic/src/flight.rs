//! Loss recovery and congestion control (RFC 9002): what waits to be sent,
//! what is on its way, and how much may be. NewReno, paced. Frames are the
//! unit: a lost packet's frame goes again in a new packet, and a frame the
//! peer has is never sent again, whichever of its packets arrived.
//!
//! It neither seals nor reads a clock, so a test can put a made-up network
//! behind it. Times are milliseconds, sizes bytes.
use alloc::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    vec::Vec,
};
use ferrgate_quic::Level;

/// The datagram size the window counts in.
const SEGMENT: u64 = 1200;
/// RFC 9002 §7.2: the first window, and the least one.
const FIRST_WINDOW: u64 = 10 * SEGMENT;
const LEAST_WINDOW: u64 = 2 * SEGMENT;
/// The most in flight: what one connection's frames may hold of memory.
const MOST_WINDOW: u64 = 256 * SEGMENT;
/// The most frames waiting and on their way together.
const MOST_FRAMES: usize = 640;
/// The round trip assumed before one is measured (§6.2.2).
const FIRST_TRIP: u64 = 333;
/// §6.1.1: this many packets later acknowledged, one is lost.
const REORDERING: u64 = 3;
/// The least a probe waits past the round trip and the peer's own delay: a
/// browser's acknowledgement timer is as coarse as this unit's wake-ups, and
/// a probe that crosses the answer is a packet for nothing.
const SLACK: u64 = 25;
/// Probe timeouts in a row after which the peer is gone.
const MOST_PROBES: u32 = 7;
/// Datagrams one turn may send at once, and a pause of the path earns.
const BURST: u64 = 10 * SEGMENT;

/// A frame waiting for its first packet, or for another.
struct Waiting {
    id: u64,
    level: Level,
    frame: Vec<u8>,
    /// Sent before: it takes no new flow credit.
    again: bool,
}

/// A packet on its way.
struct Sent {
    id: u64,
    level: Level,
    number: u64,
    size: u64,
    at: u64,
    frame: Vec<u8>,
}

/// A frame to seal now.
pub(super) struct Next {
    id: u64,
    pub level: Level,
    pub frame: Vec<u8>,
}

/// The peer is gone, or it made this hold more than it may.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Failure {
    Gone,
    Full,
}

pub(super) struct Flight {
    waiting: VecDeque<Waiting>,
    sent: Vec<Sent>,
    /// Frames the peer has not said it has.
    undelivered: BTreeSet<u64>,
    next: u64,
    /// The largest number acknowledged, by level.
    acknowledged: [Option<u64>; 3],
    trip: Option<Trip>,
    /// The peer's longest delay of an acknowledgement.
    pub ack_delay: u64,
    window: u64,
    threshold: u64,
    in_flight: u64,
    /// When the window was last cut: a loss from before it cuts no more.
    cut: Option<u64>,
    probes: u32,
    /// Frames a probe timeout may send past the window.
    probing: u32,
    /// What pacing still allows, and when that was reckoned.
    allowance: u64,
    reckoned: u64,
    pub repeated: u64,
    pub cuts: u64,
}

/// The measured round trip (§5).
#[derive(Clone, Copy)]
struct Trip {
    least: u64,
    latest: u64,
    smooth: u64,
    variation: u64,
}

const fn place(level: Level) -> usize {
    match level {
        Level::Initial => 0,
        Level::Handshake => 1,
        Level::Application => 2,
    }
}

impl Default for Flight {
    fn default() -> Self {
        Self {
            waiting: VecDeque::new(),
            sent: Vec::new(),
            undelivered: BTreeSet::new(),
            next: 0,
            acknowledged: [None; 3],
            trip: None,
            ack_delay: 25,
            window: FIRST_WINDOW,
            threshold: u64::MAX,
            in_flight: 0,
            cut: None,
            probes: 0,
            probing: 0,
            allowance: BURST,
            reckoned: 0,
            repeated: 0,
            cuts: 0,
        }
    }
}

impl Flight {
    /// Queue `frame`.
    pub fn push(&mut self, level: Level, frame: Vec<u8>) -> Result<(), Failure> {
        if self.waiting.len() + self.sent.len() >= MOST_FRAMES {
            return Err(Failure::Full);
        }
        self.waiting.push_back(Waiting {
            id: self.next,
            level,
            frame,
            again: false,
        });
        let _ = self.undelivered.insert(self.next);
        self.next += 1;
        Ok(())
    }

    /// The next frame that may go at `now`. `credit` says of a frame that was
    /// never sent whether the peer has room for it, and takes that room; one
    /// it has none for waits, and those behind it do not.
    pub fn take(&mut self, now: u64, mut credit: impl FnMut(&[u8]) -> bool) -> Option<Next> {
        self.pace(now);
        let probing = self.probing > 0;
        if !probing && (self.in_flight + SEGMENT > self.window || self.allowance < SEGMENT) {
            return None;
        }
        let at = self
            .waiting
            .iter()
            .position(|waiting| waiting.again || credit(&waiting.frame))?;
        let waiting = self.waiting.remove(at)?;
        self.probing = self.probing.saturating_sub(1);
        self.repeated += u64::from(waiting.again);
        Some(Next {
            id: waiting.id,
            level: waiting.level,
            frame: waiting.frame,
        })
    }

    /// `next` went as packet `number` of `size` bytes.
    pub fn went(&mut self, now: u64, next: Next, number: u64, size: usize) {
        let size = size as u64;
        self.in_flight += size;
        self.allowance = self.allowance.saturating_sub(size);
        self.sent.push(Sent {
            id: next.id,
            level: next.level,
            number,
            size,
            at: now,
            frame: next.frame,
        });
    }

    /// Refill what pacing allows: a window and a quarter each round trip.
    fn pace(&mut self, now: u64) {
        let passed = now.saturating_sub(self.reckoned);
        self.reckoned = now;
        self.allowance = match self.trip {
            None => BURST,
            Some(trip) => {
                let earned = (self.window * 5 / 4).saturating_mul(passed) / trip.smooth.max(1);
                (self.allowance + earned).min(BURST)
            }
        };
    }

    /// The peer has the packets of `level` that `holds` says, the largest of
    /// them `largest`, and waited `delay` before it said so.
    pub fn acknowledged(
        &mut self,
        now: u64,
        level: Level,
        largest: u64,
        delay: u64,
        holds: impl Fn(u64) -> bool,
    ) {
        // Growth needs a window that was in the way (§7.8).
        let full = self.in_flight + BURST / 2 >= self.window;
        let (arrived, on_the_way): (Vec<_>, Vec<_>) = core::mem::take(&mut self.sent)
            .into_iter()
            .partition(|sent| sent.level == level && holds(sent.number));
        self.sent = on_the_way;
        if arrived.is_empty() {
            return;
        }
        if let Some(known) = self.acknowledged.get_mut(place(level)) {
            *known = Some(known.map_or(largest, |known| known.max(largest)));
        }
        if let Some(newest) = arrived.iter().find(|sent| sent.number == largest) {
            self.measure(now.saturating_sub(newest.at), delay);
        }
        self.probes = 0;
        self.probing = 0;
        for sent in arrived {
            self.in_flight = self.in_flight.saturating_sub(sent.size);
            let _ = self.undelivered.remove(&sent.id);
            if !full || self.cut.is_some_and(|cut| sent.at <= cut) {
                continue;
            }
            self.window += if self.window < self.threshold {
                sent.size
            } else {
                (SEGMENT * sent.size).div_ceil(self.window)
            };
            self.window = self.window.min(MOST_WINDOW);
        }
        let undelivered = &self.undelivered;
        self.waiting
            .retain(|waiting| undelivered.contains(&waiting.id));
        self.find_lost(now);
    }

    /// A round trip of `took`, the peer's own `delay` in it (§5.3).
    fn measure(&mut self, took: u64, delay: u64) {
        let Some(mut trip) = self.trip else {
            self.trip = Some(Trip {
                least: took,
                latest: took,
                smooth: took,
                variation: took / 2,
            });
            return;
        };
        trip.latest = took;
        trip.least = trip.least.min(took);
        let delay = delay.min(self.ack_delay);
        let took = if took >= trip.least + delay {
            took - delay
        } else {
            took
        };
        trip.variation = (3 * trip.variation + trip.smooth.abs_diff(took)) / 4;
        trip.smooth = (7 * trip.smooth + took) / 8;
        self.trip = Some(trip);
    }

    /// How long a packet may be behind one that arrived (§6.1.2).
    fn patience(&self) -> u64 {
        self.trip.map_or(FIRST_TRIP * 9 / 8, |trip| {
            (trip.smooth.max(trip.latest) * 9).div_ceil(8).max(2)
        })
    }

    /// The probe timeout (§6.2.1), without its doubling.
    fn timeout(&self) -> u64 {
        self.trip.map_or(3 * FIRST_TRIP, |trip| {
            trip.smooth + (4 * trip.variation).max(SLACK)
        }) + self.ack_delay
    }

    fn largest(&self, level: Level) -> Option<u64> {
        self.acknowledged.get(place(level)).copied().flatten()
    }

    /// When a packet still on its way is lost by time, if a later one arrived.
    fn lost_at(&self, sent: &Sent) -> Option<u64> {
        self.largest(sent.level)
            .filter(|&largest| sent.number < largest)
            .map(|_| sent.at + self.patience())
    }

    fn is_lost(&self, now: u64, sent: &Sent) -> bool {
        self.largest(sent.level)
            .is_some_and(|largest| largest >= sent.number + REORDERING)
            || self.lost_at(sent).is_some_and(|at| at <= now)
    }

    /// Put the frames of lost packets back at the front, and answer the
    /// congestion they tell of.
    fn find_lost(&mut self, now: u64) {
        let (lost, on_the_way): (Vec<_>, Vec<_>) = core::mem::take(&mut self.sent)
            .into_iter()
            .partition(|sent| self.is_lost(now, sent));
        self.sent = on_the_way;
        let (Some(first), Some(last)) = (
            lost.iter().map(|sent| sent.at).min(),
            lost.iter().map(|sent| sent.at).max(),
        ) else {
            return;
        };
        if self.cut.is_none_or(|cut| last > cut) {
            self.threshold = (self.window / 2).max(LEAST_WINDOW);
            self.window = self.threshold;
            self.cut = Some(now);
            self.cuts += 1;
        }
        // Everything lost for this long: the path is another one now (§7.6).
        if self.trip.is_some() && lost.len() > 1 && last - first > 3 * self.timeout() {
            self.window = LEAST_WINDOW;
        }
        for sent in lost.into_iter().rev() {
            self.in_flight = self.in_flight.saturating_sub(sent.size);
            self.again(sent.id, sent.level, sent.frame);
        }
    }

    /// `frame` goes again, unless the peer has it, or another packet or the
    /// queue still does.
    fn again(&mut self, id: u64, level: Level, frame: Vec<u8>) {
        if self.undelivered.contains(&id)
            && !self.sent.iter().any(|sent| sent.id == id)
            && !self.waiting.iter().any(|waiting| waiting.id == id)
        {
            self.waiting.push_front(Waiting {
                id,
                level,
                frame,
                again: true,
            });
        }
    }

    /// What time brings at `now`: packets lost by it, or a probe.
    pub fn tick(&mut self, now: u64) -> Result<(), Failure> {
        self.find_lost(now);
        if self.probe_at().is_none_or(|at| at > now) {
            return Ok(());
        }
        self.probes += 1;
        if self.probes >= MOST_PROBES {
            return Err(Failure::Gone);
        }
        // Up to two packets past the window (§6.2.4): what holds the handshake
        // up first, then in turn what went longest ago. The same two each time
        // would leave a peer waiting for a third.
        self.probing = 2;
        let mut latest: BTreeMap<u64, &Sent> = BTreeMap::new();
        for sent in &self.sent {
            let _ = latest.insert(sent.id, sent);
        }
        let mut latest: Vec<_> = latest.into_values().collect();
        latest.sort_by_key(|sent| (place(sent.level), sent.at));
        let oldest: Vec<_> = latest
            .into_iter()
            .take(2)
            .map(|sent| (sent.id, sent.level, sent.frame.clone()))
            .collect();
        for (id, level, frame) in oldest.into_iter().rev() {
            if !self.waiting.iter().any(|waiting| waiting.id == id) {
                self.waiting.push_front(Waiting {
                    id,
                    level,
                    frame,
                    again: true,
                });
            }
        }
        Ok(())
    }

    fn probe_at(&self) -> Option<u64> {
        let last = self.sent.iter().map(|sent| sent.at).max()?;
        Some(last + (self.timeout() << self.probes))
    }

    /// When [`Self::tick`] or [`Self::take`] has something to do.
    pub fn due(&self) -> Option<u64> {
        let lost = self.sent.iter().filter_map(|sent| self.lost_at(sent)).min();
        // Held back by pacing alone: when a datagram's worth is earned.
        let paced = (!self.waiting.is_empty()
            && self.allowance < SEGMENT
            && self.in_flight + SEGMENT <= self.window)
            .then(|| {
                let trip = self.trip.map_or(1, |trip| trip.smooth.max(1));
                let short = SEGMENT - self.allowance;
                self.reckoned + (short * trip).div_ceil(self.window * 5 / 4).max(1)
            });
        [lost, paced, self.probe_at()].into_iter().flatten().min()
    }

    /// `level`'s keys are gone: nothing of it is sent or awaited any more.
    pub fn forget(&mut self, level: Level) {
        let undelivered = &mut self.undelivered;
        self.waiting.retain(|waiting| {
            waiting.level != level || {
                let _ = undelivered.remove(&waiting.id);
                false
            }
        });
        let in_flight = &mut self.in_flight;
        self.sent.retain(|sent| {
            sent.level != level || {
                let _ = undelivered.remove(&sent.id);
                *in_flight = in_flight.saturating_sub(sent.size);
                false
            }
        });
        self.probes = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A path of one bottleneck: `rate` datagrams a millisecond's tenth, a
    /// queue of `room`, half a round trip each way.
    struct Path {
        half: u64,
        tenths: u64,
        room: usize,
        /// Every so many datagrams one is lost for no reason.
        noise: Option<u64>,
    }

    struct Outcome {
        took: u64,
        dropped: u64,
        sent: u64,
        flight: Flight,
        /// The most in one millisecond after the first round trip.
        burst: u64,
    }

    /// Send `frames` frames over `path`; every datagram that arrives is
    /// acknowledged by itself.
    fn run(path: &Path, frames: u16) -> Outcome {
        let mut flight = Flight::default();
        let mut got = BTreeSet::new();
        let mut left = 0..frames;
        let mut queue: VecDeque<(u64, u16)> = VecDeque::new();
        let mut arriving: BTreeMap<u64, Vec<(u64, u16)>> = BTreeMap::new();
        let mut acks: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
        let (mut number, mut dropped, mut served, mut burst) = (0, 0, 0, 0);
        for now in 0..600_000 {
            for (number, frame) in arriving.remove(&now).unwrap_or_default() {
                got.insert(frame);
                acks.entry(now + path.half).or_default().push(number);
            }
            for number in acks.remove(&now).unwrap_or_default() {
                flight.acknowledged(now, Level::Application, number, 0, |n| n == number);
            }
            if got.len() == usize::from(frames) && flight.sent.is_empty() {
                return Outcome {
                    took: now,
                    dropped,
                    sent: number,
                    flight,
                    burst,
                };
            }
            while flight.waiting.len() < 100 {
                let Some(frame) = left.next() else { break };
                let _ = flight.push(Level::Application, frame.to_be_bytes().to_vec());
            }
            if flight.due().is_some_and(|due| due <= now) {
                flight.tick(now).unwrap();
            }
            let mut now_sent = 0;
            while let Some(next) = flight.take(now, |_| true) {
                let frame = u16::from_be_bytes([next.frame[0], next.frame[1]]);
                let probing = flight.probes > 0;
                flight.went(now, next, number, 1200);
                assert!(probing || flight.in_flight <= flight.window);
                if queue.len() >= path.room
                    || path.noise.is_some_and(|each| number % each == each - 1)
                {
                    dropped += 1;
                } else {
                    queue.push_back((number, frame));
                }
                number += 1;
                now_sent += 1;
            }
            if now > 4 * path.half {
                burst = burst.max(now_sent);
            }
            served += path.tenths;
            while served >= 10 {
                served -= 10;
                if let Some(one) = queue.pop_front() {
                    arriving.entry(now + path.half).or_default().push(one);
                }
            }
        }
        panic!("not done: {} of {frames}", got.len());
    }

    #[test]
    fn a_narrow_path_is_filled_and_not_flooded() {
        // A datagram a millisecond, 40 ms, a queue of one bandwidth-delay product.
        let path = Path {
            half: 20,
            tenths: 10,
            room: 40,
            noise: None,
        };
        let done = run(&path, 5000);
        // 5000 datagrams at one a millisecond.
        assert!(done.took < 7000, "{} ms", done.took);
        assert!(done.dropped * 20 < done.sent, "{} lost", done.dropped);
        assert!(done.flight.cuts > 0, "it found the path's limit");
    }

    #[test]
    fn a_starved_path_is_not_made_worse() {
        // 100 datagrams a second and room for four: the window must come down.
        let path = Path {
            half: 100,
            tenths: 1,
            room: 4,
            noise: None,
        };
        let slow = Path { tenths: 1, ..path };
        let done = run(&slow, 300);
        assert!(
            done.dropped * 4 < done.sent,
            "{} of {}",
            done.dropped,
            done.sent
        );
        assert!(done.flight.window < FIRST_WINDOW * 2);
    }

    #[test]
    fn noise_is_survived_and_nothing_is_sent_without_need() {
        let path = Path {
            half: 15,
            tenths: 50,
            room: 200,
            noise: Some(50),
        };
        let done = run(&path, 3000);
        // Each loss costs its own datagram and hardly another.
        assert!(done.sent < 3000 + done.dropped + done.dropped / 2 + 10);
    }

    #[test]
    fn a_wide_path_is_paced() {
        let path = Path {
            half: 50,
            tenths: 1000,
            room: 1000,
            noise: None,
        };
        let done = run(&path, 4000);
        assert_eq!(done.dropped, 0);
        assert!(done.burst <= BURST / SEGMENT, "{} at once", done.burst);
    }

    #[test]
    fn silence_is_probed_with_doubling_pauses_and_then_given_up() {
        let mut flight = Flight::default();
        flight.push(Level::Initial, vec![6]).unwrap();
        let next = flight.take(0, |_| true).unwrap();
        flight.went(0, next, 0, 1200);
        let mut number = 1;
        let mut at = Vec::new();
        let gone = loop {
            let now = flight.due().unwrap();
            at.push(now);
            if let Err(gone) = flight.tick(now) {
                break gone;
            }
            while let Some(next) = flight.take(now, |_| true) {
                assert_eq!(next.frame, [6]);
                flight.went(now, next, number, 1200);
                number += 1;
            }
        };
        assert_eq!(gone, Failure::Gone);
        let pauses: Vec<u64> = at.windows(2).map(|two| two[1] - two[0]).collect();
        assert!(
            pauses.windows(2).all(|two| two[1] == 2 * two[0]),
            "{pauses:?}"
        );
    }

    #[test]
    fn probes_take_turns_and_begin_with_the_handshake_s_first_part() {
        let mut flight = Flight::default();
        for (level, frame) in [
            (Level::Handshake, 1),
            (Level::Handshake, 2),
            (Level::Handshake, 3),
            (Level::Initial, 0),
        ] {
            flight.push(level, vec![frame]).unwrap();
        }
        let mut number = 0;
        let mut now = 0;
        let mut probed = Vec::new();
        for _ in 0..4 {
            while let Some(next) = flight.take(now, |_| true) {
                if now > 0 {
                    probed.push(next.frame[0]);
                }
                flight.went(now, next, number, 300);
                number += 1;
            }
            now = flight.due().unwrap();
            flight.tick(now).unwrap();
        }
        assert_eq!(probed, [0, 1, 0, 2, 0, 3]);
    }

    #[test]
    fn a_frame_without_credit_waits_and_holds_nobody_up() {
        let mut flight = Flight::default();
        flight.push(Level::Application, vec![1]).unwrap();
        flight.push(Level::Application, vec![2]).unwrap();
        let next = flight.take(0, |frame| frame != [1]).unwrap();
        assert_eq!(next.frame, [2]);
        flight.went(0, next, 0, 100);
        assert!(flight.take(0, |frame| frame != [1]).is_none());
        assert_eq!(flight.take(0, |_| true).unwrap().frame, [1]);
    }

    #[test]
    fn a_level_forgotten_leaves_nothing_in_flight() {
        let mut flight = Flight::default();
        for _ in 0..3 {
            flight.push(Level::Handshake, vec![6]).unwrap();
        }
        let next = flight.take(0, |_| true).unwrap();
        flight.went(0, next, 0, 1200);
        flight.forget(Level::Handshake);
        assert_eq!((flight.in_flight, flight.due()), (0, None));
        assert!(flight.take(0, |_| true).is_none());
        assert!(flight.undelivered.is_empty());
    }
}
