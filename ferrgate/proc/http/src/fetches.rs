//! A bounded queue for the files channel. At most one reply is assembled
//! at once. Polling, timeout and cancellation never wait for the other end.
use crate::StreamId;
use alloc::{collections::VecDeque, vec::Vec};
use core::cell::RefCell;
use ferrgate_files::{Fetch, FetchResult, Fetched, Files, wire};

const SLOTS: usize = 32;
const PATIENCE: u64 = 2_000_000_000;

struct Job {
    key: StreamId,
    ticket: u64,
    request: Vec<u8>,
    deadline: u64,
    sent: bool,
    reading: Option<wire::Reading>,
}

/// A link has a monotonically increasing ticket space independent of its
/// client's connection and stream counters.
#[derive(Default)]
pub struct Fetches {
    state: RefCell<State>,
}
#[derive(Default)]
struct State {
    next: u64,
    now: u64,
    queue: VecDeque<Job>,
}

/// A completed fetch, identified by both stream and ticket.
pub struct Completion {
    /// Stream to answer.
    pub id: StreamId,
    /// Ticket assigned when the request was queued.
    pub ticket: u64,
    /// File, refusal or timeout.
    pub file: Fetched,
}
impl State {
    fn pop(&mut self, file: Fetched) -> Option<Completion> {
        let job = self.queue.pop_front()?;
        Some(Completion {
            id: job.key,
            ticket: job.ticket,
            file,
        })
    }
}
impl Files for Fetches {
    fn fetch(&self, _: &Fetch<'_>) -> Fetched {
        // Only a request with a stream key can be answered later.
        Fetched::Unavailable
    }

    fn start(&self, stream: u64, fetch: &Fetch<'_>) -> FetchResult {
        let mut state = self.state.borrow_mut();
        if state.queue.len() >= SLOTS || state.queue.try_reserve(1).is_err() {
            return FetchResult::Immediate(Fetched::Unavailable);
        }
        let Some(ticket) = state.next.checked_add(1) else {
            return FetchResult::Immediate(Fetched::Unavailable);
        };
        let Ok(payload) = wire::fetch(
            fetch.segments,
            fetch.directory,
            fetch.hidden,
            fetch.if_none_match,
            fetch.accepts,
        ) else {
            return FetchResult::Immediate(Fetched::NotFound);
        };
        let Ok(request) = wire::tagged(ticket, &payload) else {
            return FetchResult::Immediate(Fetched::Unavailable);
        };
        let deadline = state.now.saturating_add(PATIENCE);
        state.next = ticket;
        state.queue.push_back(Job {
            key: StreamId::from_wire(stream),
            ticket,
            request,
            deadline,
            sent: false,
            reading: None,
        });
        FetchResult::Queued(ticket)
    }
}

impl Fetches {
    /// Advance the monotonic nanosecond clock, discard cancelled requests
    /// and send at most one new fetch. Return the oldest failure if any.
    pub fn poll(
        &self,
        now: u64,
        live: impl Fn(StreamId, u64) -> bool,
        send: impl FnOnce(&[u8]) -> bool,
    ) -> Option<Completion> {
        let mut state = self.state.borrow_mut();
        state.now = state.now.max(now);
        state.queue.retain(|job| live(job.key, job.ticket));
        let now = state.now;
        let job = state.queue.front_mut()?;
        if now >= job.deadline || (!job.sent && !send(&job.request)) {
            return state.pop(Fetched::Unavailable);
        }
        job.sent = true;
        None
    }

    /// Take one message, ignoring replies for retired tickets.
    pub fn receive(&self, message: &[u8]) -> Option<Completion> {
        let mut state = self.state.borrow_mut();
        let job = state.queue.front_mut()?;
        let (ticket, part) = wire::split(message).ok()?;
        if !job.sent || ticket != job.ticket {
            return None;
        }
        let valid = match job.reading.as_mut() {
            Some(reading) => reading.chunk(part).is_ok(),
            None => {
                job.reading = wire::Reading::head(part).ok();
                job.reading.is_some()
            }
        };
        if !valid {
            return state.pop(Fetched::Unavailable);
        }
        let reading = job.reading.as_ref()?;
        if !reading.whole() {
            return None;
        }
        let file = job.reading.take()?.done();
        state.pop(file)
    }

    /// The earliest deadline to wake at if every link is quiet.
    #[must_use]
    pub fn deadline(&self, ceiling: u64) -> u64 {
        self.state
            .borrow()
            .queue
            .front()
            .map_or(ceiling, |job| job.deadline.min(ceiling))
    }
}
