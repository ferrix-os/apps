//! Nonblocking BIOS Lode producer. FGL1 carries only closed codes and counts.
use super::{Wire, now};
#[path = "logwire.rs"]
mod wire;
pub struct Log {
    wire: Option<Wire>,
    pub lost: u64,
    pending: u64,
    last: [u64; 10],
    next: u64,
    budget: u32,
}
impl Log {
    pub fn new() -> Self {
        Self {
            wire: None,
            lost: 0,
            pending: 0,
            last: [0; 10],
            next: 0,
            budget: 16,
        }
    }
    // The supervisor alone sends handles on this per-web FIFO.
    pub fn attach(&mut self, wire: Wire) {
        ferrix_rt::log::set_interest(0);
        self.wire = Some(wire);
        self.event(0, 10, 1);
    }
    fn send(&self, protocol: u8, status: u16, labels: [u8; 2], reason: u8, count: u64) -> bool {
        let b = wire::encode(protocol, status, labels, reason, count, now() / 1000);
        self.wire
            .as_ref()
            .is_some_and(|wire| wire.write(&b).is_ok())
    }
    fn drop_n(&mut self, n: u64) {
        self.pending = self.pending.saturating_add(n);
        self.lost = self.lost.saturating_add(n);
    }
    pub fn event(&mut self, proto: u8, reason: u8, n: u64) {
        if self.budget == 0 || !self.send(proto, 0, [0; 2], reason, n) {
            self.drop_n(1);
        }
        self.budget = self.budget.saturating_sub(1);
    }
    pub fn drain(&mut self, proto: u8, access: &mut ferrgate_http::Access) {
        let info = ferrix_rt::log::enabled(ferrix_rt::log::Level::Info);
        let missed = access.drain(|status, labels| {
            if status < 400 && !info {
                return;
            }
            if self.budget == 0
                || (status < 500 && self.budget <= 3)
                || !self.send(proto, status, labels, 0, 1)
            {
                self.drop_n(1);
                return;
            }
            self.budget = self.budget.saturating_sub(1);
        });
        self.drop_n(missed);
    }
    pub fn deadline(&self) -> u64 {
        self.next
    }
    pub fn tick(&mut self, t: u64, c: &super::counters::Counters) {
        if t < self.next {
            return;
        }
        self.next = t.saturating_add(1000);
        self.budget = 16;
        if self.pending != 0 && self.send(0, 0, [0; 2], 3, self.pending) {
            self.pending = 0;
        }
        let [a, b, d, e, f, g] = c.reasons;
        let totals = [
            a,
            b,
            d,
            e,
            f,
            g,
            c.drops[1],
            c.drops[2],
            c.driver_drops & 0xffff_ffff,
            c.tx_drops,
        ];
        for ((current, previous), reason) in totals
            .into_iter()
            .zip(self.last)
            .zip([4, 5, 6, 7, 8, 9, 11, 12, 13, 14])
        {
            if current > previous {
                self.event(4, reason, current - previous);
            }
        }
        self.last = totals;
    }
}
