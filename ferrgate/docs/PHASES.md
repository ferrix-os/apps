# ferrgate: phases, estimates, and the customer's decisions

Part of the ferrgate design ([DESIGN.md](DESIGN.md)). Design only.

## 1. Order

Design first (this set), then the consultant's review of the parts that touch the item (P0.1,
P0.4, P0.5, and `btrfsd`'s P0.3), then the customer's approval, then phases in order. No code
before both. Each phase is one or more landings with their rows, controls and records, by the
conventions; a phase ends with its rows PASSED on `--kernel-profile max` on x86-64 under KVM and on
AArch64.

**Points** are the tree's unit (K15 was estimated at 18, K13 at 10, K1 with K11 at 40). Every
figure here is a *guess* from the size of comparable work in the tree and in published
implementations, not a measurement; CONVENTIONS asks for estimate against spend per landing, and
each phase records both.

**Where each lands.** P0 is main-repo work (Ferrix's `docs/FERRGATE.md`, items M-1 to M-7), each
with its owner's review. P1 to P11 land in the apps repository's `ferrgate/`, each followed by a
main-repo landing that bumps the `apps` pin in `components.toml` and adds the phase's xtask rows and
gate-table lines (M-8 to M-11): the component first, then the pin (CONVENTIONS).

## 2. Phases

### P0: platform (before any ferrgate code that needs it)

| # | What | Lands | Review | Points |
|---|---|---|---|---|
| P0.1 | **`lode` under a user kernel** (`LOGS-AND-LODE.md` §6): `ROLE_LOG`, the `LOG` row, the doors held across restarts, `lode-relay`, init's unit set under a user kernel, `test-quarantine`'s `max` expectation, the lode rows on `max`; `lode`'s native front and native store (as built it makes Linux calls); the RAM tier first | `lode` starts and keeps every source's records under `max`; the five failing lode rows of M5-LIFT §12 PASS | consultant (item: description, rows, manager) | 35 |
| P0.5a | the kernel log's reader: `KernelLog`, `KERNEL_LOG_READ`, its boot check and controls | the kernel's lines in `lode` under `max` | consultant (item, kernel) | 6 |
| P0.2 | **the network path** (`PROCESSES.md` §3.2, N-1 to N-4): `netd` in `max`'s image, the service port and steering table with host tests and the widened fuzz target, the kernel's `net` link pair, `linuxd`'s refusal of steered ports | a native test program on `max` answers TCP and UDP on a steered port through `fg-net`'s stack while `linuxd`'s networking is unchanged | `netd`'s owner; consultant for the kernel half | 15 |
| P0.3 | **`btrfsd` by grant** (`PROCESSES.md` §2.4): a second client, mount grants from the description (BD.3), read-only channels, the root wall, `NARROW` | a native client reads a granted subtree read-only and cannot leave it or write | `btrfsd`'s owner; consultant (`fs=server` item) | 15 |
| P0.4 | **service rows**: description v2 (`ROLE_SERVICE`, links), `first_rows.rs`, the manager's links and kept duplicates, `check-partitions.py`, `promise_for_partitions` | the manager starts two service rows with linked channels; `test-first-processes` reads their tables | consultant (item) | 15 |
| P0.5b | the generator's seeded flag (`TLS.md` §5.4) | `fg-keys` can refuse an unseeded machine | consultant (kernel) | 3 |
| P0.6 | **outside code**: ferrgate's workspace, `third_party/`, `deny.toml`, the `no_std` builds of libcrux, graviola and the RustCrypto set on both native targets, their vectors | both providers build and pass vectors on `max`'s targets, or the gaps are recorded and the provider table changes | PO (dependency policy, D-17) | 8 |
| | | | **P0 total** | **97** |

### P1: the skeleton, serving files

`fg-super`, `fg-config` (`fgconf`: TOML, schema, validator, budgets; `fgplan`; `ferrgate-check` on
the host), `fg-net` (the stack over the ring, the socket protocol, listeners, connection limits,
SYN cookies), `ferrgate-proto` and `fgring`, `fg-http` with HTTP/1.1 on clear listeners (every rule
of `PROTOCOLS.md` §2, the timeouts of §7), `fg-files` (bundle and `btrfsd` mount, `ROUTING.md`
§3), routing (`ROUTING.md` §2), the `method`, `headers`, `redirect`, `strip_prefix` middlewares,
reload (prepare, commit, drain, last good), access and security records to `lode`, `fg-metrics`,
restart and quarantine. Rows: `test-ferrgate-start`, `-static` (clear), `-reload`, `-limits`
(HTTP/1.1), `-restart`. **40 points.**

### P2: TLS

`ferrgate-crypto`, provider A and provider B with known-answer and differential tests, the rustls
glue, `fg-tls` (the profile of `TLS.md` §2, strict SNI, groups and the rehome), `fg-keys` (its own
row, purposes, generation, import, refusals, rate limits), certificates from files, secure headers
by default. Rows: `test-ferrgate-tls`, `-static` over TLS, `-isolation` (first cases). **40 points.**

### P3: reverse proxy

`fg-proxy`: HTTP/1.1 upstreams, the canonical upstream request, forwarded headers and trusted
proxies, PROXY protocol, upstream TLS with verification and client certificates, balancing
policies, limits and queues, retries with a budget, circuit breaking, health checks, error pages,
response header hiding, cookie flags, `forward_auth`'s transport. Rows: `test-ferrgate-proxy`.
**30 points.**

### P4: HTTP/2

HPACK, the HTTP/2 server with every rule and flood budget of `PROTOCOLS.md` §3, HTTP/2 to upstreams
(gRPC with trailers), `h2spec` clean. Rows: `test-ferrgate-h2`. **30 points.**

### P5: ACME

`fg-acme`: accounts, orders, HTTP-01, TLS-ALPN-01, finalisation, renewal (with ARI), its JSON and
DNS, `fg-keys`'s ACME purposes, Pebble on the host. Rows: `test-ferrgate-acme`. **20 points.**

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
clean. Rows: `test-ferrgate-ws`. **12 points.**

### P9: QUIC and HTTP/3

The QUIC transport (`ferrgate/lib/quic`: packets, Retry, streams, flow control, loss recovery,
NewReno, pacing, connection ids routed by `fg-net`), `fg-quic`, QPACK (static only), HTTP/3,
WebSockets over HTTP/3 (RFC 9220), Alt-Svc, interop with curl and browsers, `h3spec`. Rows:
`test-ferrgate-h3`. **55 points.**

### P10: WebTransport

Over HTTP/3 and HTTP/2 at the draft version D-12 chooses, sessions, streams, datagrams and their
limits, the `wt-h2`, `websocket` and (with P9's client) `wt-h3` upstream kinds, browser tests. Rows:
`test-ferrgate-wt`. **30 points.**

### P11: hardening and evidence

The complete fuzz campaign at length, tlsfuzzer and TLS-Anvil, smuggling suites, the compromise
simulations for every process, the benchmarks of `VERIFICATION.md` §6 with budgets corrected to
them, the operator's guide. **30 points.**

### Total

| | Points |
|---|---|
| P0 platform (main repo) | 97 |
| P1-P11 ferrgate (apps repo, with their main-repo rows) | 337 |
| **All** | **434** |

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
| `fg-net` as Ferrix's system-wide native socket server | 20 | D-1 (d) |

## 3. Decisions for the customer

| # | Question | Options | Proposed |
|---|---|---|---|
| D-1 | How does a native program reach the network under `max`? (`PROCESSES.md` §3.1) | (a) `netd` steers ferrgate's ports to its own stack, one MAC and address; (b) ferrgate's stack owns `eth0`, the Linux partition gets `int0` only; (c) a second MAC and address (reverses 2026-11-04's "one machine"); (d) (a) or (b) with `fg-net` serving every native program | **(a)** |
| D-1b | Where does ferrgate learn the machine's address under (a)? | static in the description; learnt by `netd` from the Linux side's frames | static first, learnt later |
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
| D-13 | Time under `max` | RTC only (`runtime_settings = "fixed"` forbids setting the clock); a native time service allowed to set it | **a time service**, as its own decision: certificate checks and ACME need the clock |
| D-14 | `lode` under a user kernel | the partition manager starts it from a `log` row with doors and a kernel-log reader (`LOGS-AND-LODE.md` §6); the kernel starts it as a fourth first process; init starts it once native starts work under `linuxd` | **the manager** |
| D-15 | ferrgate's processor time | partition 1 with everything else (a busy ferrgate starves Linux programs under fixed priority); a window of its own | **its own window**, when the frame can be split |
| D-16 | Where it lives | **decided 2026-12-10 by the customer: the apps component**, `ferrgate/` (DEPENDENCIES.md §4) | — |
| D-17 | Outside crates | vendored in the app's workspace, `ferrgate/third_party/`, skipped by the apps audits and held to DEPENDENCIES.md §5 instead; none at all | **vendored in the app**, Ferrix's root policy unchanged |
| D-18 | Regular expressions in routing | none; our own linear-time engine later | **none** |
| D-19 | HTTP/1.0 and cleartext HTTP/2 | 1.0 on, h2c off; both off; both on | **1.0 on, h2c off** |
| D-20 | QUIC migration and v2 | migration off, v1 only; on | **off, v1** |
| D-21 | ferrgate's certification | QM, no claim, no safety partition depends on it; a claim later | **QM** |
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
* Whether K9 offers a per-process level for native processes started by a service; the design
  states the fallback.
* The draft versions and codepoints marked *from memory* (X25519MLKEM768's, WebTransport's).
* Memory per connection: every figure in `PROCESSES.md` §6.1 is an estimate.
* The point estimates.
