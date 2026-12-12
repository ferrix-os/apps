//! Convert one complete `fg-proxy` reply to a response for a multiplexed
//! codec. The proxy has already applied the secure headers and written the
//! reply in HTTP/1.1 form. Read it again at the channel boundary.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use ferrgate_http1::response::{NEVER_SENT, Response};
use ferrgate_http1::syntax::trim_ows;
use ferrgate_http1::{Limits, Refusal};
use ferrgate_proxy::response::{BodyFraming, Event, ResponseParser, UpstreamRefusal};

use crate::exchange::{Payload, Ready};

/// Decode the bytes of a whole proxy answer after the channel has checked
/// its wire size. Apply the route's fields last. The codec supplies Date and
/// frames the decoded payload. For HEAD the representation length, if known,
/// is metadata only and accompanies [`Payload::None`].
///
/// # Errors
///
/// 502 for a malformed, incomplete or oversized reply, 503 on exhaustion.
pub fn decode(
    bytes: &[u8],
    head_only: bool,
    route_headers: &[(String, String)],
) -> Result<Ready, u16> {
    let mut parser = ResponseParser::new(head_only, Limits::DEFAULT);
    let (taken, event) = parser.advance(bytes);
    // fg-proxy drops interim responses and re-frames close-delimited
    // upstream bodies as chunked for every client except HTTP/1.0.
    let head = match event {
        Event::Head(head) if head.framing != BodyFraming::Close => head,
        Event::Refused(UpstreamRefusal::Exhausted) => return Err(503),
        _ => return Err(502),
    };
    let data = read_body(&mut parser, bytes.get(taken..).ok_or(502_u16)?)?;
    if (head.status == 204 && head.length.is_some()) || (head.status == 205 && !data.is_empty()) {
        return Err(502);
    }
    let mut response = Response {
        status: head.status,
        fields: head.fields,
    };
    // ResponseParser already removed connection options, the fields they
    // named and all HTTP/1 framing. A route cannot put them back.
    response.fields.retain(|field| allowed(&field.name));
    for (name, value) in route_headers {
        if allowed(name) {
            response
                .fields
                .retain(|field| !field.name.eq_ignore_ascii_case(name));
            response
                .add(name, trim_ows(value.as_bytes()))
                .map_err(field_error)?;
        }
    }
    if head_only && let Some(length) = head.length {
        response
            .add("content-length", length.to_string().as_bytes())
            .map_err(field_error)?;
    }
    Ok(Ready {
        response,
        body: if head.framing == BodyFraming::None {
            Payload::None
        } else {
            Payload::Bytes(data)
        },
        head_only,
        refused: false,
    })
}

fn field_error(error: Refusal) -> u16 {
    if error == Refusal::Exhausted {
        503
    } else {
        502
    }
}

fn allowed(name: &str) -> bool {
    const RESERVED: &[&str] = &[
        "connection",
        "keep-alive",
        "proxy-connection",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
        "proxy-authenticate",
        "proxy-authorization",
        "content-length",
        "date",
    ];
    !RESERVED
        .iter()
        .chain(NEVER_SENT)
        .any(|reserved| name.eq_ignore_ascii_case(reserved))
}

/// The parser enforces the body limit on both fixed and chunked data.
/// End must coincide exactly with the end of the channel's reply.
fn read_body(parser: &mut ResponseParser, mut input: &[u8]) -> Result<Vec<u8>, u16> {
    let mut body = Vec::new();
    loop {
        let (taken, event) = parser.advance(input);
        let (consumed, rest) = input.split_at_checked(taken).ok_or(502_u16)?;
        match event {
            Event::Data { start, length } if length != 0 => {
                let data = consumed
                    .get(start..)
                    .and_then(|bytes| bytes.get(..length))
                    .ok_or(502_u16)?;
                body.try_reserve(length).map_err(|_| 503_u16)?;
                body.extend_from_slice(data);
            }
            Event::End { .. } if rest.is_empty() => return Ok(body),
            _ => return Err(502),
        }
        input = rest;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrgate_http1::HttpDate;
    use ferrgate_http1::response::{Persist, Policy};
    use ferrgate_proxy::exchange::{ClientSide, Exchange, Outcome, Timeouts};

    #[test]
    fn actual_proxy_reply_keeps_secure_fields_and_decodes_chunked_content() {
        let client = ClientSide {
            tls: true,
            http10: false,
            head_request: false,
            persist: Persist::KeepAlive,
            policy: Policy::DEFAULT,
        };
        let mut exchange = Exchange::new(client, Limits::DEFAULT, Timeouts::DEFAULT, 0);
        exchange.connected();
        exchange.request_sent(10);
        let mut wire = Vec::new();
        let outcome = exchange.upstream(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Type: text/plain\r\n\r\n\
              3\r\na\0b\r\n2\r\ncd\r\n0\r\n\r\n",
            20,
            &HttpDate::from_unix(1_765_400_000),
            &mut wire,
        );
        assert!(matches!(outcome, Outcome::Done { .. }));
        let ready = decode(&wire, false, &[]).unwrap();
        assert_eq!(ready.response.status, 200);
        assert!(ready.response.has("strict-transport-security"));
        assert!(ready.response.has("content-type"));
        assert!(!ready.response.has("transfer-encoding"));
        assert!(!ready.response.has("content-length"));
        assert!(!ready.response.has("date"));
        assert!(!ready.refused && !ready.head_only);
        assert_eq!(ready.body, Payload::Bytes(b"a\0bcd".to_vec()));
    }

    #[test]
    fn route_replaces_matching_fields_and_cannot_set_framing() {
        let bytes =
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 3\r\nConnection: X-Local, close\r\n\
            X-Local: private\r\nKeep-Alive: timeout=5\r\nUpgrade: h2c\r\nX-Site: old\r\n\
            X-Site: older\r\nSet-Cookie: a=1\r\nSet-Cookie: b=2\r\n\r\nerr";
        let headers = [
            ("X-Site".into(), " replaced ".into()),
            ("content-length".into(), "120".into()),
            ("Transfer-Encoding".into(), "chunked".into()),
            ("connection".into(), "close".into()),
            ("server".into(), "hidden".into()),
        ];
        let ready = decode(bytes, false, &headers).unwrap();
        assert_eq!(ready.response.status, 404);
        assert_eq!(ready.body, Payload::Bytes(b"err".to_vec()));
        let fields: Vec<_> = ready
            .response
            .fields
            .iter()
            .map(|f| (f.name.as_str(), f.value.as_slice()))
            .collect();
        assert_eq!(
            fields,
            [
                ("set-cookie", b"a=1".as_slice()),
                ("set-cookie", b"b=2".as_slice()),
                ("x-site", b"replaced".as_slice()),
            ]
        );
        assert_eq!(
            decode(bytes, false, &[("x-site".into(), "a\r\nb".into())]),
            Err(502)
        );
    }

    #[test]
    fn head_length_is_metadata_even_for_a_large_representation() {
        let bytes = b"HTTP/1.1 200 OK\r\nContent-Length: 999999999999999999\r\n\r\n";
        let ready = decode(bytes, true, &[]).unwrap();
        assert!(ready.head_only);
        assert_eq!(ready.body, Payload::None);
        assert_eq!(ready.response.fields[0].name, "content-length");
        assert_eq!(ready.response.fields[0].value, b"999999999999999999");
        assert_eq!(decode(bytes, false, &[]), Err(502));
        assert_eq!(
            decode(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nx", true, &[]),
            Err(502)
        );
    }

    #[test]
    fn no_body_is_distinct_from_an_empty_body() {
        for (wire, head) in [
            (b"HTTP/1.1 200 OK\r\n\r\n".as_slice(), true),
            (b"HTTP/1.1 204 No Content\r\n\r\n", false),
            (b"HTTP/1.1 304 Not Modified\r\n\r\n", false),
        ] {
            let ready = decode(wire, head, &[]).unwrap();
            assert_eq!(ready.body, Payload::None);
            assert!(!ready.response.has("content-length"));
        }
        let empty = decode(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n", false, &[]).unwrap();
        assert_eq!(empty.body.length(), Some(0));
    }

    #[test]
    fn one_whole_framed_answer_is_required() {
        let bad: &[&[u8]] = &[
            b"",
            b"HTTP/1.1 200 OK\n\n",
            b"HTTP/1.1 101 Switching Protocols\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nBad Field: value\r\n\r\n",
            b"HTTP/1.1 200 OK\r\n\r\nunknown length",
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nx",
            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\nHTTP/1.1 204 No Content\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nContent-Length: 0\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 0\r\n\r\n0\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\nx\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\nx",
            b"HTTP/1.1 204 No Content\r\n\r\nx",
            b"HTTP/1.1 205 Reset Content\r\nContent-Length: 1\r\n\r\nx",
            b"HTTP/1.1 304 Not Modified\r\n\r\nx",
        ];
        for wire in bad {
            assert_eq!(decode(wire, false, &[]), Err(502), "{wire:?}");
        }
    }

    #[test]
    fn chunked_limit_is_on_the_sum_of_data() {
        let mut wire = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n100000\r\n".to_vec();
        wire.extend(core::iter::repeat_n(b'x', 1_048_576));
        wire.extend_from_slice(b"\r\n");
        let mut complete = wire.clone();
        complete.extend_from_slice(b"0\r\n\r\n");
        assert_eq!(
            decode(&complete, false, &[]).unwrap().body.length(),
            Some(Limits::DEFAULT.body)
        );
        wire.extend_from_slice(b"1\r\ny\r\n0\r\n\r\n");
        assert_eq!(decode(&wire, false, &[]), Err(502));
    }
}
