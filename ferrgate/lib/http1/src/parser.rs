//! The request parser: a value fed bytes and asked for events
//! (`docs/PROTOCOLS.md` §1 rule 1).

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::chunked::{Chunk, Chunked};
use crate::head::{Framing, RequestHead, parse_head};
use crate::limits::Options;
use crate::refusal::Refusal;
use crate::scan::{Scan, Scanner};

/// What the parser says of the input it was given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event<'a> {
    /// Everything given was read; more is needed.
    NeedMore,
    /// A request's head.
    Head(Box<RequestHead>),
    /// Some of its body.
    Data(&'a [u8]),
    /// Its body ended (at once, for a request without one). The next bytes
    /// are the next request's.
    End,
    /// The request breaks a rule: answer the refusal's status and close the
    /// connection. The parser reads nothing more.
    Refused(Refusal),
}

/// Where the parser is.
#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    /// Reading a head.
    Head(Scanner),
    /// Reading a body of this many bytes still to come.
    Fixed(u64),
    /// Reading a chunked body.
    Chunked(Chunked),
    /// Refused; nothing more is read.
    Failed(Refusal),
}

/// A connection's request parser: requests one after another, each a head,
/// its body, and its end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestParser {
    options: Options,
    state: State,
    /// The head so far, which the scanner bounds.
    head: Vec<u8>,
}

impl RequestParser {
    /// A parser reading requests as `options` says.
    #[must_use]
    pub fn new(options: Options) -> RequestParser {
        let scanner = Scanner::new(&options.limits);
        RequestParser {
            options,
            state: State::Head(scanner),
            head: Vec::new(),
        }
    }

    /// How it reads.
    #[must_use]
    pub const fn options(&self) -> &Options {
        &self.options
    }

    /// Whether it is between requests: nothing of the next one read yet.
    #[must_use]
    pub fn between_requests(&self) -> bool {
        matches!(self.state, State::Head(_)) && self.head.is_empty()
    }

    /// Read from `input`: how many bytes were taken, and what they gave.
    /// [`Event::NeedMore`] takes all of it; call again with what is left
    /// after any other event.
    pub fn advance<'a>(&mut self, input: &'a [u8]) -> (usize, Event<'a>) {
        match &mut self.state {
            State::Failed(refusal) => (0, Event::Refused(*refusal)),
            State::Head(_) => self.head_bytes(input),
            State::Fixed(0) => {
                self.next_request();
                (0, Event::End)
            }
            State::Fixed(left) => {
                if input.is_empty() {
                    return (0, Event::NeedMore);
                }
                let length =
                    usize::try_from(*left).map_or(input.len(), |left| left.min(input.len()));
                *left = left.saturating_sub(u64::try_from(length).unwrap_or(u64::MAX));
                (length, Event::Data(input.get(..length).unwrap_or(&[])))
            }
            State::Chunked(chunked) => match chunked.advance(input) {
                (taken, Chunk::NeedMore) => (taken, Event::NeedMore),
                (taken, Chunk::Data { start, length }) => {
                    let data = input
                        .get(start..start.saturating_add(length))
                        .unwrap_or(&[]);
                    (taken, Event::Data(data))
                }
                (taken, Chunk::End) => {
                    self.next_request();
                    (taken, Event::End)
                }
                (taken, Chunk::Refused(refusal)) => self.refuse(taken, refusal),
            },
        }
    }

    /// Read head bytes until the head ends.
    fn head_bytes<'a>(&mut self, input: &'a [u8]) -> (usize, Event<'a>) {
        let State::Head(scanner) = &mut self.state else {
            return (0, Event::NeedMore);
        };
        let room = scanner.most().saturating_sub(self.head.len());
        if self.head.try_reserve(input.len().min(room)).is_err() {
            return self.refuse(0, Refusal::Exhausted);
        }
        let mut taken: usize = 0;
        for &byte in input {
            taken = taken.saturating_add(1);
            self.head.push(byte);
            match scanner.byte(byte) {
                Scan::More => {}
                Scan::Refused(refusal) => return self.refuse(taken, refusal),
                Scan::Complete => {
                    let parsed = parse_head(&self.head, &self.options);
                    self.head.clear();
                    return match parsed {
                        Ok(head) => {
                            self.state = match head.framing {
                                Framing::None => State::Fixed(0),
                                Framing::Length(length) => State::Fixed(length),
                                Framing::Chunked => {
                                    State::Chunked(Chunked::new(&self.options.limits))
                                }
                            };
                            (taken, Event::Head(Box::new(head)))
                        }
                        Err(refusal) => self.refuse(taken, refusal),
                    };
                }
            }
        }
        (taken, Event::NeedMore)
    }

    /// Ready for the next request on the connection.
    fn next_request(&mut self) {
        self.head.clear();
        self.state = State::Head(Scanner::new(&self.options.limits));
    }

    /// Refuse, for good.
    fn refuse<'a>(&mut self, taken: usize, refusal: Refusal) -> (usize, Event<'a>) {
        self.head = Vec::new();
        self.state = State::Failed(refusal);
        (taken, Event::Refused(refusal))
    }
}
