//! The upstream connections (`docs/PROTOCOLS.md` §2.6, `docs/ROUTING.md`
//! §5): a keep-alive pool with a cap. A connection carries one request at a
//! time and is never shared between requests in flight; one that saw any
//! framing error, or a response run to its close, is not given back; an
//! idle one is closed after the keep-alive idle limit.

use alloc::vec::Vec;

/// An upstream connection's name in the pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ConnectionId(pub u32);

/// What [`Pool::take`] gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Take {
    /// An idle connection, open already.
    Idle(ConnectionId),
    /// A new connection to open, under this name.
    Open(ConnectionId),
    /// Every connection the cap allows is busy: the request is answered 503.
    Full,
}

/// The pool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pool {
    /// The most connections, busy and idle together.
    most: usize,
    /// Idle connections and when each became idle, most recent last.
    idle: Vec<(ConnectionId, u64)>,
    /// Connections carrying a request.
    busy: Vec<ConnectionId>,
    /// The next name.
    next: u32,
}

impl Pool {
    /// A pool of at most `most` connections.
    #[must_use]
    pub const fn new(most: usize) -> Pool {
        Pool {
            most,
            idle: Vec::new(),
            busy: Vec::new(),
            next: 0,
        }
    }

    /// A connection for one request: the most recently idle one, or a new
    /// one under the cap.
    pub fn take(&mut self) -> Take {
        if let Some((id, _)) = self.idle.pop() {
            self.busy.push(id);
            return Take::Idle(id);
        }
        if self.busy.len() >= self.most {
            return Take::Full;
        }
        let id = ConnectionId(self.next);
        self.next = self.next.wrapping_add(1);
        self.busy.push(id);
        Take::Open(id)
    }

    /// The request on `id` is over: kept for the next one if `reusable`,
    /// else to be closed. Whether it was kept.
    pub fn give_back(&mut self, id: ConnectionId, reusable: bool, now_ms: u64) -> bool {
        let Some(at) = self.busy.iter().position(|busy| *busy == id) else {
            return false;
        };
        let _ = self.busy.swap_remove(at);
        if reusable && self.idle.len().saturating_add(self.busy.len()) < self.most {
            self.idle.push((id, now_ms));
            return true;
        }
        false
    }

    /// The idle connections idle for `limit_ms` or more by `now_ms`: taken
    /// out, to be closed.
    pub fn expire(&mut self, now_ms: u64, limit_ms: u64) -> Vec<ConnectionId> {
        let mut gone = Vec::new();
        self.idle.retain(|(id, since)| {
            let keep = now_ms.saturating_sub(*since) < limit_ms;
            if !keep {
                gone.push(*id);
            }
            keep
        });
        gone
    }

    /// The upstream closed `id` while it was idle: forgotten.
    pub fn closed(&mut self, id: ConnectionId) {
        self.idle.retain(|(idle, _)| *idle != id);
        self.busy.retain(|busy| *busy != id);
    }

    /// Connections busy and idle.
    #[must_use]
    pub fn counts(&self) -> (usize, usize) {
        (self.busy.len(), self.idle.len())
    }
}
