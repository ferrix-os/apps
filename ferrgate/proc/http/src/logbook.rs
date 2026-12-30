//! The access log (`docs/LOGS-AND-LODE.md` §2): a line of JSON for each request
//! answered here, for whoever keeps them.
//!
//! What a line has not is as deliberate: no query, no request header, and of
//! the client only its network, so that a kept log names nobody. A proxied
//! route's requests are its upstream's to log.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::fmt::Write as _;

use ferrgate_http1::RequestHead;
use ferrgate_proto::Endpoint;
use ferrgate_unit::LogRing;

/// The most bytes waiting to be taken; past it a line is lost, and counted.
const MOST_WAITING: usize = 32_768;
/// The most requests waiting for their answer.
const MOST_OPEN: usize = 256;
/// The longest path written.
const MOST_PATH: usize = 256;

/// The lines not yet taken, and the requests not yet answered.
pub struct Logbook {
    pages: RefCell<Pages>,
    /// What carried the requests: `tcp` or `h3`.
    via: &'static str,
    /// The first segment of paths no line is written for.
    quiet: Option<String>,
    /// Seconds since the epoch, if anybody knows.
    clock: fn() -> Option<u64>,
}

#[derive(Default)]
struct Pages {
    lines: LogRing<MOST_WAITING, 512>,
    reported: u64,
    open: BTreeMap<u64, String>,
}

impl core::fmt::Debug for Logbook {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Logbook").finish_non_exhaustive()
    }
}

impl Logbook {
    /// An empty one. A path that begins with the segment `quiet` is another's to
    /// log, though this process answers it.
    #[must_use]
    pub fn new(via: &'static str, quiet: Option<String>, clock: fn() -> Option<u64>) -> Logbook {
        Logbook {
            pages: RefCell::default(),
            via,
            quiet,
            clock,
        }
    }

    /// A line for `head` from `peer`, all but its end.
    fn begin(&self, head: &RequestHead, peer: Option<&Endpoint>) -> String {
        let mut line = String::new();
        let time = (self.clock)().unwrap_or(0);
        let _ = write!(line, r#"{{"t":{time},"from":""#);
        network(peer, &mut line);
        let path = head
            .path
            .as_ref()
            .map(|path| path.encode())
            .unwrap_or_default();
        // A canonical path is written in bytes JSON takes as they are; a name
        // of a method is a token, which has neither quotes nor backslashes.
        let path = path.get(..MOST_PATH).unwrap_or(&path);
        let _ = write!(
            line,
            r#"","via":"{}","method":"{}","path":"{path}""#,
            self.via,
            head.method.as_str()
        );
        line
    }

    /// `head`'s request is answered.
    pub(crate) fn answered(
        &self,
        head: &RequestHead,
        peer: Option<&Endpoint>,
        status: u16,
        bytes: usize,
    ) {
        let first = head.path.as_ref().and_then(|path| path.segments().first());
        if self.quiet.is_some() && first == self.quiet.as_ref() {
            return;
        }
        let line = self.begin(head, peer);
        self.end(line, status, bytes);
    }

    /// A request that could not be read, or not be taken, was refused: there is
    /// no head to say more of, and what was sent may be secret.
    pub(crate) fn refused(
        &self,
        peer: Option<&Endpoint>,
        reason: Option<&str>,
        status: u16,
        bytes: usize,
    ) {
        let mut line = String::new();
        let time = (self.clock)().unwrap_or(0);
        let _ = write!(line, r#"{{"t":{time},"from":""#);
        network(peer, &mut line);
        let _ = write!(line, r#"","via":"{}""#, self.via);
        if let Some(reason) = reason {
            let _ = write!(line, r#","refused":"{reason}""#);
        }
        self.end(line, status, bytes);
    }

    /// `head`'s request waits for the file with this ticket.
    pub(crate) fn waits(&self, ticket: u64, head: &RequestHead, peer: Option<&Endpoint>) {
        let line = self.begin(head, peer);
        if let Ok(mut pages) = self.pages.try_borrow_mut() {
            // One whose client went is never answered: the oldest goes.
            if pages.open.len() >= MOST_OPEN {
                pages.open.pop_first();
            }
            pages.open.insert(ticket, line);
        }
    }

    /// The file with this ticket came.
    pub(crate) fn came(&self, ticket: u64, status: u16, bytes: usize) {
        let line = self
            .pages
            .try_borrow_mut()
            .ok()
            .and_then(|mut pages| pages.open.remove(&ticket));
        if let Some(line) = line {
            self.end(line, status, bytes);
        }
    }

    fn end(&self, mut line: String, status: u16, bytes: usize) {
        let _ = writeln!(line, r#","status":{status},"bytes":{bytes}}}"#);
        if let Ok(mut pages) = self.pages.try_borrow_mut() {
            pages.lines.push(line.as_bytes(), self.seconds());
        }
    }

    // Use elapsed time for retention even when wall time isn't available.
    fn seconds(&self) -> u64 {
        #[cfg(target_os = "none")]
        return ferrgate_unit::now() / 1_000_000_000;
        #[cfg(not(target_os = "none"))]
        (self.clock)().unwrap_or(0)
    }

    /// Lines evicted or discarded since startup.
    #[must_use]
    pub fn lost(&self) -> u64 {
        self.pages.try_borrow().map_or(0, |p| p.lines.lost())
    }

    /// A failed send leaves both the lines and their loss report for retry.
    pub fn flush(&self, send: impl FnOnce(&[u8]) -> bool) {
        let Ok(mut pages) = self.pages.try_borrow_mut() else {
            return;
        };
        pages.lines.expire(self.seconds());
        let lost = pages.lines.lost().saturating_sub(pages.reported);
        let sent = if lost > 0 {
            let mut lines = pages.lines.lines().to_vec();
            lines.extend_from_slice(alloc::format!("{{\"lost\":{lost}}}\n").as_bytes());
            send(&lines)
        } else {
            pages.lines.queued() > 0 && send(pages.lines.lines())
        };
        if sent {
            pages.reported = pages.lines.lost();
            pages.lines.delivered();
        }
    }

    /// The lines since last asked, whole ones; none when there are none.
    #[must_use]
    pub fn take(&self) -> Option<Vec<u8>> {
        let mut lines = None;
        self.flush(|batch| {
            lines = Some(batch.to_vec());
            true
        });
        lines
    }
}

/// `peer`'s network: an IPv4 address's /24, an IPv6 address's /48.
fn network(peer: Option<&Endpoint>, out: &mut String) {
    let Some(peer) = peer else {
        return;
    };
    let [a, b, c, d, e, f, ..] = peer.address;
    let _ = if peer.v6 {
        let [a, b, c] = [[a, b], [c, d], [e, f]].map(u16::from_be_bytes);
        write!(out, "{a:x}:{b:x}:{c:x}::/48")
    } else {
        write!(out, "{a}.{b}.{c}.0/24")
    };
}
