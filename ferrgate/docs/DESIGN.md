# ferrgate: design

**Design for the customer's approval and the certification consultant's review, 2026-12-10
(agent d11a). Docs only: nothing is built.** ferrgate is Ferrix's web server for the `max`
profile: a static file server, a reverse proxy with load balancing, Traefik-style rule-based
routing and a TLS terminator, over HTTP/1.1, HTTP/2, HTTP/3, WebSockets and WebTransport, as a
native Ferrix program with no `linuxd` in its path. A new codebase: no nginx or Traefik source was
read; their public documentation was read for their feature sets (SECURITY.md §7).

Read against Ferrix `develop` 3042e1065 and apps `main` a323c88. **Paths** such as `docs/...`,
`src/...` and `tools/...` are Ferrix's main repository's; a bare file name that is one of this design's files listed in §2
(`PROCESSES.md`) is this design's, in `ferrgate/docs/`; every other document name (LOGGING.md,
APPS.md, AGENTS.md, CONVENTIONS, LAYOUT.md, SOUP.md, BOOT-AUTHORITY, BTRFSD, M5-LIFT, FLIP.md, K1 to
K17, M8, NET-RING) is Ferrix's, under `docs/` or `docs/microkernel/`; `ferrgate/...` is this
repository's folder. Anything
written from memory rather than read for this design says so.

## 1. Summary

**Where it lives.** The customer decided: in the apps component (this repository), folder
`ferrgate/`, a cargo workspace of its own, with its manifest, code, tests and this design. **Ferrix's
main repository knows no app** (the customer, 2026-12-10: "why does the main repo need knowledge of
an app"): it provides generic native-service capabilities any native app can use
(`docs/microkernel/NATIVE-SERVICES.md`, items NS-1 to NS-11); ferrgate declares what it needs in its
manifest ([MANIFEST.md](MANIFEST.md)); Ferrix learns of ferrgate only by pinning an apps commit.

**Architecture** (PROCESSES.md). Thirteen native processes, each in a job of its own with only the
handles its job needs. The partition manager starts two of them from measured description rows, as
it starts `btrfsd`: the supervisor `fg-super`, and the key holder `fg-keys`, kept apart so that a
compromised supervisor still cannot read a key; both are **units** of ferrgate's manifest, whose rows
the image build generates. The supervisor builds the rest from sealed images:
`fg-config` (parses and validates the TOML, compiles a binary plan), `fg-net` (Ferrix's own TCP/IP
stack, `ferrix-net`, on a ring from `netd`; sees only ciphertext of TLS flows), `fg-tls` and
`fg-quic` (TLS records and QUIC packets to plaintext; traffic keys only), `fg-http` (HTTP/1.1, /2, /3,
WebSocket and WebTransport framing, routing, filters; no key, no file, no socket), `fg-files`
(read-only, walled `btrfsd` mounts or sealed site bundles), `fg-proxy` (upstreams, balancing,
health, retries, circuit breaking), `fg-cache`, `fg-auth` (credential verifiers), `fg-acme`, and
`fg-metrics`. Sites can be split into isolation groups with their own TLS and HTTP shards, so one
tenant's compromise is not another's. Shards scale by processes, not threads. Data moves through
shared-memory rings with the net ring's discipline (copy before check, `VMO_HOLD`, credits);
control through fixed, fuzzed messages with the kernel's attested sender. A faulted process is
killed, restarted with back-off and quarantined after five failures.

**The network path** (PROCESSES.md §3). A native program cannot open a socket today: the IP stack
is inside `linuxd`, and `netd` is a test-image link-level switch. Ferrix's generic NS-6 steers any
port an app declares (with an assigned ephemeral range and the ICMP errors about them) from `netd` to
the declaring unit's ring; one MAC, one address, `linuxd`'s one DHCP client, as the customer's "one
machine outside" requires; `linuxd` refuses to bind a steered port. ferrgate declares TCP 80, 443 and
9100 and UDP 443, and runs `ferrix-net` over the ring in `fg-net`. The alternatives
(ferrgate owning `eth0`, a second MAC, a system-wide native socket server) are D-1.

**Protocols** (PROTOCOLS.md). Our own sans-IO parsers, chunking-independent, bounded before they
allocate, refusing every ambiguity (bare LF, obs-fold, CL with TE, duplicate CL, dot segments,
encoded separators) and re-serialising every upstream request; explicit budgets for HTTP/2's floods
(Rapid Reset, MadeYouReset, CONTINUATION, PING, SETTINGS, empty frames); QUIC with Retry always,
migration off, 0-RTT never; QPACK with no dynamic table; WebSockets parsed both ways with `Origin`
checks; WebTransport over HTTP/3 and HTTP/2 at a draft version the customer picks (D-12).

**TLS and crypto** (TLS.md). TLS 1.3 only, ChaCha20-Poly1305 and AES-128-GCM, X25519MLKEM768
required by default, ECDSA P-256 server keys, no tickets, no 0-RTT, no certificate compression,
strict SNI. **The TLS 1.3 state machine is rustls's** (pinned, vendored, `no_std`,
`forbid(unsafe_code)`, `tls12` compiled out), not ours: a new implementation would be ten thousand
unreviewed lines whose bugs only attackers would look for, which is obscurity; rustls's advisories
are mostly in features ferrgate does not use; and every TLS bug is bounded by isolation to one
shard of one group, with no private key in reach. Our own state machine stays an option as a
second, differential implementation (D-2). **Primitives** come through one small interface from
two providers of independent lineage, chosen by configuration, each held to the standards' vectors
and to each other: A, libcrux (HACL*-derived, and hax-verified ML-KEM); B, graviola (HOL
Light-proven s2n-bignum assembly) with fiat-crypto-backed curve25519 and RustCrypto. aws-lc is the
best-verified library and is left out only because it is C with no `no_std` build for a native
process. **Keys** live in `fg-keys`, which signs exactly one purpose per key and builds the signed
content itself (a TLS CertificateVerify from a transcript hash; a CSR from a name list), so a
compromised TLS process gets a rate-limited CertificateVerify oracle while it lives and nothing that
outlives the fix. **ACME** (HTTP-01, TLS-ALPN-01) runs in its own process; its keys are made and
held by `fg-keys`.

**Routing and the rest** (ROUTING.md). Listeners, routers, middlewares and services; rules over
canonical requests with no regex; ambiguous routers refused at validation. Static paths walked by
component through `btrfsd`'s `LOOKUP` under a read-only, walled mount; symbolic links not followed.
Proxying with stripped-unless-trusted forwarded headers, always-verified upstream TLS, five balancing
policies, retry budgets, circuit breaking and health checks. A bounded RFC 9111 cache off by default.
gzip and brotli with a BREACH policy (`static` by default on TLS), zstd as precompressed files only.

**Configuration** (CONFIG.md). One strict TOML file, validated whole (syntax, schema, references,
coverage, routing ambiguity, secrets, and memory budgets computed from the limits), compiled to a
plan each process re-checks, applied by prepare, commit and drain; a bad file never replaces a good
one, and the last good plan can carry a restart (D-10).

**Logs and `lode`** (LOGS-AND-LODE.md). Structured records to `lode`, a closed list of what is never
logged, bounded metric labels. `lode` under `max` is a generic platform item of Ferrix's
(NS-1, `docs/microkernel/LODE-USER-KERNEL.md`): no processor service token exists under `max` by the
customer's own rule, so none is needed; the partition manager starts `lode` from a `log` row with
doors from `linuxd`, `devmgr` and the manager's rows, held across its restarts; a kernel-log reader;
`lode-relay` for the Linux side; and `lode` gains a native front and store, since as built it makes
Linux calls.

**Phases** (PHASES.md). Ferrix's generic platform items first (NS-1 to NS-11, 132 points, Ferrix's
work for any native app); then ferrgate's: P0.6 outside code 8; P1 skeleton serving files 40; P2 TLS
40; P3 proxy 30; P4 HTTP/2 30; P5 ACME 20; P6 auth and limits 30; P7 compression and caching 20; P8
WebSockets 12; P9 QUIC and HTTP/3 55; P10 WebTransport 30; P11 hardening 30: **345 points**, all
guesses. Our own TLS state machine, later: 60.

## 2. The documents

| The brief's section | File |
|---|---|
| 1. Goals, non-goals, threat model, what each compromise yields | [THREAT-MODEL.md](THREAT-MODEL.md) |
| 2. Processes, handles, budgets, IPC, restart, the network path, what runs where | [PROCESSES.md](PROCESSES.md), and the manifest that declares them: [MANIFEST.md](MANIFEST.md) |
| 3. HTTP/1.1, HTTP/2, HTTP/3 and QUIC, WebSockets, WebTransport | [PROTOCOLS.md](PROTOCOLS.md) |
| 4. TLS, the state-machine decision, the key holder, providers, PQ, certificates, ACME | [TLS.md](TLS.md) |
| 5. Routing, static files, proxying, balancing, health, caching, compression | [ROUTING.md](ROUTING.md) |
| 6. The TOML schema, a full example, validation, reload | [CONFIG.md](CONFIG.md) |
| 7. Logging, metrics, `lode` under `max` (summary; `lode` itself is Ferrix's NS-1) | [LOGS-AND-LODE.md](LOGS-AND-LODE.md) |
| 8. Every security feature and where it is enforced; the nginx/Traefik survey | [SECURITY.md](SECURITY.md) |
| 9. Fuzzing, properties, QEMU rows, controls, interop, benchmarks | [VERIFICATION.md](VERIFICATION.md) |
| 10. Phases, estimates, the customer's decisions | [PHASES.md](PHASES.md) |
| 11. Every outside crate, its status, pinning and vendoring | [DEPENDENCIES.md](DEPENDENCIES.md) |

## 3. The decisions only the customer can make

All 34 of ferrgate's are in PHASES.md §3, with the options and a proposal; Ferrix's generic ones
(ND-1 to ND-9) are in NATIVE-SERVICES.md §12. The ones that shape ferrgate most:

* **D-1** ferrgate's network: Ferrix's generic steering (ND-1) plus ferrgate's port declaration.
* **D-2** the TLS state machine (rustls now, proposed; our own now; our own later as a second).
* **D-3** QUIC: our own `no_std` transport (proposed) or `quinn-proto` behind a `std` shim.
* **D-4** post-quantum key exchange required (proposed) or preferred.
* **D-12** which WebTransport draft.
* **D-13** ACME and certificate checks wait for Ferrix's clock under `max` (ND-6, NS-11).
* **D-15** declare a window of ferrgate's own as soon as Ferrix's ND-5 allows it; under fixed
  priority a busy ferrgate starves the Linux programs of partition 1 meanwhile.
* **D-17** outside crates vendored in `ferrgate/third_party/` under Ferrix's generic rule (ND-7).
* **D-21** ferrgate as QM, with no certification claim (ND-9).

## 4. What lives where

| This repository, `ferrgate/` | Ferrix's main repository |
|---|---|
| this design (`ferrgate/docs/`), the manifest (`app.toml`, drafted in MANIFEST.md, added with P1), the workspace, `lib/`, `crypto/`, `proc/`, `tools/`, `tests/` (the app tests' host drivers), `fuzz/`, `third_party/` | nothing of ferrgate's: the generic native-services design (`docs/microkernel/NATIVE-SERVICES.md`) and `lode` under a user kernel (`docs/microkernel/LODE-USER-KERNEL.md`), and later their code; the `apps` pin like every app's |

## 5. Ferrix's generic items ferrgate relies on

None names ferrgate; each is any native app's. NATIVE-SERVICES.md §11 has the detail and estimates.

| NS | What | ferrgate needs it for |
|---|---|---|
| NS-1 | `lode` under a user kernel | every log record (LOGS-AND-LODE.md) |
| NS-2 | the kernel log's reader | (none directly; `lode`'s) |
| NS-3 | the random generator's seeded state, readable | `fg-keys` refusing an unseeded machine (`TLS.md` §5.4) |
| NS-4 | description version 2: service rows, links, the manager | its two units and their link |
| NS-5 | the manifest schema, the generator, the policy, the checker | MANIFEST.md becoming rows |
| NS-6 | steering declared ports through `netd` | every listener and outbound connection |
| NS-7 | `btrfsd` by grant | content, state, the key store |
| NS-8 | a level by manifest; a window later | its level; D-15 |
| NS-9 | the apps rules for native-service apps | path dependencies, `third_party/`, workspace host tests |
| NS-10 | app tests through the gate; apps' fuzz targets | VERIFICATION.md §2-§4 |
| NS-11 | a clock under `max` | certificate validity, ACME (D-13) |

## 6. Where it stands

* 2026-12-10, second version: this design on apps branch `wip/d11a-ferrgate-design-2`; Ferrix's
  generic design on Ferrix branch `wip/d11a-native-services`. It supersedes
  `wip/d11a-ferrgate-design` in both repositories, which are left in place. Not reviewed; not
  approved.
* **This folder has no `app.toml` yet** (MANIFEST.md is its draft, in a document so no tool reads
  it), so in a checkout of this branch `cargo xtask apps` refuses ("every folder ... is an app"). P1
  adds it with the first code. This branch is not to be pinned as it is.
* Owed before code: Ferrix's platform items reviewed and built (their review is Ferrix's, not
  ferrgate's); the customer's answers to PHASES.md §3; P0.6's crate checks.
