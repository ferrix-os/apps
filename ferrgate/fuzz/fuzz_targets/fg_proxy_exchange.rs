//! fg-proxy's exchange: an upstream's bytes, cut anywhere, then its close or
//! a timeout. It never panics; what goes to the client is a response head
//! of ferrgate's (`HTTP/1.1 `, then `date`), and no `Server` or
//! `X-Powered-By` field the upstream set reaches it.

#![no_main]

use ferrgate_http1::response::{Persist, Policy};
use ferrgate_http1::{HttpDate, Limits};
use ferrgate_proxy::exchange::{ClientSide, Exchange, Timeouts};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((&first, input)) = data.split_first() else {
        return;
    };
    let client = ClientSide {
        tls: first & 1 == 1,
        http10: first & 2 == 2,
        head_request: first & 4 == 4,
        persist: if first & 8 == 8 {
            Persist::Close
        } else {
            Persist::KeepAlive
        },
        policy: Policy::DEFAULT,
    };
    let date = HttpDate::from_unix(1_765_400_000);
    let mut exchange = Exchange::new(client, Limits::DEFAULT, Timeouts::DEFAULT, 0);
    exchange.connected();
    exchange.request_sent(0);
    let mut out = Vec::new();
    let step = usize::from(first >> 4).max(1);
    for (index, piece) in input.chunks(step).enumerate() {
        let _ = exchange.upstream(piece, u64::try_from(index).unwrap_or(0), &date, &mut out);
    }
    if first & 0x80 == 0x80 {
        let _ = exchange.tick(u64::MAX, &date, &mut out);
    } else {
        let _ = exchange.upstream_closed(&date, &mut out);
    }
    if !out.is_empty() {
        assert!(out.starts_with(b"HTTP/1.1 "));
        let head_end = out
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .unwrap_or(out.len());
        let head = String::from_utf8_lossy(&out[..head_end]).to_ascii_lowercase();
        assert!(head.contains("\r\ndate: "));
        assert!(!head.contains("\r\nserver:") && !head.contains("\r\nx-powered-by:"));
    }
});
