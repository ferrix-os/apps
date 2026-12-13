# ferrgate: the protocol layer

Part of the ferrgate design ([DESIGN.md](DESIGN.md)). Design only. Every protocol
here is written for ferrgate from the RFCs named; no web server's source was read. Where a figure
or a document's state is from memory rather than from a page read for this design, it says so.

## 1. Rules every parser keeps

These hold for HTTP/1.1, HPACK, HTTP/2, QPACK, HTTP/3, QUIC, WebSocket and WebTransport framing,
the configuration's TOML, ACME's JSON and every `ferrgate-proto` message.

1. **Sans-IO.** A parser is a value fed bytes and asked for events, with the clock passed in, as
   `nettcp`'s `Connection` is. It holds no handle and calls no kernel. That is what lets `cargo
   test`, Miri and the fuzzers drive every state on the host.
2. **Byte-at-a-time correct.** Any split of the input into chunks gives the same events; a fuzz
   property holds every parser to it (`VERIFICATION.md` §2.2). Request smuggling lives in the
   difference between two readings of one stream, and a parser that changes its reading with
   the chunking is two readers.
3. **Bounded before allocated.** No allocation's size comes from the peer without a cap checked
   first. Every count (headers, streams, settings, frames per second) and every length (a field,
   a header block, a body, a dynamic table) has a configured maximum and a hard ceiling the
   validator holds the configuration under (`CONFIG.md` §4). Memory per connection comes from
   that connection's arena, capped.
4. **Reject, never repair.** An input that two reasonable readers could read differently is
   refused, with a status and a reason code that the access log records. ferrgate never "fixes"
   a request and forwards the fix: what reaches an upstream is ferrgate's own serialisation of
   the parsed request (§2.6), never the client's bytes.
5. **One canonical form inside.** After parsing, a request is a value: method, scheme,
   authority, path (decoded and checked, §2.4), query (raw, checked), headers (names lower-case,
   values checked), body (framed by ferrgate). Routing, filters, logging and the upstream
   request all read that value.
6. **Time bounds per phase**, from the first byte of the phase, not from the last byte received:
   a slow sender cannot extend a phase by trickling (§7).
7. **No `unsafe`** in any parser crate (`#![forbid(unsafe_code)]`), and no panic reachable from
   input (`clippy::indexing_slicing`, `arithmetic_side_effects` and `unwrap_used` denied in those
   crates, as the item's crates are held).

## 2. HTTP/1.1 (RFC 9110, RFC 9112)

### 2.1 The request head

* **Request line**: `method SP request-target SP HTTP-version CRLF`, single spaces only.
  `method` is a token (RFC 9110 §5.6.2) of at most 32 bytes; the methods a route allows are
  configured (default `GET`, `HEAD`, `POST`, `PUT`, `PATCH`, `DELETE`, `OPTIONS`). `TRACE` is
  refused (501) everywhere, and `CONNECT` everywhere (501), as the extended `CONNECT` of §5-§6
  exists only on HTTP/2 and HTTP/3.
* **Version**: `HTTP/1.1` and `HTTP/1.0` (the latter configurable per listener, on by default,
  D-19); anything else is 505. HTTP/0.9 is never recognised.
* **Request target** (RFC 9112 §3.2): origin-form; absolute-form accepted only when its authority
  equals the `Host` field and its scheme is the listener's; asterisk-form only with `OPTIONS`;
  authority-form refused (no `CONNECT`). Rootless targets (`http:example.com/x`) are refused.
  At most `limits.request_target` bytes (default 8 KiB; 414 beyond).
* **Line endings**: CRLF only. A bare LF or a bare CR anywhere in the head is 400. RFC 9112 §2.2
  lets a recipient accept a bare LF; ferrgate does not, because an upstream that reads it
  differently is a desync.
* **Field lines** (RFC 9110 §5, RFC 9112 §5):
  * a field name is a token; anything else (a space or tab before the colon included) is 400;
  * no obsolete line folding (a line starting with SP or HTAB is 400, RFC 9112 §5.2 allows
    either 400 or replacing it, ferrgate takes 400);
  * a value is VCHAR, SP, HTAB and obs-text; CR, LF and NUL anywhere are 400; leading and
    trailing whitespace is removed as RFC 9110 §5.5 says;
  * names with `_` or `.` are refused by default (`headers.alias_names = "reject"`): an upstream
    framework that maps `X_Auth_User` and `X-Auth-User` to one variable is the aliasing Traefik's
    documentation warns of for `aliasHeadersStrategy`; nginx drops such names by default
    (`underscores_in_headers off`, `ignore_invalid_headers on`). `"drop"` is the other choice;
  * at most `limits.header_count` fields (100), `limits.header_field` bytes each (8 KiB) and
    `limits.header_section` bytes in all (32 KiB); 431 beyond.
* **`Host`**: exactly one in HTTP/1.1 (RFC 9112 §3.2: none or two is 400); its value an
  authority with no userinfo; for HTTP/1.0 without `Host`, the listener's default host if one is
  configured, else 400. The value is lower-cased, a trailing dot removed, an IDN accepted only in
  A-label form, the port checked against the listener's.

### 2.2 Framing the body: the smuggling rules

RFC 9112 §6 decides a message's length. ferrgate takes the strict branch at every point:

| Case | RFC 9112 | ferrgate |
|---|---|---|
| `Transfer-Encoding` and `Content-Length` both present | §6.3 (3): TE wins, and the recipient ought to treat it as an error | **400**, connection closed |
| `Content-Length` twice, or a list (`5, 5`) | §6.3 (5): a list of identical values may be accepted | **400** |
| `Content-Length` not all digits, a sign, more than 18 digits | invalid | **400** |
| `Transfer-Encoding` other than exactly `chunked` (one coding, the final one) | §6.1: other codings exist | **501** for an unknown coding, **400** for a list, for `chunked` twice or not last, for case or whitespace variants that are not the token |
| `Transfer-Encoding` in an HTTP/1.0 request | §6.1: treat as faulty | **400** |
| Chunk size | hex | at most 16 hex digits and at most `limits.body` in total; `0x`, signs, spaces before the CRLF refused |
| Chunk extensions | allowed | at most 128 bytes per chunk, parsed by the grammar (`;name=value`, token or quoted string) and dropped; a bare LF or a CR in them refused |
| Trailers | allowed | at most 16 fields, 4 KiB; dropped unless the route forwards trailers (gRPC) and then only names on the route's list; never merged into the head |
| `Expect: 100-continue` | §10.1.1 | answered `100` only once the route, the auth and the length are accepted; any other expectation is 417 |

A request whose body the route will not take (a `GET` with a body to a static route, a body over
the route's cap) is refused with the connection closed, never by reading the body and dropping
it: a body left unread is the start of a smuggled request on a kept-alive connection.

### 2.3 Connections

* **Keep-alive**: at most `limits.keepalive_requests` (1,000, nginx's default) requests and
  `timeouts.keepalive_idle` (60 s) between them.
  The standalone BIOS appliance uses a 15 s idle deadline. Its optional
  `extended-http1` Cargo feature raises the HTTPS HTTP/1.1 connection limit
  from 1,000 to 10,000 for persistent clients. This keeps connections occupied
  longer and amortizes the signing cost. The signing budget, plaintext HTTP
  limit and QUIC limits stay unchanged.
* **Pipelining**: requests are read one at a time and answered in order; at most
  `limits.pipeline` (8) parsed requests wait, after which ferrgate stops reading until it has
  answered. A request after a `Connection: close`, or after an error, is never read.
* **`Connection`** header: its listed names and the hop-by-hop names (`Connection`,
  `Keep-Alive`, `Proxy-Connection`, `TE` except `trailers`, `Transfer-Encoding`, `Upgrade` except
  for a WebSocket handshake, `Proxy-Authenticate`, `Proxy-Authorization`) are removed before
  routing. A `Connection` header that lists a field ferrgate itself sets for the upstream
  (`Forwarded`, `X-Forwarded-*`, the auth headers it adds) is 400: that is the trick of making a
  proxy drop the header a backend trusts.
* **`Upgrade`**: only `websocket` (§5), and only on a route that allows it. `h2c` upgrade is
  refused (D-19), and `Upgrade` and `HTTP2-Settings` are never forwarded.

### 2.4 The path

The request target's path is decoded exactly once, into segments, with these refusals (400):

* a percent-encoding that is not `%` and two hex digits;
* an encoded `/` (`%2F`), `\` (`%5C`), NUL (`%00`), `;` (`%3B`) in a segment, `%` itself
  (`%25`), `?` and `#`, by default; a route may allow `%2F` only when it is proxied and its
  upstream is declared RFC 3986-strict. Traefik's documentation makes these per-entrypoint
  options (`encodedCharacters.*`) and turned them off by default in v3.6.4, back on in v3.6.7;
  ferrgate's defaults are the strict ones and cannot be weakened on a static route;
* a raw `\`, a control byte, or a byte above 0x7E not percent-encoded;
* the segments `.` and `..`, in raw or decoded form, anywhere: ferrgate refuses them rather than
  resolving them (RFC 3986 §5.2.4 resolves them; Traefik's `sanitizePath` resolves them, and
  `/foo/..;bar/baz` showed what a second reading of `;` does). A client that sends them is not a
  browser following a link;
* an empty segment (`//`) by default, or merged when `paths.merge_slashes = true` (nginx's
  default is to merge; merging is a second reading of the path, so ferrgate's default refuses);
* a segment beginning with `.` on a static route unless the route allows dot-files (default
  refused except `/.well-known/`);
* more than `limits.path_segments` (64) segments.

Unreserved characters that were percent-encoded (`%41`) are decoded; the canonical path is
then re-encoded the one way ferrgate encodes, and that is what routing compares and what an
upstream receives. The query string is left raw but checked for control bytes and its length,
and parsed into keys only where a rule asks for a key.

### 2.5 Responses from upstreams

An upstream's response (T3) is parsed with the same rules and limits (its own configured
caps), plus: a status line with a three-digit code and a version ferrgate sent; no `1xx` but
`100` and `103` (and `101` for a WebSocket handshake ferrgate asked for); a body framed by
`Content-Length`, `chunked` or close, decided by RFC 9112 §6.3 with the same refusals; a response
to `HEAD` or with `204`/`304` carries no body, and bytes after it close the upstream connection.
A malformed response is 502 to the client and the upstream connection is closed, never reused.

### 2.6 What goes upstream

ferrgate writes every upstream request itself, from the canonical request: method, path and
query, `Host` (the client's or the service's, configured), the end-to-end headers that survived
the filter, ferrgate's own `Forwarded`/`X-Forwarded-*` (`ROUTING.md` §5.2), and a body framed by
ferrgate: `Content-Length` when it knows the length, `chunked` when it streams. Upstream
connections are never shared between clients' requests in flight, and an upstream connection
that saw any framing error is closed.

## 3. HTTP/2 (RFC 9113, RFC 7541)

### 3.1 Settings ferrgate sends

| Setting | Value (default) | Why |
|---|---|---|
| `SETTINGS_HEADER_TABLE_SIZE` | 4,096 | RFC 7541's default; the decoder's table is bounded by it |
| `SETTINGS_ENABLE_PUSH` | 0 | no push (THREAT-MODEL §2) |
| `SETTINGS_MAX_CONCURRENT_STREAMS` | 100 | nginx uses 128, Traefik 250 (their documentation) |
| `SETTINGS_INITIAL_WINDOW_SIZE` | 64 KiB | memory per stream is bounded by it |
| `SETTINGS_MAX_FRAME_SIZE` | 16,384 | the minimum; larger frames are refused |
| `SETTINGS_MAX_HEADER_LIST_SIZE` | 32 KiB | equals HTTP/1.1's section limit |
| `SETTINGS_ENABLE_CONNECT_PROTOCOL` | 1 on routes with WebSocket or WebTransport | RFC 8441 |

The connection's window is raised to `limits.h2.connection_window` (1 MiB) and not beyond.

### 3.2 HPACK

* Integers: at most 5 continuation bytes and a value that fits 32 bits; more is
  `COMPRESSION_ERROR`.
* Huffman: decoded by a table; padding longer than 7 bits, padding that is not the EOS prefix,
  and an EOS symbol in the data are errors (RFC 7541 §5.2).
* The dynamic table is bounded by our setting; a size update above it is an error; an update
  after the first field of a block is an error.
* **The header list size is counted while decoding** (each field's name, value and 32 bytes,
  RFC 7541 §4.1), and decoding stops with `ENHANCE_YOUR_CALM`-class handling at the limit, before
  the rest is decoded or stored. A literal's length is checked against what is left before it is
  copied.
* Fields that are never indexed (`Authorization`, `Cookie` values longer than 20 bytes and
  `Set-Cookie` going out) are sent with the never-indexed representation (RFC 7541 §7.1.3), so a
  compression oracle in the table (CRIME's HTTP/2 form) cannot reach them.
* A header list past the limit ends the **connection**, not only its stream: decoding stopped part
  way, so the decoder's dynamic table no longer matches the peer's, and every later block would be
  read against the wrong table (`lib/hpack`, 2026-12-12). RFC 9113 §10.5.1 allows a 431 and going
  on only to a decoder that finished the block. `Cookie` values of 20 bytes or fewer go out
  without indexing too (short values are the guessable ones, RFC 7541 §7.1.3), and a field that
  arrived never-indexed is sent on that way (§6.2.3).

### 3.3 Frames and streams

* Every frame's length is checked against `MAX_FRAME_SIZE` before the frame is buffered.
* **Header blocks**: `HEADERS` and its `CONTINUATION`s are one unit: no other frame between
  them (a protocol error), at most `limits.h2.continuation_frames` (8) `CONTINUATION` frames
  and the header-list limit counted as the bytes arrive, not at the end. That is the
  CONTINUATION flood of 2024 (h2's RUSTSEC-2024-0332 among others): a server that buffers
  until `END_HEADERS` can be made to hold unbounded bytes.
  Past either bound the connection ends with `ENHANCE_YOUR_CALM`, not `COMPRESSION_ERROR`: the
  block was refused for its size, not for a decoding fault. The first frame after the preface
  must be a `SETTINGS` that is not an ACK (§3.4), padding must be zero, and a padded frame too
  short for its pad length is a connection error.
* **Pseudo-headers** (RFC 9113 §8.3): exactly `:method`, `:scheme`, `:path` (non-empty, except
  `OPTIONS *`), `:authority` or `Host` (both must agree), each once, all before any regular field;
  `:protocol` only with extended `CONNECT`. Field names with upper case, connection-specific
  fields (`Connection`, `Keep-Alive`, `Proxy-Connection`, `Transfer-Encoding`, `Upgrade`), `TE`
  other than `trailers`, and values with CR, LF, NUL or leading/trailing whitespace make the
  request malformed (RFC 9113 §8.2.1-§8.2.2): `RST_STREAM(PROTOCOL_ERROR)`.
* `Content-Length` and the sum of `DATA` lengths must agree (RFC 9113 §8.1.1).
* Stream ids rise and are odd from the client; a `PRIORITY` frame is read and ignored
  (RFC 9113 §5.3.2 deprecates the scheme) but counted; `PRIORITY_UPDATE` (RFC 9218) is honoured
  in a later phase.

### 3.4 Floods, each with a budget

Each of these is a counter per connection over a sliding window, with a configured budget; past
it, `GOAWAY(ENHANCE_YOUR_CALM)` and the connection closes after its in-flight streams finish or
`timeouts.h2_goaway` passes. The defaults are ferrgate's own choices, to be tuned by
`VERIFICATION.md` §6.

| Attack (named from memory: the 2019 advisories CVE-2019-9511 to -9518, 2023's Rapid Reset CVE-2023-44487, 2024's CONTINUATION flood, 2025's "MadeYouReset") | Budget |
|---|---|
| **Rapid Reset**: streams opened and reset by the client | streams reset by the client before their response began: at most 100 per 10 s, and never more than the concurrent limit in flight counted as open until ferrgate has stopped its work on them |
| **MadeYouReset**: the client provokes ferrgate into resetting streams (bad frames on open streams) | resets ferrgate sends for the client's errors count in the same budget |
| `PING` flood | 10 a second; replies are queued at most 16 deep |
| `SETTINGS` flood | 10 a second, and an `ACK` owed for at most 4 |
| Empty `DATA` / `HEADERS` / `CONTINUATION` frames (h2 RUSTSEC-2026-0258) | 100 zero-length frames per 10 s |
| `WINDOW_UPDATE` and `PRIORITY` floods | 1,000 per 10 s each |
| Frames of unknown types, skipped (RFC 9113 §5.5) | 1,000 per 10 s (`lib/http2`'s addition, 2026-12-12) |
| Window held at zero (data dribble, slow read) | a stream whose window stays closed past `timeouts.h2_stall` (30 s) is reset; a connection whose window does past it is closed |
| Requests per connection | `limits.keepalive_requests` streams, then `GOAWAY` |

Work on a stream stops when it is reset: an upstream request in flight is cancelled, a file read
abandoned, so a reset stream costs ferrgate no more than its first frame did.

### 3.5 Flow control and memory

Receive windows bound what ferrgate buffers per stream and per connection; ferrgate raises a
window only as its consumer (the upstream, `fg-files`, a WebTransport session) takes the data,
so a slow upstream slows the client instead of filling memory. On the sending side ferrgate
reads from upstreams no faster than the client's window lets it write.

## 4. QUIC and HTTP/3 (RFC 9000, 9001, 9002, 9114, 9204, 9221, 9297)

### 4.1 QUIC transport

* **Version 1** (RFC 9000) only at first; version negotiation answers with that list. QUIC v2
  (RFC 9369) later, D-20.
* **TLS 1.3 inside QUIC** by RFC 9001, with the same profile as TCP (`TLS.md` §2), ALPN `h3`
  only.
* **Address validation** (RFC 9000 §8.1): a Retry with a token (an AEAD seal of the client's
  address, the original connection id and a time, by `fg-quic`'s per-start key) **before any
  state is kept** whenever the half-open count is over `limits.quic.unvalidated` (default: always,
  `quic.retry = "always"`; nginx's `quic_retry` defaults to off, its documentation says, and its
  advisories list an address-spoofing CVE of 2026). The anti-amplification limit (three times the
  bytes received) holds until validation.
* **Initial datagrams** shorter than 1,200 bytes are dropped (RFC 9000 §14.1).
* **Connection ids**: 16 bytes, routed by `fg-net` (`PROCESSES.md` §5.3); `active_connection_id_limit`
  2 (nginx's documented default); retired ids honoured.
* **Migration**: `disable_active_migration` is sent (RFC 9000 §18.2), so a client may not move a
  connection to a new path; a NAT rebinding on the same connection is still handled by path
  validation. Less state, fewer amplification paths; D-20 if mobile clients matter more.
* **0-RTT**: never accepted (no session tickets, `TLS.md` §6).
* **Stateless reset** (RFC 9000 §10.3): tokens HMAC'd from a per-start key; sent at most once per
  received datagram, smaller than it.
* **Streams and flow control**: `initial_max_streams_bidi` 100, `_uni` 3 (the three HTTP/3 control
  and QPACK streams) plus WebTransport's when a session is open; `initial_max_data` 1 MiB,
  `initial_max_stream_data_*` 64 KiB. Stream frames past the advertised offsets are
  `FLOW_CONTROL_ERROR`; out-of-order data is held per stream within its window only, in an
  interval set with a cap on the number of gaps (16): a sender that fragments into a million
  one-byte holes is closed.
* **Loss and congestion**: RFC 9002's recovery and NewReno, with pacing; CUBIC (RFC 9438) later.
  ACK frequency bounded; `ACK` ranges per frame at most 64.
* **Frames**: every frame type's fields varint-checked; unknown frame types are a connection error
  (RFC 9000 §12.4); `CRYPTO` data per level bounded by 16 KiB before the handshake completes
  (rustls's RUSTSEC-2026-0285, handshake messages accepted across encryption levels, is the class
  of bug this bound and the per-level check guard).
* **Idle timeout** 30 s; the handshake must finish within `timeouts.handshake` (10 s).

The QUIC transport is ferrgate's own crate (D-3, `DEPENDENCIES.md` §3): no vetted QUIC crate is
both sans-IO and `no_std`, and `quinn-proto`, the sans-IO candidate, has had eleven RustSec
advisories, nine of them in 2026.

### 4.2 HTTP/3 and QPACK

* Each peer opens one control stream and may open up to one QPACK encoder and one decoder
  stream. A duplicate is `H3_STREAM_CREATION_ERROR`. Closing one of these critical streams is
  `H3_CLOSED_CRITICAL_STREAM`. With zero capacity, `lib/qpack` refuses all peer encoder
  instructions and accepts only stream cancellations from the peer's decoder
  ([RFC 9204](https://www.rfc-editor.org/rfc/rfc9204.html) §§2.2.2.2, 3.2.3, 4.2).
* One `lib/qpack` decoder consumes each HEADERS payload. It checks the uncompressed size
  including 32 bytes per field and releases fields in order only at a valid end. The encoder
  preserves the never-indexed flag and sets it on credentials and cookies.
* **SETTINGS**: `SETTINGS_QPACK_MAX_TABLE_CAPACITY` **0** and `SETTINGS_QPACK_BLOCKED_STREAMS`
  **0** at first: the peer's encoder may then use only the static table and literals, which
  removes the decoder's dynamic table, its blocked streams and every state that comes with them.
  It costs header compression on HTTP/3 requests. A later phase may raise both with caps (D-24).
  `SETTINGS_MAX_FIELD_SECTION_SIZE` 32 KiB; `SETTINGS_ENABLE_CONNECT_PROTOCOL` 1 (RFC 9220) and
  `SETTINGS_H3_DATAGRAM` 1 (RFC 9297) where a route needs them.
* The same request rules as HTTP/2 (pseudo-headers, forbidden fields, lengths), RFC 9114 §4.3.
* `lib/http3` handles `DATA`, `HEADERS`, `SETTINGS` and `GOAWAY`. It validates a client's
  non-decreasing `MAX_PUSH_ID` without issuing pushes. Every `CANCEL_PUSH` therefore refers to
  an unpromised ID and fails with `H3_ID_ERROR`. Unknown frame payloads share a 64 KiB budget per
  stream. Reserved HTTP/2 frames are forbidden (RFC 9114 §7.2.8). Settings are bounded at 64
  pairs and 1 KiB, and at most 16 informational responses precede the final response.
* The flood budgets of §3.4 apply in their HTTP/3 forms: streams opened and cancelled
  (`STOP_SENDING`, `RESET_STREAM`) count as Rapid Reset does.
* `Alt-Svc` (RFC 7838) is added to HTTP/1.1 and HTTP/2 responses for routes with an HTTP/3
  listener, `h3=":443"; ma=86400` by default.

## 5. WebSockets (RFC 6455, RFC 8441, RFC 9220)

### 5.1 Handshake

* HTTP/1.1: `GET`, `Upgrade: websocket`, `Connection` listing `upgrade`, `Sec-WebSocket-Version:
  13` (else 426 with the version), `Sec-WebSocket-Key` the base64 of exactly 16 bytes.
* HTTP/2 (RFC 8441) and HTTP/3 (RFC 9220): extended `CONNECT` with `:protocol = websocket`.
* **`Origin`** must be on the route's allow-list (`websocket.origins`); a route with no list refuses
  every cross-origin handshake. A WebSocket carries the user's cookies and is not covered by CORS,
  so this check is the defence against cross-site WebSocket hijacking.
* `Sec-WebSocket-Protocol` filtered to the route's list; `Sec-WebSocket-Extensions`:
  `permessage-deflate` (RFC 7692) only where the route enables it, off by default, for the
  BREACH reason of `ROUTING.md` §9.

### 5.2 Frames

ferrgate parses frames in both directions rather than tunnelling bytes, which is what lets a
WebSocket over HTTP/2 or HTTP/3 from a browser reach an HTTP/1.1 upstream, and what lets the
limits below hold:

* client frames masked, upstream frames unmasked (RFC 6455 §5.1), else close 1002;
* RSV bits zero unless an extension was negotiated; unknown opcodes close 1002;
* control frames at most 125 bytes, never fragmented;
* a 64-bit length with its top bit set, or a non-minimal length encoding, closes 1002;
* `websocket.max_frame` (1 MiB) and `websocket.max_message` (4 MiB) after reassembly; text frames
  UTF-8-validated across fragments (close 1007) unless the route turns it off;
* `PING` at most 10 a second from either side; idle `timeouts.websocket_idle` (300 s);
* the close handshake bounded by 5 s, then the connection is closed.

## 6. WebTransport

WebTransport is defined by IETF drafts, not yet RFCs as far as this design knows (from memory:
`draft-ietf-webtrans-http3` and `draft-ietf-webtrans-http2`, with the W3C API on top; the version a
browser speaks is negotiated by a setting and a header). **Which draft version ferrgate
implements, and when it follows a newer one, is the customer's decision D-12**, since a
browser's support moves with the drafts. The design below is version-independent in shape.

### 6.1 Over HTTP/3

* A session is an extended `CONNECT` with `:protocol = webtransport` on a route that allows it,
  `Origin` checked as for WebSockets; the session id is the request stream's id.
* Within the session: bidirectional and unidirectional streams tagged with the session id
  (their signal values per the draft), and datagrams through HTTP Datagrams (RFC 9297) on the
  session's quarter stream id, which needs `max_datagram_frame_size` (RFC 9221).
* **Limits per session**: streams of each kind (`webtransport.max_streams`, 100), bytes per
  stream and per session (the draft's flow-control capsules where the negotiated version has them,
  ferrgate's own window otherwise), datagrams per second and their size (at most the path's
  datagram size; queued at most 64 deep, dropped beyond, counted).
* **Limits per connection**: sessions (`webtransport.max_sessions`, 4).
* Closing the session's `CONNECT` stream ends every stream of the session.

### 6.2 Over HTTP/2

Per `draft-ietf-webtrans-http2` (from memory), streams and datagrams travel as capsules (RFC 9297
§3) on the extended `CONNECT` stream. Same limits. This is how a client behind a network that
blocks UDP reaches a WebTransport route, and how ferrgate reaches an upstream over TCP.

### 6.3 What ferrgate does with a session

A route maps a WebTransport path to one of:

| `upstream.kind` | What |
|---|---|
| `wt-h2` | ferrgate opens WebTransport over HTTP/2 to the upstream and maps streams and datagrams one to one; datagrams become capsules (reliable upstream, stated) |
| `wt-h3` | WebTransport over HTTP/3 to the upstream; needs `fg-proxy` to speak QUIC as a client (a later phase) |
| `websocket` | a bridge: each WebTransport bidirectional stream becomes a WebSocket connection to the upstream; for applications moving from WebSockets |
| `native` | a Ferrix-native service on a channel (`ROUTING.md` §6), each stream a ring: the way a native program serves WebTransport without a socket |

## 7. Timeouts

Per phase, configured per listener and route, with defaults:

| Phase | Default | Measured from |
|---|---|---|
| TLS or QUIC handshake | 10 s | the first byte |
| Request head (HTTP/1.1) / first `HEADERS` (HTTP/2, HTTP/3) | 10 s | the connection's or stream's start |
| Minimum request-body rate | 1 KiB/s over a 10 s window, after 10 s grace | the end of the head |
| Request body, whole | 60 s (route) | the end of the head |
| Keep-alive idle | 60 s | the last response's end |
| Upstream connect | 5 s | the attempt |
| Upstream first byte | 30 s (route) | the request's end |
| Upstream idle while streaming | 60 s (route) | the last byte |
| Response write stall (client not reading) | 30 s | the last byte the client took |
| Connection lifetime | 24 h, then graceful close | the connection's start |
| WebSocket and WebTransport idle | 300 s | the last frame |

A timeout answers 408 when a request head was never completed, 504 for an upstream, and a plain
close otherwise; each is counted by its phase in the metrics.
