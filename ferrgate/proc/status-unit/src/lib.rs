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
        ],
    ),
    ("tls", &["handshakes", "failed"]),
    ("http", &["ok", "errors"]),
    ("files", &["fetched"]),
    ("keys", &["signed", "failed", "millis"]),
];

/// A unit, as last heard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heard {
    /// Its name: what follows `facts-` in its link's.
    pub name: String,
    /// Its last message's numbers: memory held, its limit, how long it has
    /// run, then its counters.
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
        let [memory, limit, ran, counts @ ..] = unit.facts.as_slice() else {
            continue;
        };
        if !core::mem::take(&mut first) {
            out.push(',');
        }
        let live = now.saturating_sub(unit.at) < SILENT;
        let _ = write!(
            out,
            r#""{name}":{{"live":{live},"memory":{memory},"limit":{limit},"uptimeMs":{ran}"#
        );
        for (counter, count) in counters.iter().zip(counts) {
            let _ = write!(out, r#","{counter}":{count}"#);
        }
        out.push('}');
    }
    out.push_str("}}");
    out
}

/// The whole answer to a client: 200 with `json`, or 405 for a method that
/// asks for more than to read.
///
/// # Errors
///
/// [`Refusal::Exhausted`] when memory is short.
pub fn respond(
    reads: bool,
    json: &str,
    side: &ClientSide,
    date: &HttpDate,
) -> Result<Vec<u8>, Refusal> {
    let mut response = Response::new(if reads { 200 } else { 405 });
    if reads {
        response.add("content-type", b"application/json")?;
    } else {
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
    let body = if reads { json.as_bytes() } else { &[] };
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

    fn heard(name: &str, facts: &[u64], at: u64) -> Heard {
        Heard {
            name: name.into(),
            facts: facts.to_vec(),
            at,
        }
    }

    #[test]
    fn units_are_named_with_their_counters_and_a_silent_one_is_not_live() {
        let units = [
            heard("tls", &[10, 20, 30, 4, 5], 9_000),
            heard("http", &[11, 21, 31, 6, 7], 1_000),
        ];
        assert_eq!(
            figures(&units, 9_500, 3),
            concat!(
                r#"{"uptimeMs":9500,"samples":3,"units":{"#,
                r#""tls":{"live":true,"memory":10,"limit":20,"uptimeMs":30,"handshakes":4,"failed":5},"#,
                r#""http":{"live":false,"memory":11,"limit":21,"uptimeMs":31,"ok":6,"errors":7}}}"#
            )
        );
    }

    #[test]
    fn an_unknown_unit_and_a_short_message_are_left_out() {
        let units = [heard("mystery", &[1, 2, 3], 0), heard("tls", &[1, 2], 0)];
        assert_eq!(
            figures(&units, 1, 0),
            r#"{"uptimeMs":1,"samples":0,"units":{}}"#
        );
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
            String::from_utf8(respond(reads, "{}", &side(head), &date).unwrap()).unwrap()
        };
        let read = text(true, false);
        assert!(read.starts_with("HTTP/1.1 200 "));
        assert!(read.contains("cache-control: no-store\r\n"));
        assert!(read.ends_with("content-length: 2\r\n\r\n{}"));
        assert!(text(true, true).ends_with("content-length: 2\r\n\r\n"));
        let refused = text(false, false);
        assert!(refused.starts_with("HTTP/1.1 405 "));
        assert!(refused.contains("allow: GET, HEAD\r\n"));
        assert!(refused.ends_with("content-length: 0\r\n\r\n"));
    }
}
