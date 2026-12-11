//! The response parser's chunking property, for the host tests and the
//! fuzzers (`docs/VERIFICATION.md` §2.2): any cutting of an upstream's bytes
//! gives the same transcript as the whole, and as one byte at a time.

use alloc::vec::Vec;

use ferrgate_http1::Limits;

use crate::response::{Event, ResponseParser};

/// What a whole stream of upstream bytes came to: every event but the
/// data's, the body's bytes, and the last event (an end, with `reusable`
/// false when any byte followed it, or a refusal).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transcript {
    /// The interim and head events, in order.
    pub events: Vec<Event>,
    /// The body's bytes.
    pub body: Vec<u8>,
    /// How it ended: `End`, or `Refused` (a stream that stops short is
    /// `Refused(Truncated)` once the upstream closes).
    pub last: Event,
}

/// The transcript of `input`, fed in pieces of `step` bytes (at least one),
/// the upstream closing after the last.
#[must_use]
pub fn transcript(head_request: bool, limits: Limits, input: &[u8], step: usize) -> Transcript {
    let mut parser = ResponseParser::new(head_request, limits);
    let mut events = Vec::new();
    let mut body = Vec::new();
    let mut pending: Vec<u8> = Vec::new();
    let mut pieces = input.chunks(step.max(1)).peekable();
    loop {
        let (taken, event) = parser.advance(&pending);
        let taken = taken.min(pending.len());
        match event {
            Event::NeedMore => {
                let _ = pending.drain(..taken);
                match pieces.next() {
                    Some(piece) => pending.extend_from_slice(piece),
                    None => {
                        return Transcript {
                            events,
                            body,
                            last: parser.closed(),
                        };
                    }
                }
            }
            Event::Data { start, length } => {
                let end = start.saturating_add(length);
                body.extend_from_slice(pending.get(start..end).unwrap_or_default());
                let _ = pending.drain(..taken);
            }
            Event::End { reusable } => {
                let after = pending.len() > taken || pieces.peek().is_some();
                return Transcript {
                    events,
                    body,
                    last: Event::End {
                        reusable: reusable && !after,
                    },
                };
            }
            Event::Refused(_) => {
                return Transcript {
                    events,
                    body,
                    last: event,
                };
            }
            Event::Interim(_) | Event::Head(_) => {
                events.push(event);
                let _ = pending.drain(..taken);
            }
        }
    }
}

/// Whether the transcript of `input` is the same whole, one byte at a time,
/// and in pieces of each of `steps`.
#[must_use]
pub fn chunking_holds(head_request: bool, limits: Limits, input: &[u8], steps: &[usize]) -> bool {
    let whole = transcript(head_request, limits, input, input.len().max(1));
    let bytewise = transcript(head_request, limits, input, 1);
    whole == bytewise
        && steps
            .iter()
            .all(|&step| transcript(head_request, limits, input, step) == whole)
}
