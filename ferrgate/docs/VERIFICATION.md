# ferrgate: verification plan

Part of the ferrgate design ([DESIGN.md](DESIGN.md)). Design only. The plan follows the
tree's habits (`docs/CONVENTIONS.md`, `AGENTS.md`): every countermeasure has a check, every check
a negative control that is shown to fire through `gate.sh control`, rows run through `gate.sh`
and named with their logs in the commit that lands them. ferrgate is QM, so none of this is item
evidence; it is held to the same shape because that is what makes a failure visible.

## 1. Layers

| Layer | What | Where it runs |
|---|---|---|
| Unit and host tests | every crate under `ferrgate/lib/` and `ferrgate/crypto/` | `cargo test` on the host, Miri for every crate without `unsafe` (all of ferrgate's own) |
| Property tests | §2.2 | host |
| Fuzzing | §2.1 | the gate host's nightly campaigns, the fuzz warden's (AGENTS.md); short runs in `check` |
| Model checks | small state machines (HTTP/2 stream states, QUIC stream states, the reload protocol) with Kani where the bound is small | host, `docs/certification/TOOLS.md`'s Kani |
| App tests (QEMU) | §3 | `gate.sh` through Ferrix's app-test hook, `--kernel-profile max`, x86-64 KVM and AArch64 |
| Interop and conformance | §5 | the gate host, against a guest through xtask's gateway |
| Benchmarks | §6 | an idle gate host, then the N150 |

## 2. Host-side

### 2.1 Fuzz targets

One target per parser and per interface a less trusted party reaches, in `ferrgate/fuzz/` (a
cargo-fuzz workspace of the app's, found by discovery and run by the fuzz warden beside Ferrix's
46 targets in `src/tests/fuzz`: NATIVE-SERVICES §10, NS-10), each with a seed corpus kept small and out
of the repository (Ferrix's AGENTS.md, the warden's rule):

| Target | Drives |
|---|---|
| `fg_h1_request`, `fg_h1_response` | the HTTP/1.1 parser, both directions, with every limit at its default and at its ceiling |
| `fg_h1_roundtrip` | parse, re-serialise for the upstream, parse again: the two parsed values must be equal (a smuggling oracle) |
| `fg_hpack`, `fg_qpack` | decoders, with the header-list counting |
| `fg_h2_connection`, `fg_h3_connection` | a whole server connection's state machine from a frame stream, with the flood budgets |
| `fg_quic_packet`, `fg_quic_connection` | packet parsing, then a connection from a datagram stream (with a test crypto provider that does no encryption, so the fuzzer reaches the state machine) |
| `fg_ws_frames`, `fg_wt_capsules` | WebSocket frames, WebTransport capsules and stream headers |
| `fg_path` | the path rules: the output never holds `.`/`..` or an empty segment, and decoding once is idempotent |
| `fg_route` | random configurations and requests: the compiled matcher equals a naive reference matcher |
| `fg_toml`, `fg_config` | the TOML parser, then the whole validator (never a panic; errors are values) |
| `fg_plan` | the plan's binary reader, as every process reads it |
| `fg_proto_<pair>` | each `ferrgate-proto` message set, from each side |
| `fg_tls_server` | rustls with ferrgate's provider and policy, fed ClientHellos and records |
| `fg_hello_peek` | `fg-tls`'s own bounded ClientHello reader for SNI and size |
| `fg_keys_requests` | `fg-keys`'s request parser and its JWS header reader |
| `fg_acme_json`, `fg_dns` | `fg-acme`'s JSON and DNS answers |
| `fg_bundle` | the site bundle reader |

### 2.2 Properties

* **Chunking independence**: for every parser, every split of an input into chunks gives the same
  events and the same verdict (`PROTOCOLS.md` §1 rule 2).
* **Smuggling**: for any accepted HTTP/1.1 request, the upstream serialisation parses to the same
  request, and its framing is unambiguous under RFC 9112 §6.3 read the lenient way too (a second,
  deliberately lenient reference parser in the tests stands for a lax upstream: if it reads the
  serialisation differently from ferrgate, the test fails).
* **Bounds**: memory a connection holds never exceeds its computed budget, for random inputs at
  the configured limits (an allocator in the tests that counts per arena).
* **Path containment**: the static resolver, on a model file tree with symbolic links, never
  names a node outside the root, for any input.
* **Plan round trip**: compile, write, read gives the same plan; a mutated plan is refused by the
  reader's checks or is equal in meaning.
* **Validator and host tool agree**: `ferrgate-check` and `fg-config`'s code path give the same
  verdict on every corpus file (they are one crate; the property keeps them one).

### 2.3 Crypto

* Known-answer tests for every primitive in both providers, from the RFCs (RFC 7748 X25519, RFC
  8032 Ed25519, RFC 8439 ChaCha20-Poly1305, RFC 5869 HKDF, RFC 4231 HMAC) and NIST's (FIPS 203 ML-KEM,
  SP 800-38D GCM, FIPS 186-5 ECDSA, Wycheproof's sets *(from memory: Project Wycheproof's vectors
  cover ECDSA, X25519, AEADs and more)*).
* **Differential**: every operation through provider A and provider B on random inputs, equal
  outputs (cross mode, `TLS.md` §3.1).
* The hybrid group against the draft's vectors.
* rustls with each provider against rustls with its own reference provider in a host test (the
  pattern `lode-net` uses, with `ring` as a test-only dependency).
* Constant-time: `dudect`-style timing tests of signing and decapsulation on the gate host, as an
  indication only (no claim).

### 2.4 The key holder

Every refusal of `TLS.md` §5.2-§5.3 is a host test: a server key asked for a JWS, a CSR built for
names not on the client's list, an over-long transcript hash, a client asking for another client's
key, a rate limit. `fg-keys` is fuzzed (`fg_keys_requests`) and run under Miri.

### 2.5 Secrets never logged

A property over generated requests with a marker string in every header, cookie, query value and
body: no access, security or operations record carries the marker (`LOGS-AND-LODE.md` §3).

## 3. App tests (QEMU)

ferrgate's QEMU rows are **app tests**: `[[test]]` entries in its `app.toml` (MANIFEST.md), run by
Ferrix's generic hook (`docs/microkernel/NATIVE-SERVICES.md` §10, NS-10), `cargo xtask test-app
--app ferrgate --test NAME --kernel-profile max` and the same through `gate.sh`, each booting a
`max` image that carries ferrgate with its manifest granted, x86-64 under KVM and AArch64 (the
claim architecture of `max`). No row in Ferrix names them; Ferrix's generic gate-table row runs
every app's tests at each `apps` pin bump. Their host-side drivers (`ferrgate/tests/*.sh`) use host
tools by name from Ferrix's registry (curl, Pebble, h2spec, browsers):

| Test | Shows |
|---|---|
| `start` | the manager starts `fg-keys` and ferrgate; every child READY; each child's handle table read by a test image of it and compared with `PROCESSES.md` §4.1 (the shape of `test-first-processes`) |
| `static` | files served over HTTP/1.1 and HTTPS from a bundle and from a `btrfsd` mount; ranges, conditionals, precompressed variants; `..`, encoded separators, symlinks refused with their reason codes |
| `tls` | the profile: TLS 1.2 refused, X25519MLKEM768 negotiated, classical refused under `required`, strict SNI, ALPN; mTLS with a CRL |
| `proxy` | to upstreams on the host: balancing, health, retries, circuit, forwarded headers stripped and set, upstream TLS verification failing on a wrong CA |
| `h2`, `-h3` | HTTP/2 and HTTP/3 requests; the flood budgets (Rapid Reset, CONTINUATION, PING) close the connection; QUIC Retry |
| `ws`, `-wt` | WebSocket over HTTP/1.1, HTTP/2 and HTTP/3; WebTransport over HTTP/3 and HTTP/2 to a `wt-h2` upstream; `Origin` refusals |
| `acme` | Pebble on the host: account, HTTP-01, TLS-ALPN-01, issuance, renewal, a reload with the new chain |
| `reload` | a good reload under load with no failed request; a bad file and a refused plan change nothing; last-good at start |
| `limits` | slowloris, slow body, header floods, connection floods per address, body caps; ferrgate stays within its budgets (the kernel's job counters read back) |
| `isolation` | **compromise simulations**: test images of `fg-http`, `fg-tls` and `fg-proxy` that, once started in a child's place, try what THREAT-MODEL §6 says they cannot (open a file outside their routes, ask `fg-keys` for a CSR, connect to an address outside the plan, reach another group's `fg-http`): every attempt refused, and the refusal in `lode` |
| `restart` | each child killed in turn: the documented cost and nothing more (`PROCESSES.md` §5.2); quarantine after five crashes |

Each test's negative controls (§4) are `[[test.control]]` patches in this folder, run through
`gate.sh control` (NS-10b's `--app-patch`; in the MVP, a control is a patch on a branch of this
repository run through `test-app` and cited by its tag, NS-10a). `lode` under `max` is Ferrix's own rows' business
(`docs/microkernel/LODE-USER-KERNEL.md` §10), not ferrgate's.

## 4. Controls

Each countermeasure gets a control: the defence removed or weakened in a throw-away patch, the row
run, the test must fail. The list grows with each phase; the first ones:

| Control | Test that must fail |
|---|---|
| bare-LF acceptance turned on | `static` (a smuggling case) |
| CL+TE accepted, TE wins | the same |
| `..` resolved instead of refused | `static` |
| symlinks followed | `static` |
| `fg-keys` signing a CSR for a `tls13-server` client | `isolation` |
| `fg-net` allowing any destination | `isolation` |
| CONTINUATION counted only at `END_HEADERS` | `h2` |
| Rapid Reset budget removed | `h2` |
| a refused plan committed anyway | `reload` |
| upstream TLS verification skipped | `proxy` |
| a secret header logged | the §2.5 property and `proxy`'s log check |
| `X25519` accepted under `required` | `tls` |

## 5. Interoperability and conformance

Run on the gate host against a ferrgate guest through xtask's gateway (as `test-log-remote` reaches
`lode-receive`), pinned versions recorded with each run:

| Tool | Checks |
|---|---|
| `curl` (HTTP/1.1, HTTP/2, HTTP/3) | ordinary use |
| Chromium and Firefox, headless | HTTP/2, HTTP/3 with Alt-Svc, WebSockets, WebTransport (the browsers' own WebTransport versions are D-12's input) |
| `h2spec` | RFC 9113 and RFC 7541 conformance |
| `h3spec` *(from memory: a QUIC and HTTP/3 error-handling conformance tool)* | RFC 9000 and RFC 9114 error handling |
| QUIC interop runner's test cases *(from memory)* | handshake, Retry, resumption off, loss |
| tlsfuzzer, TLS-Anvil | TLS 1.3 conformance and state-machine probing against `fg-tls` |
| `testssl.sh` | what a scanner sees: versions, suites, groups, headers |
| Autobahn TestSuite | RFC 6455 conformance (WebSockets) |
| request smuggling suites (HTTP Garden's differential approach and similar, *from memory*) | ferrgate against itself and common upstreams |
| Pebble | ACME |

## 6. Benchmarks

On an idle gate host (the performance watch's rule: measure only on an idle host, record the load)
and later on the N150, `--kernel-profile max`, release images:

* handshakes per second (full handshakes, X25519MLKEM768, P-384), by provider;
* requests per second and latency percentiles for a small static file over HTTP/1.1, HTTP/2,
  HTTP/3 (`h2load`, `oha` or similar);
* proxied requests per second to a host upstream;
* memory per idle connection, per HTTP/2 stream, per QUIC connection, against the estimates of
  `PROCESSES.md` §6.1, which the budget formulas are then corrected to;
* the cost of process isolation: the same static benchmark with `fg-tls` and `fg-http` fused into
  one test process (a measurement build, never shipped), so the price of each boundary is a number.

No target is promised before these exist; the first figures go into `PHASES.md`'s record of each
phase.

### HTTP/2 candidate checks

Run `cargo test --locked --offline -p ferrgate-http --lib h2_curl -- --ignored` with
an HTTP/2 curl that supports overriding `:scheme`. The client uses loopback after the TLS
boundary. The regular library tests exercise window stalls, fragmented headers, concurrent
proxy responses, late replies after reset, trailer completion, timeouts and flood budgets.

h2spec runs at the same boundary (`tests/h2spec.sh` says how): 147 of 147 cases on 2026-12-25.

For a guest, use a disposable worktree. Add `protocols = ["http1", "h2"]` to the TLS listener in
`tests/browser.fgconf.toml` and select `tests/h2.sh` as the browser row's host script.
From Ferrix run `cargo xtask test-app --app ferrgate --test browser --kernel-profile max`.
The script verifies the local test CA, HTTP/2 GET and HEAD, Date, a second request on the
same connection and an identical page over HTTP/1.1. Discard the fixture changes after the
run. The shipped plans stay on HTTP/1.1. This does not cover the complete set of controls in §4.

## HTTP/3 over QUIC v1

The two tests use different clients. Both use a test P-384 certificate and
X25519MLKEM768. Neither opens a public listener.

From the Ferrgate workspace, with a C compiler and OpenSSL 3.5 development files
including QUIC, run the opt-in interop test.

```sh
cargo test --locked --offline -p ferrgate-quic-unit --lib interop -- --ignored --nocapture
```

OpenSSL checks the test CA, hostname and ALPN over loopback UDP. It writes GET
then HEAD on separate streams. The host checks both status codes, the Date,
the exact sealed index, the empty HEAD body, Retry and replay suppression.
The C peer is test-only. It is never linked into Ferrgate.

From Ferrix with native std and UDP DF support, run the guest row.

```sh
cargo xtask test-app --app ferrgate --test h3 --arch x86_64 --kernel-profile max --accel kvm --smp 2 --memory 1024
```

The test client owns one Ethernet endpoint and fg-net the other. The client
checks the Retry tag, pins the leaf, checks h3 and the hybrid group, and requires
a complete HTTP/3 200 response matching the bundled index byte for byte.
fg-quic joins the datagram rings and uses separate signing and file channels.
Only the private wire can admit the test UDP plan in fg-net. The standard
max image also starts linuxd and uses a shell to time the test. This row
does not establish Linux-free boot, netd forwarding or public interoperability.
