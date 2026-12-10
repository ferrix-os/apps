# ferrgate: the security features, where each is enforced, and the survey

Part of the ferrgate design ([DESIGN.md](DESIGN.md)). Design only. §7's survey was
made from nginx's and Traefik's **public documentation only** (nginx.org/en/docs module pages,
nginx's security advisories page, doc.traefik.io v3.8's reference, migration and security pages),
read on 2026-12-10 through a summarising fetch, so wording there is paraphrased. No source code of
either project was read, and none of their code shaped this design.

"Phase" refers to `PHASES.md`. "Where" names the process that enforces a feature; a feature
enforced in two places says both, the first being the one that must hold.

## 1. Limits and denial of service

| Feature | Where | Default | Phase |
|---|---|---|---|
| Connections per listener, global | `fg-net` | 4,000 (HTTPS) | P1 |
| Connections per client address (IPv6 by `/64`) | `fg-net` | 64 | P1 |
| Half-open TCP bound, SYN cookies past it (RFC 4987) | `fg-net` | 1,024 | P1 |
| Handshake timeout | `fg-tls`, `fg-quic` | 10 s | P2 |
| Request-head timeout from the first byte (slowloris) | `fg-http` | 10 s | P1 |
| Minimum body rate (slow POST) | `fg-http` | 1 KiB/s over 10 s | P1 |
| Response write stall (slow read) | `fg-http`, `fg-net` | 30 s | P1 |
| Keep-alive idle, requests per connection, connection lifetime | `fg-http` | 60 s, 1,000, 24 h | P1 |
| Request line, field, section, count, path segments caps | `fg-http` | 8 KiB, 8 KiB, 32 KiB, 100, 64 | P1 |
| Body cap per route | `fg-http` (and `fg-proxy` for buffered bodies) | 1 MiB | P1 |
| Pipeline depth | `fg-http` | 8 | P1 |
| HTTP/2 streams, windows, frame size, header list, CONTINUATION count | `fg-http` | `PROTOCOLS.md` §3.1, §3.3 | P4 |
| HTTP/2 flood budgets: Rapid Reset, MadeYouReset, PING, SETTINGS, empty frames, WINDOW_UPDATE, PRIORITY, zero-window stalls | `fg-http` | `PROTOCOLS.md` §3.4 | P4 |
| QUIC: Retry address validation, anti-amplification, Initial size, gaps per stream, CRYPTO bound per level, migration off | `fg-quic`, `fg-net` | `PROTOCOLS.md` §4.1 | P9 |
| HTTP/3 and QPACK: dynamic table 0, blocked streams 0, stream budgets | `fg-quic`, `fg-http` | `PROTOCOLS.md` §4.2 | P9 |
| WebSocket frame, message, ping rate, idle | `fg-http` | 1 MiB, 4 MiB, 10/s, 300 s | P8 |
| WebTransport sessions, streams, datagram rate and queue | `fg-http`, `fg-quic` | `PROTOCOLS.md` §6.1 | P10 |
| Request rate per key (token bucket) | `fg-http` | per route | P6 |
| Requests in flight per key | `fg-http` | per route | P6 |
| Upstream connections, in-flight, queue depth and time | `fg-proxy` | 1 s, 100 | P3 |
| Retry budget | `fg-proxy` | 20 % per 10 s | P3 |
| Memory budgets per process from the configuration, refused at validation if they do not fit | `fg-config`, `fg-super`, the kernel (K12/K16) | `PROCESSES.md` §6.1 | P1 |
| Per-connection arena with a hard cap; fallible allocation everywhere | every process | — | P1 |
| Range requests: one range | `fg-files` | 1 | P1 |
| Decompression output cap; no request-body decompression | `fg-http` | 64×, route cap | P7 |
| Log-record rate limits and sampling | every process, then `lode` | `LOGS-AND-LODE.md` §4 | P1 |
| Work budget per event-loop turn per connection | every event loop | — | P1 |

## 2. Secure headers by default

Added to every response on a TLS listener unless a route overrides (by the `headers`
middleware's defaults, which apply without being named):

| Header | Default value | Note |
|---|---|---|
| `Strict-Transport-Security` | `max-age=31536000; includeSubDomains` | only on TLS responses; `preload` only when configured |
| `X-Content-Type-Options` | `nosniff` | on every response, TLS or not |
| `Content-Security-Policy` | `default-src 'self'; frame-ancestors 'none'; base-uri 'none'; object-src 'none'` | on HTML responses from static routes; on proxied routes only when configured (an application's CSP is its own) |
| `X-Frame-Options` | `DENY` | for old browsers; `frame-ancestors` is the real one |
| `Referrer-Policy` | `strict-origin-when-cross-origin` | |
| `Permissions-Policy` | `camera=(), microphone=(), geolocation=()` | on static routes |
| `Cross-Origin-Opener-Policy` | `same-origin` | on static routes |
| `Cross-Origin-Resource-Policy` | `same-site` | on static routes |
| `Server` | absent | no version anywhere (nginx's `server_tokens` defaults to on, its documentation says) |
| `X-XSS-Protection` | not sent | browsers have removed the filter it controlled, and `1; mode=block` caused leaks of its own *(from memory)*; Traefik's `browserXssFilter` sets it |
| `Public-Key-Pins` | never | deprecated, dangerous (Traefik still documents `publicKey`) |

Upstream `Server`, `X-Powered-By` and internal headers (`X-Accel-*`-like names, configurable) are
removed (`ROUTING.md` §5.5). Cookie flags (`Secure`, `HttpOnly`, `SameSite`) may be added to
upstream cookies by `cookie_flags`. Unlike nginx's `add_header` (inherited only when a level has
none of its own, and by default only on some statuses, its documentation says), ferrgate's
headers are computed per route from a merged, validated set and apply to every status, so a
header never silently disappears on an error page.

## 3. Strict request filtering

### 3.1 By construction (no configuration can turn these off)

Each is a refusal with a reason code, in `fg-http` (and in `fg-proxy` for responses):

* every rule of `PROTOCOLS.md` §2.1-§2.3 (bare LF, obs-fold, space before colon, CR/LF/NUL in
  values, duplicate or missing `Host`, CL+TE, duplicate CL, unknown or listed TE, TE on 1.0, bad
  chunk syntax, oversized extensions, rootless targets, authority-form, `TRACE`, `CONNECT`, `h2c`);
* HTTP/2 and HTTP/3 malformed requests (`PROTOCOLS.md` §3.3, §4.2);
* the path rules of `PROTOCOLS.md` §2.4 (dot segments, encoded separators and NUL, control
  bytes, raw backslash);
* hop-by-hop and `Connection`-listed stripping, and refusal of `Connection` naming ferrgate's
  own headers;
* forwarded-header stripping from untrusted peers (`ROUTING.md` §5.2);
* re-serialisation of every upstream request (`PROTOCOLS.md` §2.6);
* upstream response desync checks (`PROTOCOLS.md` §2.5).

### 3.2 By configuration, with strict defaults

* header names with `_` or `.`: reject (default), or drop;
* merging `//`: refuse (default), or merge;
* `%2F` in a proxied route to an RFC 3986-strict upstream: refused unless allowed;
* dot-files: refused except `/.well-known/`;
* methods per route;
* HTTP/1.0: on (D-19).

### 3.3 The rule-based filter

The `filter` middleware is a small, ordered list of rules, each a matcher (`ROUTING.md` §2.1's
vocabulary plus `contains` and `prefix` on header values, the path and the query, all on
canonical forms, all length-bounded, no regex) and an action (`deny` with a status, `allow` to stop
evaluation, `tag` to add a reason code for logging). It is evaluated in linear time in the number
of rules (at most 256 per filter). It is a place for an operator's site-specific blocks, not a
WAF: no signature sets ship, and nothing claims to stop injection attacks in applications.

## 4. Authentication and access control

| Feature | Where | Notes | Phase |
|---|---|---|---|
| IP allow and deny lists | `fg-net` (listener-level), `fg-http` (route-level) | on the trusted client address | P6 |
| Basic auth (RFC 7617) | `fg-auth` verifies; `fg-http` asks | Argon2id only (Ferrix's own `src/lib/crypto/argon2`, as `authd` uses); MD5/SHA-1/crypt/apr1/plain refused (nginx's documentation itself warns against plain and SHA); fixed delay on failure; verification rate per client limited in `fg-auth` | P6 |
| Bearer tokens (RFC 6750): static | `fg-auth` | stored as SHA-256 digests, compared in constant time | P6 |
| Bearer tokens: JWT (RFC 7519, RFC 7515) | `fg-auth` | ES256, EdDSA (and RS256/PS256 verification if configured); `alg: none`, HMAC algorithms and `jku`/`x5u` header fetching refused; `exp`, `nbf`, `iss`, `aud` checked; keys from files (a JWKS fetched over the network is a later option, D-34) | P6 |
| Forward-auth | `fg-http` → `fg-proxy` → auth service | header allow-lists both ways, no body by default, timeout (`ROUTING.md` §4) | P6 |
| Client certificates (mTLS) | `fg-tls` verifies; `fg-http` matches | per group CA, CRLs, depth, EKU (`TLS.md` §2.5); passed upstream as sanitized headers (`ROUTING.md` §5.3) | P6 |
| Signed, expiring URLs | `fg-auth` | HMAC-SHA-256 over method, path and expiry, with a MAC key `fg-auth` holds (verification needs the key, so it cannot stay in `fg-keys`'s sign-only interface); nginx's `secure_link` documents an MD5 of a string, which ferrgate does not copy | P6 |
| CORS | `fg-http` | exact origin lists | P6 |
| WebSocket / WebTransport `Origin` checks | `fg-http` | required lists | P8, P10 |
| CSRF | the application's | ferrgate offers `SameSite` cookie flags and `Origin` checks, nothing more | — |

## 5. TLS and keys

Listed in full in `TLS.md`: TLS 1.3 only; two suites; X25519MLKEM768 required by default; strict
SNI; no tickets, no 0-RTT, no certificate compression; ECDSA P-256 server keys, no RSA private
keys; keys in `fg-keys`, one purpose each, signing content built by the key holder; upstream TLS
always verified; ACME in its own process with signatures by `fg-keys`.

## 6. Isolation and privilege

| Feature | Where |
|---|---|
| Thirteen processes, each with only the handles its job needs | `PROCESSES.md` §4 |
| Private keys in a process started by the manager, not by ferrgate's supervisor | `PROCESSES.md` §2.1 |
| Isolation groups: a site's traffic in its own shards | `PROCESSES.md` §4.4 |
| Outbound connections as capabilities, per process, per destination | `fg-net` |
| Read-only content mounts, a wall at the root, no symbolic links | `btrfsd`, `fg-files` |
| Peer-hostile protocols between ferrgate's own processes, attested senders | `ferrgate-proto`, K6 |
| Faulted processes killed, restarted with back-off, quarantined after five | `fg-super` |
| Optional recycling of shards | `fg-super` |
| Sealed, measured images (K14), no executable memory but the image's | the kernel, the manager |
| `forbid(unsafe_code)` in every protocol and policy crate | build |

## 7. The survey: nginx's and Traefik's documented security features

"nginx" means open-source nginx unless "(Plus)" says the documentation marks it commercial.

### 7.1 Limits and denial of service

| Feature (documented by) | In ferrgate? | Phase | Why / how |
|---|---|---|---|
| Request rate limiting, leaky bucket with burst and delay (nginx `limit_req`); token bucket (Traefik `RateLimit`) | yes, token bucket with burst | P6 | `rate_limit`; delay mode not built (a delayed request holds memory; ferrgate answers 429 at once) |
| Dry-run mode for limits (nginx `limit_req_dry_run`, `limit_conn_dry_run`) | yes | P6 | `mode = "observe"`: counts and logs, refuses nothing; for tuning |
| Concurrent connection/request limits per key (nginx `limit_conn`; Traefik `InFlightReq`) | yes | P1 (connections), P6 (in-flight) | Traefik groups `InFlightReq` by host by default, its documentation says; ferrgate's default key is the client address |
| Distributed limits across instances (nginx Plus `sync`; Traefik Redis) | no | — | one ferrgate per machine; a shared store is a dependency and an availability coupling |
| Header, body and URI size limits (nginx `large_client_header_buffers`, `client_max_body_size`; Traefik `maxHeaderBytes`, `maxHeaderValueCount`, `Buffering`) | yes, smaller defaults | P1 | Traefik documents 1 MiB of headers and no body limit by default; ferrgate's are 32 KiB and 1 MiB |
| Phase timeouts: header, body, send, keep-alive, lingering (nginx); read, write, idle (Traefik) | yes, per phase from the phase's start | P1 | Traefik's `writeTimeout` defaults to none, its documentation says |
| Requests and lifetime per connection (nginx `keepalive_requests`, `keepalive_time`; Traefik `keepAliveMaxRequests`, `keepAliveMaxTime`) | yes | P1 | |
| Reset of timed-out connections (nginx `reset_timedout_connection`) | yes | P1 | a timed-out connection is closed with RST, freeing its state at once |
| Response bandwidth limits (nginx `limit_rate`) | no | — | a QoS feature, not security; possible later |
| HTTP/2 stream limits (both) | yes | P4 | |
| HTTP/2 Rapid Reset, CONTINUATION flood mitigations (nginx's blog, not its module pages; Traefik through Go's fixes per third-party advisories) | yes, explicit budgets | P4 | `PROTOCOLS.md` §3.4; documented as configuration, not left implicit |
| QUIC address validation, Retry (nginx `quic_retry`, off by default) | yes, on by default | P9 | nginx's advisories list a 2026 HTTP/3 address-spoofing CVE |
| QUIC active connection id limit (nginx) | yes | P9 | |
| Request buffering to disk (nginx temp files, Traefik `Buffering` over 1 MiB) | no disk | P3 | buffered bodies are in memory under a cap; no temp files to leak or fill a disk |
| `listen` options: `deferred`, `backlog`, `fastopen`, `reuseport` (nginx) | backlog yes; the others no | P1 | TCP Fast Open's replayed-SYN data is the risk nginx's documentation names; one stack, so no `reuseport` |
| CONNECT refused (Traefik v3.7) | yes | P1 | extended CONNECT only, per route |
| Negative weights refused (Traefik v3.7.12, a CPU loop) | yes | P3 | the validator |
| Circuit breaker (Traefik), passive health `max_fails`/`fail_timeout` (nginx) | yes | P3 | `ROUTING.md` §7.4 |
| Retry with idempotence rules (both) and limits (nginx `proxy_next_upstream_tries`) | yes, plus a retry budget | P3 | |
| Upstream connection limits and queue (nginx `max_conns`; `queue` Plus) | yes | P3 | |
| Slow start (nginx Plus) | yes | P3 | |

### 7.2 Access control and authentication

| Feature | In ferrgate? | Phase | Why / how |
|---|---|---|---|
| IP allow/deny, CIDR, first match (nginx `allow`/`deny`); `IPAllowList` with forwarded-header depth (Traefik) | yes | P6 | on the trusted client address, which `trusted_proxies` decides once per listener |
| `geo` mapping of addresses to values (nginx) | partly | P6 | CIDR sets usable in rules; no general variable map |
| `satisfy any` (nginx) | no | — | combining checks with "or" weakens them (the summary of nginx's page notes it); a route's checks are all required |
| `auth_delay` against timing probes (nginx) | yes | P6 | fixed delay on 401 |
| Basic auth (both) | yes, Argon2id only | P6 | MD5, SHA-1, crypt, apr1, bcrypt (Traefik's list) and plain are refused; Traefik's 1,024-byte password cap is kept (P6) |
| Digest auth (Traefik `DigestAuth`) | no | — | MD5-based in practice, needs the password's equivalent stored; basic over TLS with Argon2id is stronger |
| Forward-auth / auth subrequest (Traefik `ForwardAuth`; nginx `auth_request`) | yes | P6 | headers by allow-list, no body by default, a timeout (Traefik's documentation gives none) |
| JWT validation (nginx Plus `auth_jwt`) | yes | P6 | `iss`, `aud` checked by configuration, not only `exp`/`nbf` |
| Secure links, MD5 (nginx `secure_link`) | yes, as HMAC-SHA-256 | P6 | MD5 over a concatenation is not a MAC |
| Client certificate verification, depth, CRL, OCSP (nginx `ssl_verify_client`; Traefik `clientAuth`) | yes; CRLs, no OCSP | P6 | OCSP for client certificates is a network dependency in the handshake |
| Referer checks (nginx `valid_referers`) | no | — | nginx's own documentation says a Referer is trivial to forge; the `filter` can still match a header |
| Method restriction (nginx `limit_except`) | yes | P1 | |
| Internal-only locations (nginx `internal`) | not needed | — | no internal redirects or subrequests exist to reach them |
| API/dashboard secured, off by default (Traefik) | no API at all | — | |

### 7.3 TLS

| Feature | In ferrgate? | Phase | Why / how |
|---|---|---|---|
| Protocol and cipher selection (both; nginx's default allows TLS 1.2, Traefik's minimum is 1.2) | TLS 1.3 only, fixed suites | P2 | the customer's minimal surface; Traefik warns on anything other than TLS 1.3 with post-quantum, its documentation says |
| Post-quantum hybrid groups (Traefik through Go: X25519MLKEM768 first) | yes, required by default | P2 | D-4 |
| Session cache and tickets, ticket keys (nginx; Traefik `disableSessionTickets`) | no | — | `TLS.md` §2.4, D-6 |
| OCSP stapling (both, off by default) | not at first | later | `TLS.md` §2.4 |
| Early data / 0-RTT (nginx, off by default, its replay warning) | never | — | |
| Strict SNI / reject unknown names (Traefik `sniStrict`; nginx `ssl_reject_handshake`) | yes, by default | P2 | |
| ALPN list (Traefik) | yes | P2 | |
| ECH (nginx `ssl_ech_file`, needs OpenSSL 4.0) | not at first | later | rustls has no server side yet; D-25 |
| Certificate compression (nginx) | no | — | rustls RUSTSEC-2026-0348 |
| TLS key log (nginx, commercial) | never | — | |
| Client-chosen file names in certificate paths, a hazard (nginx's warning on `$ssl_server_name`) | not possible | — | certificates are bound by configuration, never by a client's string |
| Conflicting TLS options fall back to defaults (Traefik, unless `strictTLSOptions`) | never | P1 | a conflict is a validation error |
| Unreadable CA file ignored (Traefik before v3.8.1) | never | P1 | a missing file is a validation error |
| Passing the client certificate upstream (nginx variables; Traefik `PassTLSClientCert`) | yes, sanitized | P6 | incoming headers of those names always removed; Traefik's documentation does not say whether it strips them |
| ACME HTTP-01, TLS-ALPN-01 (Traefik), DNS-01 (Traefik) | HTTP-01, TLS-ALPN-01 | P5 | DNS-01 needs a DNS provider's API secret: D-30. Traefik defaults to RSA-4096 keys; ferrgate to P-256 |

### 7.4 Request filtering and normalisation

| Feature | In ferrgate? | Phase | Why / how |
|---|---|---|---|
| Merging slashes (nginx `merge_slashes on`, "for security considerations") | refuse by default, merge by option | P1 | refusing removes the second reading entirely |
| Path sanitisation of `.`, `..`, `//`, `;` (Traefik `sanitizePath`) | refuse, do not resolve | P1 | `PROTOCOLS.md` §2.4 |
| Encoded-character rejection (Traefik `encodedCharacters`, defaults flipped twice in v3.6) | yes, strict, not weakenable on static routes | P1 | |
| Invalid header names, underscores (nginx `ignore_invalid_headers`, `underscores_in_headers`); aliasing (Traefik `aliasHeadersStrategy`) | reject by default | P1 | |
| Rootless request targets (Traefik v3.7.13) | rejected | P1 | |
| Host handling, refusing requests without Host (nginx `server_name ""` with 444) | yes | P1 | missing Host on 1.1 is 400; unknown hosts get the listener's 404 |
| `Host(*)` matching requests with no Host (Traefik v3.7.7) | no | — | there is no match-all host |
| Strip-prefix re-normalisation check (Traefik v3.7.3) | yes | P1 | |
| Semicolons in queries (Traefik `encodeQuerySemicolons`) | the query is passed raw and checked | P3 | ferrgate does not split on `;` |
| `h2c` upgrade not forwarded (Traefik v3.7.13) | refused | P1 | |
| Symlink control (nginx `disable_symlinks`, off by default) | never followed by default | P1 | `ROUTING.md` §3.3 |
| Directory listings off (nginx `autoindex off`) | not built | — | D-31 |
| Default MIME type (nginx `text/plain`) | `application/octet-stream` and `nosniff` | P1 | |

### 7.5 Response headers

| Feature | In ferrgate? | Phase | Why / how |
|---|---|---|---|
| Secure-headers bundle: HSTS, frame, nosniff, CSP, referrer, permissions (Traefik `Headers`; nginx by hand) | yes, on by default | P2 | §2 |
| XSS filter header (Traefik `browserXssFilter`) | no | — | §2 |
| HPKP (Traefik `publicKey`) | no | — | deprecated |
| Hiding the server version (nginx `server_tokens`) | no `Server` header at all | P1 | |
| Hiding upstream headers (nginx `proxy_hide_header`) | yes | P3 | |
| Cookie flags on upstream cookies (nginx `proxy_cookie_flags`) | yes | P3 | |
| CORS (Traefik) | yes, exact lists, no regex, no `null` | P6 | Traefik's regex option matches any substring, its documentation says |
| Error pages without forwarding credentials (Traefik's `errorRequestHeaders`) | yes | P3 | ferrgate's own pages; no error service gets `Authorization` or `Cookie` |
| Compression BREACH warning (nginx's gzip page) | a policy, `static` by default on TLS | P7 | `ROUTING.md` §9.3 |

### 7.6 Proxying

| Feature | In ferrgate? | Phase | Why / how |
|---|---|---|---|
| Trusted forwarded headers, stripping untrusted ones (Traefik `forwardedHeaders.trustedIPs`); real IP with recursion (nginx `realip`) | yes | P3 | `Forwarded` stripped too, which Traefik passes through |
| PROXY protocol with trusted sources (both) | yes | P3 | |
| Upstream TLS verification (Traefik on by default; nginx off by default) | always on, cannot be turned off | P3 | |
| Upstream SNI, trust anchors, client certificates (both) | yes | P3 | |
| Upstream timeouts (both) | yes | P3 | |
| Silent fallback on invalid upstream TLS settings (Traefik unless `strictHTTPServersTransport`) | never | P1 | validation error |
| Hop-by-hop handling and `Connection`-listed headers (Traefik `forwardedHeaders.connection`) | yes, plus refusing `Connection` that names ferrgate's own headers | P1 | |
| Upstream egress allow-list (nginx Plus `proxy_allow_upstream`) | yes, always | P3 | `fg-net`'s capabilities |
| DNS resolver on a trusted network (nginx's advice) | configured resolvers only | P3 | |
| Response buffering, temp files (nginx) | memory only, capped | P3 | |

### 7.7 Logging and privacy

| Feature | In ferrgate? | Phase | Why / how |
|---|---|---|---|
| Escaped log formats (nginx `escape=default|json`) | structured fields; CR/LF/NUL never in a field | P1 | |
| Header modes keep/redact/drop, query parameter modes (Traefik access log) | allow-list for headers, `drop` for queries by default | P1 | Traefik keeps query strings by default, its documentation says |
| Conditional logging (nginx `if=`), filters (Traefik `filters`) | sampling and per-reason rate limits | P1 | |
| Secrets as references, not values, in configuration (Traefik v3.7.16) | yes, and refused inline | P1 | `CONFIG.md` §5.1 rule 9 |
| Header values as metric labels (Traefik `headerLabels`) | never | — | unbounded cardinality, client-chosen |
| Metrics endpoint exposure (Traefik documents none) | internal listener required by validation | P1 | |

### 7.8 Process and platform

| Feature | In ferrgate? | Phase | Why / how |
|---|---|---|---|
| Unprivileged workers (nginx `user`); chroot (not documented by nginx) | stronger: capability-scoped processes | P1 | no ambient authority to drop: each process starts with only its handles |
| Environment scrubbing (nginx `env`) | not applicable | — | native processes inherit nothing |
| Plug-in sandboxing (Traefik WASM, symlink rules) | no plug-ins | — | THREAT-MODEL §2 |
| Provider defaults (Traefik Docker `exposedByDefault`) | no providers | — | |
| Hot reload | atomic, two-phase, validated | P1 | `CONFIG.md` §6 |

### 7.9 Left out, in one list

Digest auth; `satisfy any`; Referer checks as a control; distributed rate limiting; response
bandwidth limits; TCP Fast Open and `reuseport`; temp files for bodies; session tickets and
caches; 0-RTT; TLS key logging; certificate compression; X-XSS-Protection; HPKP; directory
listings (not yet); DNS-01 (not yet); OCSP stapling and ECH (not yet); service-registry providers
and admin APIs (not in this design); scripting and plug-ins (never). Each is above with its reason.
