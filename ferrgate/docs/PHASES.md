# ferrgate: phases, estimates, and the customer's decisions

Part of the ferrgate design ([DESIGN.md](DESIGN.md)). Design only.

## 1. Order

Design first (this set, and Ferrix's generic `docs/microkernel/NATIVE-SERVICES.md`), then the
consultant's review of the platform items that touch the item, then the customer's approval, then
phases in order. No code before both. Each phase is one or more landings with their app tests,
controls and records, by the conventions. **The customer (2026-12-11): an MVP first, the rest
after** (§2). The MVP ends with its app tests PASSED on `--kernel-profile max` on x86-64 under KVM,
then on the N150; AArch64 (`max`'s claim architecture) is the first step after it.

**Points** are the tree's unit (K15 was estimated at 18, K13 at 10, K1 with K11 at 40). Every
figure here is a *guess* from the size of comparable work in the tree and in published
implementations, not a measurement; CONVENTIONS asks for estimate against spend per landing, and
each phase records both.

**Where each lands.** Everything of ferrgate's lands here, in `ferrgate/`: code, manifest, tests.
Ferrix's main repository knows no app: it provides generic native-service capabilities
(NATIVE-SERVICES.md §11, its MVP items and the rest) that any native app could use, and learns of ferrgate
only when a Ferrix commit pins an apps commit that contains it, as for every app. Each ferrgate
phase lands here first; Ferrix's pin bump then runs the app's tests by name until NS-10b's generic row exists, and
carries the rendered difference of the descriptions it changes (NATIVE-SERVICES §4.4).

## 2. Phases

### 2.1 The MVP

**What it is**: ferrgate as a native service under `max` on x86-64 (QEMU under KVM first, then the
N150), serving **static files and a simple reverse proxy over HTTP/1.1, with TLS 1.3** and an
operator-supplied certificate, with the isolation that matters most, the strict parsing and the hard
limits from the start (security is not a later phase), and secure headers by default.

| In the MVP | Not in the MVP (§2.2) |
|---|---|
| **Eight processes**: `fg-super`; `fg-keys` (its own unit); `fg-config` (runs once at start, then exits); `fg-net`; one `fg-tls`; one `fg-http`; `fg-files`; `fg-proxy` | `fg-quic`, `fg-cache`, `fg-auth`, `fg-acme`, `fg-metrics`; shards and isolation groups (one group, one shard of each) |
| HTTP/1.1 with every rule of PROTOCOLS.md §1, §2 and §7 (smuggling refusals, path rules, limits, phase timeouts, re-serialised upstream requests) | HTTP/2, HTTP/3, WebSockets, WebTransport |
| TLS 1.3 by rustls, the profile of TLS.md §2: ChaCha20-Poly1305 and AES-128-GCM, **X25519MLKEM768 required**, strict SNI, no tickets, no 0-RTT; **one provider** (A, libcrux, with RustCrypto's AES-GCM, TLS.md §3.2) behind the interface | provider B and the cross mode; mTLS; ECH |
| `fg-keys`: one ECDSA P-384 key, purpose `tls13-server` only, CertificateVerify built by `fg-keys`, rate-limited; generated and sealed via the TPM, with a CSR for issuance | ACME and JWS purposes |
| Routing by host, path prefix and method; the `headers` (secure headers by default, SECURITY.md §2), `redirect` and `strip_prefix` middlewares; ferrgate's own error pages | every other middleware: auth, a route's own rate limits (each client's requests and handshakes are limited for the whole site, CONFIG.md §4), filter, CORS, compression (a `.br` or `.gz` beside a file in the bundle is served), cache |
| Static files from a **sealed content bundle** (ROUTING.md §3.6), a handed data image whose digest the row carries (Ferrix's ledger 11576 M2): read-only by construction | `btrfsd` content mounts |
| A proxy to **one** cleartext HTTP/1.1 backend on a trusted internal network, with a keep-alive pool, timeouts, forwarded headers stripped and set (ROUTING.md §5.1-§5.2, §5.5-§5.6), outbound from a **declared fixed port range** | balancing, health checks, retries, circuit breaking, upstream TLS, PROXY protocol |
| Configuration validated whole at start (CONFIG.md §5), from the sealed data image with the bundle and the certificate chain (nothing secret in it: the key is in the store) | hot reload (a configuration change is a new image and a restart); last-good plans |
| Logs as structured lines through the kernel debug log, written by `fg-super` alone for every child, under Ferrix's per-service bound (NS-12, 11576 M1): a sampled access summary and every security event, nothing of LOGS-AND-LODE.md §3 | `lode` (NS-1), full access logs, metrics |
| The wall clock from the RTC: `Date` headers, log times, a warning when the supplied certificate nears its end; nothing validates another party's certificate, so nothing needs a corrected clock (Ferrix's NS-11 waits) | ACME, mTLS, upstream TLS (they need NS-11) |
| Restart: a faulted child is restarted with back-off and quarantined after five; a dead unit restarts the whole service (Ferrix's NS-4a) | kept link ends across one unit's restart |
| App tests `start`, `static`, `tls`, `proxy`, `limits`, `isolation` (first cases: `fg-http` and `fg-tls` test images trying what THREAT-MODEL §6 says they cannot), run by `cargo xtask test-app` (NS-10a), each with its controls as a patch on a branch of this repository run through the same command and cited by tag | the generic gate row, controls by `--app-patch`, conformance suites and browsers |

**Ferrix's platform items the MVP needs** (NATIVE-SERVICES.md §11.1, generic, none names an app):
NS-4a (service rows, 10), NS-5a (manifest subset, data images, generator, checker, 8), NS-6a (steered
ports and fixed ranges, the machine's address by DHCP as the customer decided, 17; its kernel half a
design of its own to the consultant first, 11576 M3, Ferrix's `NATIVE-SERVICES-NET.md`), NS-12 (the
debug log's per-service bound, 4), NS-13 (the key store grant, 10), NS-9a (apps rules, 4), NS-10a
(app tests, 5): **58 points**, with the consultant's conditions 11563 D1-D5, T1-T4,
B1-B4 (as far as NS-13 reaches) and 11576 M1-M3 owed before their code.

**ferrgate's MVP work**:

| # | What | Points (guesses) |
|---|---|---|
| MVP.1 | outside code: the workspace, `third_party/` (rustls, libcrux, RustCrypto's AES-GCM), its `deny.toml`, the `no_std` builds on x86-64's native target and provider A's vectors | 6 |
| MVP.2 | the skeleton: `fg-super` (build, supervise, restart, quarantine, the debug-log writer for its children), `fg-config` (`fgconf`'s TOML subset, the MVP schema, validation, budgets, the plan), `ferrgate-proto` and `fgring` | 20 |
| MVP.3 | `fg-net`: `ferrix-net` over the steered ring, listeners, the outbound pool in the fixed range, connection limits per listener and per address, SYN cookies | 10 |
| MVP.4 | `fg-http`: HTTP/1.1 (PROTOCOLS.md §2 whole), routing, secure headers, redirects, error pages | 15 |
| MVP.5 | `fg-files` over the sealed bundle, and the host's bundle builder | 6 |
| MVP.6 | TLS: `ferrgate-crypto`, provider A, the rustls glue, `fg-tls`, `fg-keys` | 22 |
| MVP.7 | `fg-proxy`: one cleartext backend, the canonical upstream request, strict responses | 10 |
| MVP.8 | the app tests and their controls; the manifest (`app.toml` from MANIFEST.md's MVP subset) | 8 |
| | **MVP, ferrgate** | **97** |

**The MVP: 155 points** (58 platform, 97 ferrgate).

**Calendar, roughly.** The fleet's own record is the yardstick: CONVENTIONS records six landings of
22 points in about two hours by five agents (about two points an agent-hour, for work already
designed). Reviews, gate queues and rebases have cost two to three times that on item work since.
At about 0.7 points an agent-hour, two agents on the platform track and two on ferrgate's, 155
points is about 55 hours of the fleet's time: **about one week** of calendar time if the customer
answers the MVP's decisions (§3.0) on the first day and the consultant turns each design round in a
day, **two weeks** if NS-6a's kernel half or NS-13 needs a second round. ferrgate's work can run on
the host (Miri, fuzzing, host tests) while the platform items land; its first QEMU test needs NS-4a,
NS-5a, NS-6a and NS-10a.

### 2.2 After the MVP, in order

Each step lands here, with the platform items it waits for (NATIVE-SERVICES.md §11.2) before it.

| Step | What | Waits for (Ferrix) | Points (guesses) |
|---|---|---|---|
| A1 operable | `lode` in place of the debug log (doors, full access records, LOGS-AND-LODE.md); metrics (`fg-metrics`); hot reload (prepare, commit, drain, last good; the configuration from a read-only grant); provider B and the cross mode; **AArch64**; controls by `--app-patch`; ferrgate's level by manifest | NS-1, NS-2, NS-7b, NS-8, NS-10b | 25 |
| A2 the proxy for real | balancing policies, limits and queues, health checks, retries with a budget, circuit breaking, upstream TLS (verified, client certificates through `fg-keys`), PROXY protocol, isolation groups and shards, content from `btrfsd` instead of bundles | NS-11 (upstream certificate validity), NS-7b, NS-6b | 30 |
| A3 HTTP/2 | HPACK, the server and its flood budgets, HTTP/2 to upstreams (gRPC), `h2spec` | — | 30 |
| A4 access control | `fg-auth` (basic, bearer, JWT, signed URLs), forward-auth, mTLS with CRLs, rate limits, in-flight limits, the filter, CORS | NS-11 (client certificate validity) | 30 |
| A5 ACME | `fg-acme`, key generation and the ACME purposes in `fg-keys`, Pebble | NS-3, NS-11, NS-7b (its state) | 20 |
| A6 compression and caching | gzip, brotli, the BREACH policy, precompressed variants, `fg-cache` | — | 20 |
| A7 WebSockets | over HTTP/1.1 and HTTP/2 | — | 12 |
| A8 QUIC and HTTP/3 | the transport, `fg-quic`, QPACK (static), WebSockets over HTTP/3; UDP 443 in the manifest | — | 55 |
| A9 WebTransport | over HTTP/3 and HTTP/2, the upstream kinds | — | 30 |
| A10 hardening | the full fuzz campaign, tlsfuzzer, TLS-Anvil, smuggling suites, every compromise simulation, benchmarks on the N150 | NS-10b (the host-tool registry) | 25 |
| | **After the MVP, ferrgate** | | **277** |

ferrgate in all: 374 points (the first plan's 345, plus 29 for the cut: the interim debug-log path,
the image-only configuration, the interim test controls, and the rework when `lode`, reload and
`btrfsd` content arrive). The platform: 139 (NATIVE-SERVICES.md §11).

### 2.3 HTTP/2 and HTTP/3: what is ready, what is left (2026-12-12)

The customer asked for everything HTTP/2 and HTTP/3 need prepared, and for A3 started. Apps branch
`wip/d12h-h2-groundwork` holds it, merged from four streams (`wip/d12h-hpack`, `-h2frames`,
`-config`, `-quicprep`); host tests 226 to 350, all passing, none of it served yet.

**In place, for both:**

* `fg-http` answers through a protocol-neutral exchange (`proc/http/src/exchange.rs`): routing,
  the targets, the secure headers and the middlewares give a response as a value, and HTTP/1.1's
  codec (`Connection`) keeps only ordering, pipelining and keep-alive. A proxied request travels to
  `fg-proxy` under a `StreamId` (connection and stream, `lib/proto`), and an answer under a stream
  the connection no longer awaits is dropped.
* `fgconf`: listeners' `protocols` (`http1`, `h2`, `h3`) with their rules, `quic.retry`,
  `[limits.h2]`, `[limits.quic]`, `[timeouts] handshake`, ports unique per transport, UDP grants;
  `plan::SERVED` refuses `h2` and `h3` until each is served (CONFIG.md §4).
* ALPN: `Alpn::H2` on the TLS boundary; `fg-tls` offers `h2` before `http/1.1` from the plan; a
  client offering only unknown protocols gets `no_application_protocol`. `fg-http` accepts
  `h2` only with TLS and an explicit listener opt-in. Each TCP TLS listener has its own ALPN configuration. The handshake
  timeout runs from accept, including time spent waiting for the first byte. Missing ALPN is
  refused on a listener serving only HTTP/2.

**A3, HTTP/2, in place:** `lib/hpack` (RFC 7541 whole, Appendix C's examples, the any-split and
round-trip properties, `fg_hpack`) and `lib/http2`'s frame layer (every frame type, the header-block
guard, the flood budgets as `budget::Meter`, the writer, `fg_h2_frames`). The stream table in `lib/http2` tracks both halves of
each request and both flow-control windows. It checks declared lengths, charges padding and
retains send debt across SETTINGS changes.

**2026-12-13.** `proc/http/src/h2.rs` connects the frame reader and HPACK to the exchange.
It handles concurrent requests, trailers, 100 Continue, window updates, resets and independent
proxy replies. `multiplex` maps validated fields to and from the exchange for both protocols.
`proxy_response` parses one complete HTTP/1 reply from the existing proxy channel. The codec
replaces hop framing, preserves a HEAD representation length and emits Date once. Response
bodies delayed by window credit share a 2 MiB limit with buffered request bodies per connection.
Stream stalls, incomplete headers, unacknowledged SETTINGS and idle connections have deadlines.
The opt-in curl check in `proc/http/src/tests/h2_curl.rs` exercises the post-TLS boundary.

File fetch now runs through a bounded queue keyed by stream and by a separate ticket on
the files link. HTTP/2 resets drop the waiter. Late replies cannot satisfy another fetch.

**2026-12-25, A3 closed; `plan::SERVED.h2` is on.** h2spec 2.6.0 passes, all 147 cases with
`--strict` (`tests/h2spec.sh`, at fg-http's post-TLS boundary). A request given up by a reset or a
closed connection is told to `fg-proxy`, which drops its upstream connection. All HTTP/2 connections
hold at most 12 MiB for their streams together, 2 MiB each. A response has to go out at 512 bytes a
second after its first minute. The app test's negative controls of VERIFICATION.md §4 are still to
be written. HTTP/2 upstreams remain separate.
The encoder indexes every field it may: before `fg-proxy` shares an
HTTP/2 upstream connection between clients it needs a per-field policy (RFC 7541 §7.1.1).

**A8, HTTP/3, in place:** QUIC's header protection (`HeaderProtect`: AES-128 and ChaCha20, provider
A, the ChaCha20 block by a local libcrux patch, DEPENDENCIES.md §5.1), rustls's QUIC suites over
provider A (packet keys, header protection, the §6.6 limits) and the Retry integrity tag, all of
RFC 9001 Appendix A's vectors passing; `fgring` datagram records carrying a UDP datagram with its
peer, one record each. **Decided (the customer, 2026-12-12): `fg-quic` is built with `std`**, since
rustls's QUIC handshake driver (`quic::ServerConnection`) exists only with its `std` feature; that
`std` is Ferrix's `ferrix-std`, a crate (Ferrix's `docs/roadmap/native-std.md`, branch
`wip/d12h-ferrix-std`).

**2026-12-13**. Static QPACK (D-24) is in `lib/qpack`. It includes the field section encoder,
incremental decoder and checks for the two instruction streams at zero capacity. `fg_qpack`
checks split inputs, the size limit and round trips. `lib/http3` handles stream types, control
frames and SETTINGS, validates request and response fields and body lengths, and writes frame
headers. `fg_h3_frames` checks split inputs.

The request codec in `proc/http/src/h3.rs` validates FIN before routing a request. It keeps
the full QUIC stream ID separate from the internal proxy key. It checks request DATA and
trailers and builds response HEADERS and an optional DATA prefix, leaving the body to
the transport for flow-controlled writes. The host test in `proc/tls/tests/quic.rs`
completes a rustls QUIC handshake with the P-384 key holder. The transport in `lib/quic` and `proc/quic`
now carries GET and HEAD over QUIC v1 to an independent OpenSSL client. The private
`h3` guest test uses separate native client, network, QUIC, signing and file processes.
The network process sets IPv4 DF and accepts UDP replies for recent peers on the
same listener and lease. See VERIFICATION.md for the two tests.

**2026-12-25.** `fg-quic` is a unit a service can have, and `plan::SERVED.h3` is on. It takes the
h3 listener's limits, serves its own bundle, and asks `fg-status` for a figures route. Loss
recovery and congestion control are RFC 9002's (`proc/quic/src/flight.rs`): a measured round trip,
loss by reordering and by time, probes that double and take turns, NewReno, and pacing. A made-up
network tests them: a bottleneck is filled and not flooded, noise costs little more than what it
drops, a wide path is paced. An OpenSSL client gets its pages with every third datagram lost, and
moves to new 1-RTT keys on the way, which this follows (RFC 9001 §6). A reply waits for the peer's
flow credit and goes on as it grows; a reset or stopped request ends that request alone; an error
is told with CONNECTION_CLOSE. `deploy/oci` runs it on UDP 443 through netd, named to browsers by
Alt-Svc.

**Open in A8:** it serves one static site and answers one request at a time, so asynchronous file
and proxy replies are not integrated. A connection has one ID and stays on its address (D-20). It
never starts a key update itself, and ends a connection after 2^20 packets. IPv6 and ECN remain
open.

### Later, each a decision

| What | Points | Decision |
|---|---|---|
| Our own TLS 1.3 state machine as a second implementation (`TLS.md` §4.4) | 60 | D-2 |
| Native upstreams (`ROUTING.md` §6) | 15 | when a native service needs it |
| Stateful resumption for HTTP/3 | 8 | D-6 |
| QPACK dynamic table | 10 | D-24 |
| Encrypted Client Hello (server) | 20 | D-25, and rustls's server side |
| `wt-h3` upstreams (QUIC client in `fg-proxy`) | in P10's 30 if wanted then | D-12 |
| Linear-time regex in rules | 15 | D-18 |
| DNS-01 | 10 | D-30 |
| OCSP stapling | 5 | if a CA needs it |
| A service-registry provider or an admin API | 25+ | THREAT-MODEL §2 |
| `fg-net` offered as Ferrix's system-wide native socket server | 20 | Ferrix's ND-8 |

## 3. Decisions for the customer

### 3.0 Decided for the MVP (the customer, 2026-12-11), and the MVP started

ferrgate's **D-2**: rustls's TLS 1.3 state machine on provider A (libcrux), yes. **D-4**: the
post-quantum hybrid (X25519 with ML-KEM-768, X25519MLKEM768) required, yes. **D-5**: ECDSA P-256
only, no RSA, yes: the operator supplies an ECDSA P-256 certificate. Ferrix's **ND-1**: steered
ports, `linuxd` cannot bind them, yes. **ND-1b**: **DHCP in the MVP, not a static address** (changed
from the proposal): ferrgate's `fg-net` takes the address `netd` learns from the Linux side's one
lease and follows it when it changes (Ferrix's `NATIVE-SERVICES-NET.md`). **ND-2**: `app.toml`, yes.
**ND-7**: vendored crates, no network fetch at build, yes. **ND-10**: (a), the NS-13 key store, for the
MVP, the key unencrypted at rest; (e), sealing by firmware or a TPM, a later design item (Ferrix's
NS-14). Everything else waits for the step that needs it. One MVP choice is not put to the customer: provider A first, B in A1, since A's
ML-KEM, X25519, ChaCha20-Poly1305, SHA-2 and P-256 are the verified ones and the MVP needs one.

### D-5 revision, 2026-12-13

The operator requested a native P-384 implementation for the demo. This
supersedes the original server-key choice above. Use ECDSA P-384 with SHA-384
for the server certificate and the CSR. Keep D-4 and the existing process
boundary. [Migration and tests](TLS.md#23-signatures).

### 3.1 All decisions

| # | Question | Options | Proposed |
|---|---|---|---|
| D-1 | ferrgate's network | **Ferrix's generic mechanism** (ND-1: `netd` steers any declared port, one MAC and address; or a service owns `eth0`; or a second MAC), **plus ferrgate's declaration** in its manifest: TCP 80, 443, 9100, UDP 443, 4,096 ephemeral ports (`PROCESSES.md` §3, MANIFEST.md) | ND-1's steered ports, with this declaration |
| D-1b | Where ferrgate learns the machine's address | **decided 2026-12-11 (ND-1b): by DHCP**, the Linux side's lease as `netd` learns it; `fg-net` binds its listeners to the address it is given and rebinds when it changes | — |
| D-2 | The TLS 1.3 state machine | **decided 2026-12-11: rustls on provider A (libcrux)**; our own later as a second implementation only if wanted | — |
| D-3 | QUIC | our own sans-IO `no_std` transport; port `quinn-proto` to a `std` shim | **our own** |
| D-4 | Post-quantum key exchange | **decided 2026-12-11: X25519MLKEM768 required** | — |
| D-5 | Server keys | **revised 2026-12-13 to ECDSA P-384 only** | — |
| D-6 | Session resumption | none; stateful (no ticket key) | **none by default**; stateful over TCP by `limits.tls.sessions`, for keys whose signatures are slow or counted |
| D-7 | Static content on `max` | `btrfsd` read-only mounts; sealed bundles; both | **both**, bundles recommended for `max` |
| D-8 | Keys at rest | unencrypted on `fg-keys`'s own volume, isolated; wait for a TPM or secure element in the native ABI | **isolated now**, encrypted when a platform key exists |
| D-9 | Reload trigger | the file's change, polled; an explicit trigger file | **polled** |
| D-10 | A bad file at start | run the last good plan, loudly; stay down | **last good** |
| D-11 | Compression over TLS | `static`; `anonymous`; `always` (`ROUTING.md` §9.3) | **`static`** by default, `anonymous` per route |
| D-12 | WebTransport | which draft version, and following browsers as they move | the version current browsers speak when P10 starts |
| D-13 | Time under `max` | Ferrix's ND-6 (a native time service, NS-11); meanwhile ferrgate's clock skew allowance (`TLS.md` §7.4) | ND-6's time service; ferrgate does not ship ACME before it |
| D-14 | `lode` under a user kernel | Ferrix's ND-4 (the partition manager starts it, NS-1); ferrgate needs only that every unit gets a door | as ND-4 |
| D-15 | ferrgate's processor time | `window = "shared"` (partition 1: a busy ferrgate starves Linux programs under fixed priority) or `"own"` in its manifest once Ferrix's ND-5 allows it; deploy before then or wait | **declare `"own"` as soon as ND-5 allows**; deploy on `"shared"` meanwhile only with the starvation stated |
| D-16 | Where it lives | **decided 2026-12-10 by the customer: the apps component**, `ferrgate/`; Ferrix's main repository knows no app (the customer, 2026-12-10) | — |
| D-17 | Outside crates | vendored in `ferrgate/third_party/` under Ferrix's generic rule for apps (ND-7, NS-9) and DEPENDENCIES.md §5; none at all | **vendored**, under ND-7 |
| D-18 | Regular expressions in routing | none; our own linear-time engine later | **none** |
| D-19 | HTTP/1.0 and cleartext HTTP/2 | 1.0 on, h2c off; both off; both on | **1.0 on, h2c off** |
| D-20 | QUIC migration and v2 | migration off, v1 only; on | **off, v1** |
| D-21 | ferrgate's certification | QM, no claim, no safety partition depends on it (Ferrix's ND-9 for every native service); a claim later | **QM** |
| D-22 | Recycling shards | off; on with a lifetime | **off**, an option |
| D-23 | Phase order | as above; HTTP/3 and WebTransport before the proxy | **as above** |
| D-24 | QPACK dynamic table | off; on with caps | **off** |
| D-25 | ECH | later; never | **later** |
| D-26 | A CRL past its `nextUpdate` | refuse client certificates; accept with a warning | **refuse** |
| D-27 | A C toolchain for native targets, so aws-lc could be a provider | yes; no | no, for now |
| D-28 | Advisory response window | a number of days for a patched, gated build | the customer's figure |
| D-29 | ACME's trust in the CA | a pinned roots file per CA; a public root bundle | **pinned** |
| D-30 | DNS-01 (wildcards) | no; yes with a DNS provider's credential in its own process | **no** |
| D-31 | Directory listings | never; later, escaped and bounded | **never** unless asked |
| D-32 | Upstreams on TLS 1.2 | refused; allowed per service | **refused** |
| D-33 | zstd | precompressed only; a dynamic encoder too | **precompressed only** |
| D-34 | JWKS over the network | keys from files; fetched by `fg-auth` through `fg-proxy` | **files** |

## 4. Not checked by this design

* That libcrux, graviola and the RustCrypto set build `no_std` for Ferrix's native targets, and
  graviola's licence (P0.6).
* ~~rustls's `quic` module's `no_std` status, which `fg-quic` relies on.~~ Checked 2026-12-12: its keys,
  header protection and suites are `no_std`; its handshake driver is `std` only, so `fg-quic` is
  built with `ferrix-std` (§2.3).
* `netd`'s cost per frame with a steering table, and `fg-net`'s throughput: no measurement exists.
* Whether K9 lets a job set a lower level for a child job (finer levels inside ferrgate); the
  design states the fallback.
* The draft versions and codepoints marked *from memory* (X25519MLKEM768's, WebTransport's).
* Memory per connection: every figure in `PROCESSES.md` §6.1 is an estimate.
* The point estimates.
