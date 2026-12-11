//! `fg-proxy-selftest`'s logic: fg-proxy's code between fg-http's request
//! parser and an upstream in memory, in one process (the processes, their
//! channel and fg-net's sockets come with the skeleton), under max in the
//! app test `proxy` and on the host in its test below.
//!
//! The upstream reads what ferrgate sends it with `ferrgate-http1`'s own
//! strict request parser, so the request going up is held to the rules a
//! client's is. Lines, each starting `fg-proxy-selftest: `: the upstream
//! request, the response relayed, a malformed answer's 502, a slow
//! upstream's 504, the pool's reuse, and `passed` last; or
//! `FAILED: <why>`.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::net::{IpAddr, Ipv4Addr};

use ferrgate_http1::response::{Persist, Policy};
use ferrgate_http1::{Event, HttpDate, Limits, Options, RequestHead, RequestParser};
use ferrgate_proxy::exchange::{ClientSide, Exchange, Outcome, Timeouts, Wait, Why};
use ferrgate_proxy::forward::Client;
use ferrgate_proxy::pool::{Pool, Take};
use ferrgate_proxy::request::{BodyWriter, Upstream, write_head};

#[cfg(test)]
mod tests;

/// The line prefix.
const PREFIX: &str = "fg-proxy-selftest: ";

/// The client's request: a chunked body, and forwarding fields it has no
/// business sending.
const CLIENT_REQUEST: &[u8] = b"POST /api/items?page=2 HTTP/1.1\r\nHost: shop.test\r\n\
    X-Forwarded-For: 10.6.6.6\r\nForwarded: for=10.6.6.6;proto=https\r\n\
    X-Real-IP: 10.6.6.6\r\nContent-Type: application/json\r\n\
    Transfer-Encoding: chunked\r\n\r\n7\r\n{\"a\":1}\r\n0\r\n\r\n";

/// Run the self-test at `now` (Unix seconds, for `Date`); `say` gets each
/// line. Whether it passed.
pub fn run(now: u64, say: &mut dyn FnMut(&str)) -> bool {
    match steps(now, say) {
        Ok(()) => {
            say(&format!("{PREFIX}passed"));
            true
        }
        Err(why) => {
            say(&format!("{PREFIX}FAILED: {why}"));
            false
        }
    }
}

/// What fg-http read of a request: its head and its body, decoded.
fn read_request(bytes: &[u8]) -> Result<(RequestHead, Vec<u8>), String> {
    let mut parser = RequestParser::new(Options::default());
    let mut rest = bytes;
    let mut head = None;
    let mut body = Vec::new();
    loop {
        let (taken, event) = parser.advance(rest);
        match event {
            Event::Head(read) => head = Some(*read),
            Event::Data(data) => body.extend_from_slice(data),
            Event::End => break,
            Event::NeedMore => return Err("the request is short".into()),
            Event::Refused(refusal) => return Err(format!("refused {refusal:?}")),
        }
        rest = rest.get(taken..).unwrap_or_default();
    }
    Ok((head.ok_or_else(|| String::from("no head"))?, body))
}

/// A chunked body's data, decoded by ferrgate-http1's own decoder; `None`
/// when it is not one whole chunked body.
fn dechunk(mut body: &[u8]) -> Option<Vec<u8>> {
    use ferrgate_http1::chunked::{Chunk, Chunked};
    let mut decoder = Chunked::new(&Limits::DEFAULT);
    let mut data = Vec::new();
    loop {
        let (taken, chunk) = decoder.advance(body);
        match chunk {
            Chunk::Data { start, length } => {
                data.extend_from_slice(body.get(start..start.checked_add(length)?)?);
            }
            Chunk::End => return body.get(taken..)?.is_empty().then_some(data),
            Chunk::NeedMore | Chunk::Refused(_) => return None,
        }
        body = body.get(taken..)?;
    }
}

/// The client: an address of the documentation range, over TLS.
fn client() -> Client {
    Client {
        address: IpAddr::V4(Ipv4Addr::new(198, 51, 100, 23)),
        tls: true,
        host: "shop.test".into(),
        port: 443,
        trusted: false,
    }
}

/// The client's side of an exchange.
fn client_side() -> ClientSide {
    ClientSide {
        tls: true,
        http10: false,
        head_request: false,
        persist: Persist::KeepAlive,
        policy: Policy::DEFAULT,
    }
}

/// The steps, the first failure's reason.
fn steps(now: u64, say: &mut dyn FnMut(&str)) -> Result<(), String> {
    let date = HttpDate::from_unix(now);
    let mut pool = Pool::new(1);

    // fg-http reads the client's request; fg-proxy writes the upstream's.
    let (head, body) = read_request(CLIENT_REQUEST)?;
    let Take::Open(connection) = pool.take() else {
        return Err("the pool gave no connection".into());
    };
    let mut wire = Vec::new();
    let upstream = Upstream {
        host: "backend.internal:8080".into(),
        pass_host: true,
    };
    let framing = write_head(&head, &upstream, &client(), &mut wire)
        .map_err(|refusal| format!("upstream head: {refusal:?}"))?;
    let mut writer = BodyWriter::new(framing);
    writer
        .data(&body, &mut wire)
        .and_then(|()| writer.end(&mut wire))
        .map_err(|error| format!("upstream body: {error:?}"))?;

    // The upstream reads it as strictly as fg-http reads a client.
    let (seen, seen_body) = read_request(&wire).map_err(|why| format!("upstream reads: {why}"))?;
    let forwarded_for = seen.field("x-forwarded-for");
    let forwarded = seen.field("forwarded");
    let fields_ok = forwarded_for == Some(&b"198.51.100.23"[..])
        && forwarded == Some(&b"for=198.51.100.23;proto=https;host=shop.test"[..])
        && seen.field("x-real-ip").is_none()
        && seen.field("x-forwarded-proto") == Some(&b"https"[..])
        && seen.authority.host == "shop.test";
    if !fields_ok || seen_body != b"{\"a\":1}" {
        return Err(format!(
            "the upstream request: for {forwarded_for:?}, forwarded {forwarded:?}, body {seen_body:?}"
        ));
    }
    say(&format!(
        "{PREFIX}upstream request is ferrgate's, the client's forwarding fields dropped"
    ));

    // The upstream answers in pieces; the client gets ferrgate's head.
    let mut exchange = Exchange::new(client_side(), Limits::DEFAULT, Timeouts::DEFAULT, 0);
    exchange.connected();
    exchange.request_sent(1);
    let answer: &[u8] = b"HTTP/1.1 200 OK\r\nServer: backend/9.9\r\nX-Powered-By: Rails\r\n\
        Content-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n\
        2\r\n{}\r\n0\r\n\r\n";
    let mut out = Vec::new();
    let mut outcome = Outcome::Continue;
    for (index, piece) in answer.chunks(5).enumerate() {
        outcome = exchange.upstream(piece, 2_u64.saturating_add(index as u64), &date, &mut out);
    }
    let Outcome::Done {
        reusable: true,
        close_client: false,
    } = outcome
    else {
        return Err(format!("the relayed response ended {outcome:?}"));
    };
    let text = String::from_utf8_lossy(&out).into_owned();
    let (head_text, body_bytes) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let relayed = head_text.starts_with("HTTP/1.1 200 OK\r\ndate: ")
        && !head_text.contains("backend/9.9")
        && !head_text.contains("Rails")
        && head_text.contains("strict-transport-security: ")
        && head_text.ends_with("transfer-encoding: chunked")
        && dechunk(body_bytes.as_bytes()).as_deref() == Some(&b"{}"[..]);
    if !relayed {
        return Err(format!("the relayed response: {text:?}"));
    }
    say(&format!(
        "{PREFIX}response relayed, Server and X-Powered-By dropped, secure headers added"
    ));
    if !pool.give_back(connection, true, 3) {
        return Err("the connection was not kept".into());
    }

    // A response no reader could agree on: 502, and the connection closed.
    let Take::Idle(again) = pool.take() else {
        return Err("the pool did not reuse its connection".into());
    };
    let mut exchange = Exchange::new(client_side(), Limits::DEFAULT, Timeouts::DEFAULT, 10);
    exchange.connected();
    exchange.request_sent(10);
    let mut out = Vec::new();
    let outcome = exchange.upstream(
        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nTransfer-Encoding: chunked\r\n\r\n",
        11,
        &date,
        &mut out,
    );
    if !matches!(
        outcome,
        Outcome::Failed {
            status: 502,
            close_client: false,
            ..
        }
    ) || !out.starts_with(b"HTTP/1.1 502 Bad Gateway\r\n")
    {
        return Err(format!("a malformed upstream: {outcome:?}"));
    }
    if pool.give_back(again, false, 11) {
        return Err("a connection after a framing error was kept".into());
    }
    say(&format!(
        "{PREFIX}malformed upstream answered 502, its connection closed"
    ));

    // An upstream that never answers: 504 at the first-byte deadline.
    let mut exchange = Exchange::new(client_side(), Limits::DEFAULT, Timeouts::DEFAULT, 100);
    exchange.connected();
    exchange.request_sent(100);
    let mut out = Vec::new();
    let early = exchange.tick(30_099, &date, &mut out);
    let late = exchange.tick(30_100, &date, &mut out);
    if early != Outcome::Continue
        || late
            != (Outcome::Failed {
                status: 504,
                close_client: false,
                why: Why::Timeout(Wait::FirstByte),
            })
        || !out.starts_with(b"HTTP/1.1 504 Gateway Timeout\r\n")
    {
        return Err(format!("a slow upstream: {early:?} then {late:?}"));
    }
    say(&format!(
        "{PREFIX}slow upstream answered 504 at its first-byte deadline"
    ));

    // The pool's cap: one connection, so a second request in flight waits.
    let Take::Open(_) = pool.take() else {
        return Err("no new connection after the bad one".into());
    };
    if pool.take() != Take::Full {
        return Err("the pool went past its cap".into());
    }
    say(&format!(
        "{PREFIX}pool reused its connection and held its cap"
    ));
    Ok(())
}
