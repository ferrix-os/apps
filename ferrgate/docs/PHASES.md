# ferrgate: phases, estimates, and the customer's decisions

Part of the ferrgate design ([DESIGN.md](DESIGN.md)). Design only.

## 1. Order

Design first (this set, and Ferrix's generic `docs/microkernel/NATIVE-SERVICES.md`), then the
consultant's review of the platform items that touch the item, then the customer's approval, then
phases in order. No code before both. Each phase is one or more landings with their app tests,
controls and records, by the conventions; a phase ends with its app tests PASSED on
`--kernel-profile max` on x86-64 under KVM and on AArch64.

**Points** are the tree's unit (K15 was estimated at 18, K13 at 10, K1 with K11 at 40). Every
figure here is a *guess* from the size of comparable work in the tree and in published
implementations, not a measurement; CONVENTIONS asks for estimate against spend per landing, and
each phase records both.

**Where each lands.** Everything of ferrgate's lands here, in `ferrgate/`: code, manifest, tests.
Ferrix's main repository knows no app: it provides generic native-service capabilities
(NATIVE-SERVICES.md, items NS-1 to NS-11) that any native app could use, and learns of ferrgate
only when a Ferrix commit pins an apps commit that contains it, as for every app. Each ferrgate
phase lands here first; Ferrix's pin bump then runs every app's tests (NS-10's generic row) and
carries the rendered difference of the descriptions it changes (NATIVE-SERVICES §4.4).

## 2. Phases

### P0: the platform items ferrgate waits for (Ferrix's, generic, not ferrgate's work)

| NS item (NATIVE-SERVICES.md §11) | What | Before ferrgate's | Points (Ferrix's estimate) |
|---|---|---|---|
| NS-1 | `lode` under a user kernel | P1 (logs) | 35 |
| NS-2 | the kernel log's reader | with NS-1 | 6 |
| NS-3 | the random generator's seeded state, readable | P2 (`fg-keys` generates keys) | 3 |
| NS-4 | description version 2: service rows, links, the manager | P1 | 15 |
| NS-5 | the manifest schema, the generator, the policy, the checker | P1 | 12 |
| NS-6 | steering declared ports through `netd` | P1 | 15 |
| NS-7 | `btrfsd` by grant | P1 with `btrfsd` mounts (bundles need none); P5 (ACME state) and P2 (keys at rest) | 15 |
| NS-8 | a level by manifest; a window later | P1 (level) | 5 |
| NS-9 | the apps rules for native-service apps (path dependencies, vendored `third_party/`, workspace host tests, SOUP section) | P0.6 below | 6 |
| NS-10 | app tests through the gate, apps' fuzz targets | P1 | 10 |
| NS-11 | a clock under `max` | P5 (ACME), P2 (certificate checks, with the skew of `TLS.md` §7.4 meanwhile) | 10 |
| | **Platform total** | | **132** |

And one item of ferrgate's own before P1:

| # | What | Lands | Points |
|---|---|---|---|
| P0.6 | **outside code**: ferrgate's workspace, `third_party/`, its `deny.toml`, the `no_std` builds of libcrux, graviola and the RustCrypto set on both native targets, their vectors | both providers build and pass vectors on `max`'s targets, or the gaps are recorded and the provider table changes | 8 |

### P1: the skeleton, serving files

`fg-super`, `fg-config` (`fgconf`: TOML, schema, validator, budgets; `fgplan`; `ferrgate-check` on
the host), `fg-net` (the stack over the ring, the socket protocol, listeners, connection limits,
SYN cookies), `ferrgate-proto` and `fgring`, `fg-http` with HTTP/1.1 on clear listeners (every rule
of `PROTOCOLS.md` §2, the timeouts of §7), `fg-files` (bundle and `btrfsd` mount, `ROUTING.md`
§3), routing (`ROUTING.md` §2), the `method`, `headers`, `redirect`, `strip_prefix` middlewares,
reload (prepare, commit, drain, last good), access and security records to `lode`, `fg-metrics`,
restart and quarantine. App tests: `start`, `-static` (clear), `-reload`, `-limits`
(HTTP/1.1), `-restart`. **40 points.**

### P2: TLS

`ferrgate-crypto`, provider A and provider B with known-answer and differential tests, the rustls
glue, `fg-tls` (the profile of `TLS.md` §2, strict SNI, groups and the rehome), `fg-keys` (its own
row, purposes, generation, import, refusals, rate limits), certificates from files, secure headers
by default. App tests: `tls`, `-static` over TLS, `-isolation` (first cases). **40 points.**

### P3: reverse proxy

`fg-proxy`: HTTP/1.1 upstreams, the canonical upstream request, forwarded headers and trusted
proxies, PROXY protocol, upstream TLS with verification and client certificates, balancing
policies, limits and queues, retries with a budget, circuit breaking, health checks, error pages,
response header hiding, cookie flags, `forward_auth`'s transport. App tests: `proxy`.
**30 points.**

### P4: HTTP/2

HPACK, the HTTP/2 server with every rule and flood budget of `PROTOCOLS.md` §3, HTTP/2 to upstreams
(gRPC with trailers), `h2spec` clean. App tests: `h2`. **30 points.**

### P5: ACME

`fg-acme`: accounts, orders, HTTP-01, TLS-ALPN-01, finalisation, renewal (with ARI), its JSON and
DNS, `fg-keys`'s ACME purposes, Pebble on the host. App tests: `acme`. **20 points.**

### P6: authentication and access control

`fg-auth` (basic with Argon2id, static bearer, JWT, signed URLs), `forward_auth`, client
certificates with CRLs and the upstream headers, `ip_allow`/`ip_deny`, `rate_limit`, `in_flight`,
the `filter`, CORS, observe mode. Rows: auth and limit cases in `-proxy`, `-tls`, `-limits`.
**30 points.**

### P7: compression and caching

gzip and brotli encoding with the BREACH policies, precompressed variants including zstd, capped
decoding; `fg-cache`. Rows: cases in `-static` and `-proxy`. **20 points.**

### P8: WebSockets

Over HTTP/1.1 and HTTP/2 (RFC 8441), frame parsing both ways, `Origin` checks, limits, Autobahn
clean. App tests: `ws`. **12 points.**

### P9: QUIC and HTTP/3

The QUIC transport (`ferrgate/lib/quic`: packets, Retry, streams, flow control, loss recovery,
NewReno, pacing, connection ids routed by `fg-net`), `fg-quic`, QPACK (static only), HTTP/3,
WebSockets over HTTP/3 (RFC 9220), Alt-Svc, interop with curl and browsers, `h3spec`. App tests:
`h3`. **55 points.**

### P10: WebTransport

Over HTTP/3 and HTTP/2 at the draft version D-12 chooses, sessions, streams, datagrams and their
limits, the `wt-h2`, `websocket` and (with P9's client) `wt-h3` upstream kinds, browser tests. App tests:
`wt`. **30 points.**

### P11: hardening and evidence

The complete fuzz campaign at length, tlsfuzzer and TLS-Anvil, smuggling suites, the compromise
simulations for every process, the benchmarks of `VERIFICATION.md` §6 with budgets corrected to
them, the operator's guide. **30 points.**

### Total

| | Points |
|---|---|
| P0.6 and P1-P11, ferrgate (this repository) | 345 |
| Ferrix's platform items NS-1 to NS-11 (generic, any native app) | 132 |
| **All** | **477** |

### Later, each a decision

| What | Points | Decision |
|---|---|---|
| Our own TLS 1.3 state machine as a second implementation (`TLS.md` §4.4) | 60 | D-2 |
| Native upstreams (`ROUTING.md` §6) | 15 | when a native service needs it |
| Stateful resumption | 8 | D-6 |
| QPACK dynamic table | 10 | D-24 |
| Encrypted Client Hello (server) | 20 | D-25, and rustls's server side |
| `wt-h3` upstreams (QUIC client in `fg-proxy`) | in P10's 30 if wanted then | D-12 |
| Linear-time regex in rules | 15 | D-18 |
| DNS-01 | 10 | D-30 |
| OCSP stapling | 5 | if a CA needs it |
| A service-registry provider or an admin API | 25+ | THREAT-MODEL §2 |
| `fg-net` offered as Ferrix's system-wide native socket server | 20 | Ferrix's ND-8 |

## 3. Decisions for the customer

| # | Question | Options | Proposed |
|---|---|---|---|
| D-1 | ferrgate's network | **Ferrix's generic mechanism** (ND-1: `netd` steers any declared port, one MAC and address; or a service owns `eth0`; or a second MAC), **plus ferrgate's declaration** in its manifest: TCP 80, 443, 9100, UDP 443, 4,096 ephemeral ports (`PROCESSES.md` §3, MANIFEST.md) | ND-1's steered ports, with this declaration |
| D-1b | Where ferrgate learns the machine's address | Ferrix's ND-1b (static in the image's build input; learnt by `netd`) | as ND-1b |
| D-2 | The TLS 1.3 state machine | rustls, pinned and narrowed (`TLS.md` §4); our own from the start; rustls now and our own later as a second implementation | **rustls now**; our own later only if wanted |
| D-3 | QUIC | our own sans-IO `no_std` transport; port `quinn-proto` to a `std` shim | **our own** |
| D-4 | Post-quantum key exchange | X25519MLKEM768 required; preferred with X25519 fallback | **required** |
| D-5 | RSA server keys | refused; allowed for imported certificates | **refused** |
| D-6 | Session resumption | none; stateful (no ticket key) later | **none** until measured |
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
* rustls's `quic` module's `no_std` status, which `fg-quic` relies on.
* `netd`'s cost per frame with a steering table, and `fg-net`'s throughput: no measurement exists.
* Whether K9 lets a job set a lower level for a child job (finer levels inside ferrgate); the
  design states the fallback.
* The draft versions and codepoints marked *from memory* (X25519MLKEM768's, WebTransport's).
* Memory per connection: every figure in `PROCESSES.md` §6.1 is an estimate.
* The point estimates.
