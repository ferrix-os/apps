//! `fg-status`: the service's own live figures as JSON, for a page that shows
//! them. It takes `fg-proxy`'s place on `fg-http`'s `proxy` link, so a plan
//! routes to it as to any upstream, and hears each other unit on a `facts-`
//! link (`ferrgate-unit`'s facts). It has no other link: it reaches no
//! network, no file and no key, and says only counts.
//!
//! This is the logic, host-tested; the program around it is `main.rs`.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![deny(clippy::arithmetic_side_effects)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;

use ferrgate_http1::response::{Body, Context, Origin, Persist, Policy, Response};
use ferrgate_http1::{HttpDate, Refusal};
use ferrgate_proxy::exchange::ClientSide;
use ferrgate_unit::COMMON;

/// How long a unit may be silent before it is shown as such, milliseconds.
pub const SILENT: u64 = 5_000;

/// What each unit counts, in the order it sends them.
const COUNTERS: &[(&str, &[&str])] = &[
    (
        "net",
        &[
            "open",
            "refused",
            "framesIn",
            "bytesIn",
            "framesOut",
            "bytesOut",
            "accepted",
            "unmatchedTcp",
            "backlogFull",
            "unboundUdp",
            "icmp",
            "otherProtocols",
            "malformed",
            "notOurs",
            "cookies",
            "cookiesTaken",
        ],
    ),
    (
        "tls",
        &[
            "handshakes",
            "failed",
            "classical",
            "unsigned",
            "resumed",
            "limited",
        ],
    ),
    (
        "quic",
        &[
            "open",
            "datagramsIn",
            "datagramsOut",
            "connections",
            "ok",
            "errors",
            "repeated",
            "broken",
            "noPlace",
            "limited",
            "limitedRequests",
        ],
    ),
    (
        "http",
        &[
            "ok",
            "errors",
            "client",
            "notFound",
            "failed",
            "unavailable",
            "limitedRequests",
        ],
    ),
    ("files", &["sent", "current", "missing", "bytes"]),
    (
        "keys",
        &[
            "signed",
            "failed",
            "millis",
            "slowest",
            "totalMs",
            "logins",
            "connections",
            "limited",
            "until",
            "published",
            "looks",
            "lookFailures",
            "renewals",
            "renewalFailures",
        ],
    ),
    ("status", &["answers"]),
];

/// A unit, as last heard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heard {
    /// Its name: what follows `facts-` in its link's.
    pub name: String,
    /// Its last message's numbers: [`COMMON`]'s, then its counters.
    pub facts: Vec<u64>,
    /// When that came, milliseconds on the machine's clock.
    pub at: u64,
}

/// The figures at `now`, milliseconds since the machine started.
#[must_use]
pub fn figures(units: &[Heard], now: u64, samples: u64) -> String {
    let mut out = String::new();
    let _ = write!(out, r#"{{"uptimeMs":{now},"samples":{samples},"units":{{"#);
    let mut first = true;
    for unit in units {
        let Some((name, counters)) = COUNTERS.iter().find(|(name, _)| *name == unit.name) else {
            continue;
        };
        if unit.facts.len() < COMMON.len() {
            continue;
        }
        if !core::mem::take(&mut first) {
            out.push(',');
        }
        let live = now.saturating_sub(unit.at) < SILENT;
        let _ = write!(out, r#""{name}":{{"live":{live}"#);
        for (counter, count) in COMMON.iter().chain(*counters).zip(&unit.facts) {
            let _ = write!(out, r#","{counter}":{count}"#);
        }
        out.push('}');
    }
    out.push_str("}}");
    out
}

/// How many moments the history keeps, and how far apart at first.
const MOMENTS: usize = 240;
const STEP: u64 = 5_000;

/// What the history keeps of each moment: the sums a page draws its lines
/// from. Every one but `memory` only grows while its units run.
const KEPT: [(&str, &[(&str, &str)]); 8] = [
    (
        "memory",
        &[
            ("net", "memory"),
            ("tls", "memory"),
            ("quic", "memory"),
            ("http", "memory"),
            ("files", "memory"),
            ("keys", "memory"),
            ("status", "memory"),
        ],
    ),
    (
        "awakeMs",
        &[
            ("net", "awakeMs"),
            ("tls", "awakeMs"),
            ("quic", "awakeMs"),
            ("http", "awakeMs"),
            ("files", "awakeMs"),
            ("keys", "awakeMs"),
            ("status", "awakeMs"),
        ],
    ),
    ("bytesIn", &[("net", "bytesIn")]),
    ("bytesOut", &[("net", "bytesOut")]),
    ("visits", &[("tls", "handshakes"), ("quic", "connections")]),
    (
        "replies",
        &[
            ("http", "ok"),
            ("http", "errors"),
            ("quic", "ok"),
            ("quic", "errors"),
        ],
    ),
    ("signed", &[("keys", "signed")]),
    ("signMs", &[("keys", "totalMs")]),
];

/// The figures since the start, in at most [`MOMENTS`] moments: when they are
/// full every second one goes and the step between them doubles, so the whole
/// time stays in sight at a fixed cost.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct History {
    step: u64,
    next: u64,
    moments: Vec<(u64, [u64; KEPT.len()])>,
}

impl Default for History {
    fn default() -> Self {
        Self {
            step: STEP,
            next: 0,
            moments: Vec::new(),
        }
    }
}

impl History {
    /// Keep `units` as they are at `now`, if a step has passed.
    pub fn note(&mut self, units: &[Heard], now: u64) {
        if now < self.next
            || !units
                .iter()
                .any(|unit| unit.name == "net" && !unit.facts.is_empty())
        {
            return;
        }
        if self.moments.len() >= MOMENTS {
            let mut keep = false;
            self.moments.retain(|_| {
                keep = !keep;
                keep
            });
            self.step = self.step.saturating_mul(2);
        }
        self.next = now.saturating_add(self.step);
        let sums = KEPT.map(|(_, parts)| {
            parts.iter().fold(0_u64, |sum, (unit, counter)| {
                sum.saturating_add(value(units, unit, counter).unwrap_or(0))
            })
        });
        self.moments.push((now, sums));
    }

    /// It as JSON: the columns' names, then a row for each moment, its time
    /// first.
    #[must_use]
    pub fn json(&self) -> String {
        let mut out = String::from(r#"{"columns":["uptimeMs""#);
        for (name, _) in KEPT {
            let _ = write!(out, r#","{name}""#);
        }
        out.push_str(r#"],"rows":["#);
        for (at, (time, sums)) in self.moments.iter().enumerate() {
            let _ = write!(out, "{}[{time}", if at == 0 { "" } else { "," });
            for sum in sums {
                let _ = write!(out, ",{sum}");
            }
            out.push(']');
        }
        out.push_str("]}");
        out
    }
}

/// `counter` of the unit `name`, as last heard.
fn value(units: &[Heard], name: &str, counter: &str) -> Option<u64> {
    let (_, counters) = COUNTERS.iter().find(|(unit, _)| *unit == name)?;
    let at = COMMON
        .iter()
        .chain(*counters)
        .position(|other| *other == counter)?;
    units
        .iter()
        .find(|unit| unit.name == name)?
        .facts
        .get(at)
        .copied()
}

/// The proofs a certificate authority may ask this site for (RFC 8555 §8.3), as
/// who renews the certificate told them. The latest few.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Proofs(Vec<(String, String)>);

/// Where they are asked for.
const PROOFS: &[u8] = b"/.well-known/acme-challenge/";
/// How a proof is told: this, the token, a space, the proof.
pub const PROOF: &[u8] = b"PROOF ";
/// The most kept.
const MOST_PROOFS: usize = 4;

impl Proofs {
    /// Take one, if `message` tells one.
    pub fn hear(&mut self, message: &[u8]) {
        let told = message
            .strip_prefix(PROOF)
            .and_then(|told| core::str::from_utf8(told).ok())
            .and_then(|told| told.split_once(' '));
        if let Some((token, proof)) = told {
            if self.0.len() >= MOST_PROOFS {
                self.0.remove(0);
            }
            self.0.push((token.into(), proof.into()));
        }
    }

    /// The proof `request` asks for: none for a request for anything else, and
    /// an empty one where there is none.
    #[must_use]
    pub fn asked(&self, request: &[u8]) -> Option<&str> {
        let token = asked_path(request).strip_prefix(PROOFS)?;
        let known = self.0.iter().find(|(known, _)| known.as_bytes() == token);
        Some(known.map_or("", |(_, proof)| proof.as_str()))
    }
}

/// A request's path, without its query.
fn asked_path(request: &[u8]) -> &[u8] {
    let line = request.split(|&byte| byte == b'\r').next().unwrap_or(&[]);
    let path = line.split(|&byte| byte == b' ').nth(1).unwrap_or(&[]);
    path.split(|&byte| byte == b'?').next().unwrap_or(&[])
}

/// What a request's path asks for: its last segment.
#[must_use]
pub fn asked_name(request: &[u8]) -> &str {
    core::str::from_utf8(asked_path(request))
        .ok()
        .and_then(|path| path.rsplit('/').next())
        .unwrap_or("")
}

/// The whole answer to a client: 200 with `body` of `kind`, 404 without one, or 405 for
/// a method that asks for more than to read.
///
/// # Errors
///
/// [`Refusal::Exhausted`] when memory is short.
pub fn respond(
    reads: bool,
    kind: &str,
    body: Option<&str>,
    side: &ClientSide,
    date: &HttpDate,
) -> Result<Vec<u8>, Refusal> {
    let status = match body {
        _ if !reads => 405,
        Some(_) => 200,
        None => 404,
    };
    let mut response = Response::new(status);
    if status == 200 {
        response.add("content-type", kind.as_bytes())?;
    } else if status == 405 {
        response.add("allow", b"GET, HEAD")?;
    }
    response.add("cache-control", b"no-store")?;
    response.secure(
        &Policy::DEFAULT,
        Context {
            tls: side.tls,
            origin: Origin::Own,
            html: false,
        },
    )?;
    let body = body.filter(|_| reads).unwrap_or("").as_bytes();
    let length = Body::Length(u64::try_from(body.len()).unwrap_or(0));
    let mut out = Vec::new();
    response.write(date, length, side.persist, &mut out)?;
    if !side.head_request {
        out.extend_from_slice(body);
    }
    Ok(out)
}

/// Whether the client's connection closes after the answer.
#[must_use]
pub fn closes(side: &ClientSide) -> bool {
    side.persist == Persist::Close
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;

    fn heard(name: &str, facts: &[u64], at: u64) -> Heard {
        Heard {
            name: name.into(),
            facts: facts.to_vec(),
            at,
        }
    }

    fn facts(from: u64, own: &[u64]) -> Vec<u64> {
        (from..)
            .take(COMMON.len())
            .chain(own.iter().copied())
            .collect()
    }

    #[test]
    fn units_are_named_with_their_counters_and_a_silent_one_is_not_live() {
        let units = [
            heard("tls", &facts(10, &[4, 5, 6, 7, 1, 2]), 9_000),
            heard("status", &facts(20, &[8]), 1_000),
        ];
        assert_eq!(
            figures(&units, 9_500, 3),
            concat!(
                r#"{"uptimeMs":9500,"samples":3,"units":{"#,
                r#""tls":{"live":true,"memory":10,"limit":11,"uptimeMs":12,"peak":13,"objects":14,"#,
                r#""quotaRefusals":15,"wakes":16,"awakeMs":17,"start":18,"#,
                r#""handshakes":4,"failed":5,"classical":6,"unsigned":7,"resumed":1,"limited":2},"#,
                r#""status":{"live":false,"memory":20,"limit":21,"uptimeMs":22,"peak":23,"objects":24,"#,
                r#""quotaRefusals":25,"wakes":26,"awakeMs":27,"start":28,"answers":8}}}"#
            )
        );
    }

    #[test]
    fn an_unknown_unit_and_a_short_message_are_left_out() {
        let units = [
            heard("mystery", &facts(0, &[]), 0),
            heard("tls", &[1, 2], 0),
        ];
        assert_eq!(
            figures(&units, 1, 0),
            r#"{"uptimeMs":1,"samples":0,"units":{}}"#
        );
    }

    #[test]
    fn the_history_keeps_the_whole_time_in_a_fixed_room() {
        let mut history = History::default();
        let mut now = 0;
        while now < 10 * 24 * 3_600_000 {
            history.note(&[heard("net", &facts(now, &[0; 14]), now)], now);
            now += 1_000;
        }
        assert!((MOMENTS / 2..=MOMENTS).contains(&history.moments.len()));
        assert_eq!(history.moments[0].0, 0);
        assert!(now - history.moments.last().unwrap().0 <= 2 * history.step);
        assert!(history.moments.is_sorted());
        assert!(history.json().len() < 40_000);
        assert!(history.json().starts_with(
            r#"{"columns":["uptimeMs","memory","awakeMs","bytesIn","bytesOut","visits","replies","signed","signMs"],"rows":[[0,0,7,"#
        ));
    }

    #[test]
    fn every_kept_sum_is_a_counter() {
        for (_, parts) in KEPT {
            for (unit, counter) in parts {
                let units = [heard(unit, &[1; 32], 0)];
                assert_eq!(value(&units, unit, counter), Some(1), "{unit} {counter}");
            }
        }
    }

    #[test]
    fn a_path_s_last_segment_is_what_is_asked() {
        assert_eq!(
            asked_name(b"GET /metrics/now.json?x=/y HTTP/1.1\r\n"),
            "now.json"
        );
        assert_eq!(asked_name(b"GET"), "");
        assert_eq!(asked_name(b""), "");
    }

    fn side(head_request: bool) -> ClientSide {
        ClientSide {
            tls: true,
            http10: false,
            head_request,
            persist: Persist::KeepAlive,
            policy: Policy::DEFAULT,
        }
    }

    #[test]
    fn a_read_is_answered_and_anything_else_refused() {
        let date = HttpDate::NO_CLOCK;
        let text = |reads, head| {
            String::from_utf8(
                respond(reads, "application/json", Some("{}"), &side(head), &date).unwrap(),
            )
            .unwrap()
        };
        let read = text(true, false);
        assert!(read.starts_with("HTTP/1.1 200 "));
        assert!(read.contains("cache-control: no-store\r\n"));
        assert!(read.ends_with("content-length: 2\r\n\r\n{}"));
        assert!(text(true, true).ends_with("content-length: 2\r\n\r\n"));
        let none =
            String::from_utf8(respond(true, "", None, &side(false), &date).unwrap()).unwrap();
        assert!(none.starts_with("HTTP/1.1 404 "));
        let refused = text(false, false);
        assert!(refused.starts_with("HTTP/1.1 405 "));
        assert!(refused.contains("allow: GET, HEAD\r\n"));
        assert!(refused.ends_with("content-length: 0\r\n\r\n"));
    }

    #[test]
    fn a_proof_is_found_by_its_token_alone_and_the_oldest_goes() {
        let mut proofs = Proofs::default();
        for at in 0..6 {
            proofs.hear(format!("PROOF token{at} token{at}.print").as_bytes());
        }
        proofs.hear(b"PROOF broken");
        proofs.hear(b"FACT");
        let get = |path: &str| format!("GET {path} HTTP/1.1\r\nHost: a\r\n\r\n");
        let of = |path: &str| proofs.asked(get(path).as_bytes()).map(String::from);
        assert_eq!(
            of("/.well-known/acme-challenge/token5").as_deref(),
            Some("token5.print")
        );
        for none in ["token1", "token", "", "x/token5"] {
            let path = format!("/.well-known/acme-challenge/{none}");
            assert_eq!(of(&path).as_deref(), Some(""), "{none}");
        }
        assert_eq!(of("/metrics/now.json"), None);
    }
}
