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
required by default, ECDSA P-384 server keys, no tickets, no 0-RTT, no certificate compression,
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

**Phases** (PHASES.md). **An MVP first** (the customer, 2026-12-11): static files and a simple
reverse proxy over HTTP/1.1 with TLS 1.3 and a supplied certificate, eight processes, strict parsing,
hard limits and secure headers from the start, configuration validated at start, logs through the
kernel debug log under a per-service bound; under `max` on x86-64, QEMU then the N150, the address
by DHCP. **155 points** (Ferrix's generic MVP items 58, ferrgate's 97), about one week of the fleet's calendar if the MVP's
decisions are answered at once, two if a design needs a second round. After it, in order: operable
(`lode`, metrics, hot reload, provider B, AArch64), the proxy for real, HTTP/2, access control,
ACME, compression and caching, WebSockets, QUIC and HTTP/3, WebTransport, hardening: ferrgate 277
more, the platform 86 more. All guesses. Our own TLS state machine, later: 60.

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

**Decided by the customer, 2026-12-11, and the MVP started** (PHASES.md §3.0): D-2 (rustls on
provider A), D-4 (X25519MLKEM768 required), D-5 (ECDSA P-384 only); Ferrix's ND-1 (steered ports),
ND-1b (DHCP, not a static address), ND-2 (`app.toml`), ND-7 (vendored, no network fetch at build),
ND-10 ((a) the key store now, (e) firmware or TPM sealing later). The consultant has ruled ND-3, ND-4,
ND-5 and ND-9 (ledger 11563).

**Later**, each before the step that needs it: D-3 (our own QUIC), D-12 (the WebTransport draft),
D-13 with ND-6 (the clock), D-15 (a window of ferrgate's own, which the generator refuses until the
frame can be split), and the rest of PHASES.md §3.1.

## 4. What lives where

| This repository, `ferrgate/` | Ferrix's main repository |
|---|---|
| this design (`ferrgate/docs/`), the manifest (`app.toml`, drafted in MANIFEST.md, added with P1), the workspace, `lib/`, `crypto/`, `proc/`, `tools/`, `tests/` (the app tests' host drivers), `fuzz/`, `third_party/` | nothing of ferrgate's: the generic native-services design (`docs/microkernel/NATIVE-SERVICES.md`) and `lode` under a user kernel (`docs/microkernel/LODE-USER-KERNEL.md`), and later their code; the `apps` pin like every app's |

## 5. Ferrix's generic items ferrgate relies on

None names ferrgate; each is any native app's. NATIVE-SERVICES.md §11 has the detail, the
estimates and the consultant's conditions (ledger 11563, 11576).

| For the MVP | ferrgate needs it for | After the MVP | ferrgate needs it for |
|---|---|---|---|
| NS-4a service rows, whole-service restarts | its two units and their link | NS-1, NS-2 `lode` and its kernel-log reader | full logs (A1) |
| NS-5a manifest subset, data images, generator, checker | MANIFEST.md becoming rows; the content bundle | NS-3 the seeded flag | key generation (A5) |
| NS-6a steered ports and fixed ranges | listeners; the proxy's outbound range | NS-7b grants: read-only, `NARROW` | hot reload's configuration, content from `btrfsd`, ACME state (A1, A2, A5) |
| NS-12 the debug log bounded per service | the MVP's logs | NS-4b, NS-5b, NS-6b kept ends, grants and ranges in the manifest | one unit's restart without the other's; assigned ranges |
| NS-13 a key store by grant | the supplied private key | NS-8 a level by manifest | its level |
| NS-9a apps rules | path dependencies, `third_party/` | NS-9b SOUP section | the register |
| NS-10a app tests by name | the MVP's tests | NS-10b controls by patch, host tools, the generic row, fuzz discovery | A1, A10 |
| | | NS-11 a clock | upstream TLS, mTLS, ACME (A2, A4, A5) |

## 6. Where it stands

* 2026-12-11, third version: this design on apps branch `wip/d11a-ferrgate-design-3`, cut into an MVP
  and the rest; Ferrix's generic design on Ferrix branch `wip/d11a-native-services-2`. Earlier
  branches (`wip/d11a-ferrgate-design`, `-2`, `wip/d11a-native-services`) are left in place.
  Ferrix's generic items were reviewed as a design (ledger 11563, with conditions; 11576 on the MVP
  cut); ferrgate's own design is QM and not the consultant's to review (ND-9). Not approved by the
  customer.
* **This folder has no `app.toml` yet** (MANIFEST.md is its draft, in a document so no tool reads
  it), so in a checkout of this branch `cargo xtask apps` refuses ("every folder ... is an app"). P1
  adds it with the first code. This branch is not to be pinned as it is.
* Owed before the MVP's code: the customer's answers of PHASES.md §3.0; Ferrix's MVP items built
  under their conditions; MVP.1's crate checks.
* 2026-12-11, the MVP's first code (agent d11f, apps branch `wip/d11f-ferrgate-mvp1`): the
  workspace (`Cargo.toml`, `app.toml` with its `[package]` part only, since Ferrix's manifest reader
  refuses `[service]` and `[[test]]` until its NS-5a and NS-10a), `lib/pathrules`, `lib/http1`
  (PROTOCOLS.md §2.1-§2.4 and §2.6, the secure headers of SECURITY.md §2, error pages, `Date`),
  `proc/super` (start order, restart and quarantine, log lines and their budget; the native program a
  skeleton until NS-4a), and `fuzz/` (three targets). `app.toml` makes this folder an app, so the
  note above about pinning no longer holds for this branch. No outside crate yet: `third_party/` and
  its `deny.toml` come with the first vendored crate (MVP.6).
* 2026-12-11, the MVP's second piece (d11f, same branch): `lib/bundle`, `lib/ring` (fgring),
  `lib/proto` (the control messages, the TLS boundary's included), `proc/heap`, `proc/files`,
  `proc/http`, and `fg-super`'s self-test; `app.toml`'s `[[test]] start` runs it under `max`
  (Ferrix's NS-10a `test-app`): a bundle built in memory and checked by its digest, nine checks
  through `fg-http`'s and `fg-files`' code. No network yet: NS-4a and NS-6a.
* 2026-12-11, the third piece (d11f, same branch): `lib/fgconf` (the TOML reader and the MVP's plan,
  validated whole), `proc/shm` and fgring's `Shared` (rings over VMOs as atomic words), and
  `tools/bundle` (the host's bundle builder). Found under `max`: a shell-started program's two
  mappings of one VMO did not share their pages (`d11f-p5-start-2`); the `start` row reports that
  check and does not count it, and the question is the platform's.
* 2026-12-11, the fifth piece (d11f, apps branch `wip/d11f-ferrgate-mvp2`): one request served end to
  end under `max` by separate processes. `fg-net`, `fg-http` and `fg-files` are each a unit row of one
  service (Ferrix's NS-4a), restarted whole when any ends, which is the MVP's supervision (the
  coordinator's ruling: under `max` `fg-super` cannot spawn children, PROCESS_CREATE being compiled
  out); their fgrings are made by each reader and exchanged over the units' channel links. Until NS-6a
  steers ports, a test client unit with its own `ferrix-net` stack stands in for `netd` on `fg-net`'s
  `wire` link, and the address is a fixed test lease. The app test `serve` runs it through Ferrix's
  test-app `rows` hook (`wip/d11f-test-app-rows`, test images only).
* 2026-12-11, the sixth piece (d11f, same branch): HTTPS by separate processes under `max`. `fg-tls`
  (`proc/tls-unit`) is d11t's `TlsConnection` as the child skeleton's `Stage` between `fg-net`'s
  `cipher` link (`Accepted` in) and `fg-http`'s `plain` link (`Opened` with `tls`, ALPN and SNI out),
  `X25519MLKEM768` alone; its CertificateVerify is signed by the key holder, its own unit on the
  `keys` link, here a test image (`tests/keys-unit`) with the host tests' public test key in a test
  TPM until Ferrix's NS-13 key store exists. A test client unit offering `X25519MLKEM768` alone, the
  test leaf pinned, GETs the bundle's page; one offering classical X25519 alone is refused. The app
  test `https` runs the six units (`tests/tls.rows.toml`).
* 2026-12-11, the seventh piece (d11f, same branch): the reverse proxy in the service. `fg-http` hands
  a request for the proxied route (`/app/`) to `fg-proxy` (`proc/proxy-unit`) on their channel: the
  client's peer and the request's head written again from `fg-http`'s canonical reading, never the
  client's bytes; `fg-proxy` reads it again with the strict parser and answers with the client's
  whole response, made by d11t's `ferrgate-proxy`. `fg-proxy` has no socket: it asks `fg-net` for
  each upstream connection with `Connect` on its `sock` link, and `fg-net` opens it only to the
  plan's upstreams, on an uplink with a fixed address until netd routes outbound connections. In
  the MVP `fg-http` waits for each proxied answer as it waits for `fg-files`, and `fg-proxy` closes
  each upstream connection after its request; a body on the proxied route is 413 until the channel
  carries one. The app test `proxy-https` runs eight units (`tests/proxy.rows.toml`).
* 2026-12-24, live figures: a unit with a `facts-NAME` link says its own counts on it once a second
  (`proc/unit`'s `facts`: its job's memory, how long it has run, its counters), and `fg-status`
  (`proc/status-unit`) answers a proxied route with them as JSON, on `fg-http`'s `proxy` link in
  `fg-proxy`'s place. It has no other link, and a unit without a `facts-` link says nothing.
  `deploy/oci` uses it, and shows the third key holder beside the TPM's and the BIOS lab's: Oracle's
  vault, asked for each signature by a unit with a `net` end of its own.
* `Date` (RFC 9110 §6.6.1): an origin server without a clock it can trust to be reasonably accurate
  must not send `Date`. Until Ferrix's NS-11a a unit's realtime read was refused under `max`
  (d11f-https-2). Since it, `CLOCK_READ` 1 answers the kernel's wall clock in whole seconds: the
  RTC's time at boot, never corrected, which the customer counts as reasonably accurate for `Date`
  (2026-12-12). `fg-http` and `fg-proxy` write their responses with its date (`ferrgate_unit::
  wall_seconds`), and with `HttpDate::NO_CLOCK`, no `Date`, wherever the kernel refuses it. Nothing
  else reads it (ledger 12243 W8): fg-tls gives TLS no time of day, as before.
* 2026-12-11, the eighth piece (d11f, same branch): the units start from the configuration. Each test
  hands its `fgconf` file (`tests/*.fgconf.toml`) as a sealed data file (Ferrix's NS-4a handed files,
  kind `data`) to the units that read it, declared in its rows file until NS-5a's manifest carries
  it; each unit reads and validates it whole at its start (`proc/unit`'s `config`) and does not start
  on any problem, each said on the log. `fg-net` takes its listeners and upstreams from it, `fg-files`
  opens its bundle only by the static service's digest, `fg-http` its routers and `hidden`, and
  `fg-proxy` its upstream. A listener on a port the image does not steer (80 and 443 until NS-6a's
  grant) and a private key written inline are refused.
* 2026-12-11, the ninth piece (d11f, same branch): the rest of the MVP's configuration. `fg-tls` serves
  the plan's first certificate's hosts with the chain in a public file handed after the configuration
  (no secret, no digest in the row; NS-13's T5). `fg-http` follows the plan's routers (ROUTING.md
  §2): host (exact or one wildcard label) and path prefix in the plan's order; no router is 404; on a
  TLS connection a Host that is not the handshake's SNI is 421. A cleartext listener with
  `redirect_to_https` answers a routed host 308 to https on that host, never on an unchecked one. The
  MVP's middlewares (PHASES.md §2.1) are in: `strip_prefix` before the target and `headers` on its
  responses; the `redirect` service is a target. `fg-http` reads fg-tls's `plain` link and a cleartext
  listener's `clear` link from fg-net (link names are unique within an app). The other middlewares of ROUTING.md §4 are after the MVP.
* 2026-12-12, HTTP/2 and HTTP/3 prepared (d12h, apps branch `wip/d12h-h2-groundwork`, not
  pinned): `fg-http`'s protocol-neutral exchange and proxied requests by stream, the protocols in
  the configuration behind a serving gate, ALPN `h2`, `lib/hpack`, `lib/http2`'s frame layer,
  QUIC's header protection and rustls's QUIC suites over provider A, datagram records in fgring.
  What is left for A3 and A8, and Ferrix's DF gap, are PHASES.md §2.3.
