# ferrgate: goals, non-goals and the threat model

Part of the ferrgate design ([DESIGN.md](DESIGN.md)). Design only: nothing here is
built. Read against `develop` 3042e1065 (2026-12-10).

## 1. Goals

ferrgate is Ferrix's web server for the `max` profile. In order of priority:

1. **A break of one part yields as little as possible.** A memory-safety bug, a logic bug in a
   parser, or a vulnerability published in a vetted library is assumed to happen. What it gives
   the attacker is bounded by the process it happens in, and that process holds only the handles
   its job needs (`PROCESSES.md`). No process that parses bytes from the network holds a private
   key, a file-system channel, or authority over another process.
2. **Strict, bounded protocol handling.** Every parser rejects ambiguity instead of repairing it,
   every allocation an attacker can influence has a cap stated in configuration, and every phase
   of a connection has a timeout (`PROTOCOLS.md`).
3. **The four roles**: a static file server, a reverse proxy with load balancing, dynamic,
   rule-based routing in the manner Traefik describes routers, middlewares and services, and a TLS
   terminator; over HTTP/1.1, HTTP/2, HTTP/3, WebSockets and WebTransport.
4. **Configuration that cannot half-apply.** One declarative TOML file, validated whole before
   anything uses it, applied atomically, and a bad file never replaces a good one (`CONFIG.md`).
5. **Native on the `max` profile**: Ferrix's native ABI, no `linuxd` in any request's path, under
   `personality=user`, `fs=server`, `kernel_memory=retyped` and `schedule=windows`.
6. **Observable without leaking**: structured access logs through `lode`, Prometheus metrics,
   and a list of what is never logged (`LOGS-AND-LODE.md`).
7. **Fast enough to be used.** Throughput comes after the six above. The targets are stated as
   measurements to take in `VERIFICATION.md` §6, not as promises.

## 2. Non-goals

* **Not a certified item.** ferrgate is QM: it carries no SC 4 / DAL claim, it is not in
  `certification-item.json`'s rings, and no safety partition may depend on it (an assumption of
  use, the shape of M8's AoU-46 for `netd`). It is built to the item's habits (fallible
  allocation, bounded loops, host tests, fuzzing, negative controls) because that is what makes
  it safe to expose, not to claim a level. Whether it should ever carry a claim is a customer
  decision (`PHASES.md`, D-21).
* **No admin API, no service-registry provider** (Kubernetes, Consul, Docker labels) in this
  design. "Dynamic routing" here means Traefik's rule-based model, reloaded from the file
  without a restart. A provider that feeds routes from elsewhere is a possible later phase, and
  `PHASES.md` says what it would cost.
* **No forward proxy, no `CONNECT` tunnelling** for arbitrary destinations: ferrgate is a reverse
  proxy. Extended `CONNECT` (RFC 8441, RFC 9220) exists only for WebSockets and WebTransport to a
  configured route.
* **No server push** (HTTP/2's is deprecated in practice and absent from HTTP/3 clients that
  matter), **no 0-RTT**, **no TLS below 1.3**, **no HTTP/0.9**.
* **No scripting or embedded language** (no njs, Lua or WASM plug-ins). Every behaviour is a
  configured rule over a fixed vocabulary, which is what lets the configuration be validated in
  full.
* **No CGI, FastCGI, uWSGI or SCGI** in this design. Proxying is HTTP (and the native upstream of
  `ROUTING.md` §6 in a later phase).
* **Not a defence against volumetric DDoS** beyond the link: a flood that fills the wire is the
  network's problem. ferrgate's limits keep a flood that reaches it from exhausting memory, time
  or other clients' shares.

## 3. Assets

| # | Asset | Why it matters |
|---|---|---|
| A1 | **TLS private keys** (server certificates, upstream client certificates) | Their theft lets an attacker impersonate the site for the certificate's lifetime, and, for a key reused elsewhere, more |
| A2 | **The ACME account key** | Lets an attacker issue, revoke and deactivate in the operator's name |
| A3 | **Traffic in the clear** after TLS, and the traffic keys of live connections | The users' data |
| A4 | **Credentials ferrgate checks**: password hashes for basic auth, bearer-token verification keys, client-certificate trust anchors | Their theft enables offline guessing or forgery; their *replacement* opens every protected route |
| A5 | **Content**: the static files' integrity and the cache's | A changed file or a poisoned cache entry serves an attacker's bytes to every visitor |
| A6 | **The configuration's integrity** | It decides routes, auth and limits; changing it is changing everything |
| A7 | **Availability** of each route, and fairness between clients and between routes | The service itself |
| A8 | **Logs and metrics**: complete, and without secrets | Forensics depend on them, and a log with a session cookie in it is a credential store |
| A9 | **The rest of the machine**: `linuxd`'s partition, `lode`, `btrfsd`, `netd`, the safety partitions | ferrgate must not become the way into them |

## 4. Attackers

| # | Attacker | Can | Wants |
|---|---|---|---|
| T1 | **Remote, unauthenticated client** | Send any bytes to any listener, at any rate the link allows, from many addresses; complete or abandon handshakes; open many connections | Code execution, A1-A5, denial of service, request smuggling into upstreams, cache poisoning |
| T2 | **Authenticated client** (holds a password, token or client certificate for some route) | T1, plus reach routes behind auth | Other users' data, other routes, escalation from one route to another |
| T3 | **Hostile upstream** (a backend ferrgate proxies to, compromised or malicious) | Send any response bytes, hold connections open, answer slowly, lie in headers | Response splitting and desync into other clients' responses, cache poisoning, memory exhaustion of the proxy, reading other upstreams' traffic |
| T4 | **On-path network attacker** | Read, record, drop, reorder and inject packets between clients and the machine, and between the machine and upstreams or the ACME CA | Decrypt now or later (harvest now, decrypt later), downgrade, impersonate upstreams or the CA |
| T5 | **Lying infrastructure**: DNS answers, the ACME CA's responses as seen by a T4, a mirrored CRL | Return wrong addresses, wrong certificates, oversized or malformed documents | Make ferrgate proxy to the attacker, issue to the attacker, or crash the ACME process |
| T6 | **A co-tenant**: the owner of one route on a multi-site ferrgate, with control of that route's upstream (T3 for their own route) and of their own content | Everything T3 can for their route | Reach another route's traffic, keys or cache entries |
| T7 | **A compromised program in the Linux partition** on the same machine (`linuxd` is QM) | Any native call a Linux program may make, its own network stack on the shared wire, its own files | Reach ferrgate's keys, its traffic, its configuration, or take its ports |
| T8 | **The operator by mistake** | Write any configuration | (no intent) a configuration that opens what it meant to close, or that a reload half-applies |
| T9 | **Supply chain** | A compromised release of a crate ferrgate vendors, or a bug published in one | Code in ferrgate's processes |

The operator acting on purpose, the kernel, the partition manager, `devmgr`, `netd`, `btrfsd` and
the hardware are trusted (§7).

## 5. Trust boundaries

```text
             untrusted                    ferrgate's job (QM, partition 1)                       trusted
  ┌───────────────────────┐  wire  ┌──────────────────────────────────────────────────────┐
  │ T1/T2 clients, T4      │◄─────►│ netd ─ring─► fg-net ─fgring─► fg-tls[g] ─fgring─►    │
  │ T3/T6 upstreams        │       │   (steers)    (TCP/UDP/IP)    fg-quic[g]   fg-http[g] │
  │ T5 DNS, ACME CA        │       │                  ▲  ▲            │  ▲         │  │  │  │
  └───────────────────────┘       │                  │  └── fg-proxy ◄┼──┼─────────┘  │  │  │
                                   │                  └──── fg-acme   │  │   fg-files ◄┘  │  │
                                   │                          │     sign │   fg-auth  ◄───┘  │
                                   │                          └──► fg-keys ◄┘  fg-cache       │
                                   │  fg-super (supervisor)  fg-config  fg-metrics            │
                                   └──────────────────────────────────────────────────────────┘
  linuxd's partition (QM, T7): shares the wire through netd, never ferrgate's channels.
  lode, btrfsd, the partition manager, the kernel: trusted, reached by channels the starter hands in.
```

The boundaries that matter, each a process boundary on the kernel's handles:

* **B1, the wire.** Everything from the network is hostile. Raw frames end in `fg-net`, which
  sees TLS and QUIC ciphertext only (plaintext only on a listener configured without TLS, and on
  an upstream configured without TLS).
* **B2, ciphertext to plaintext.** `fg-tls` and `fg-quic` hold traffic keys and turn records into
  byte streams. They hold no private key: a signature is asked of `fg-keys`, for one purpose
  (`TLS.md` §5).
* **B3, plaintext to meaning.** `fg-http` parses requests and decides routes. It holds no key, no
  file channel and no network handle; it reaches files, upstreams, credentials and the cache by
  asking the processes that hold them, each of which checks the request against the plan.
* **B4, the upstream side.** `fg-proxy` holds outbound connections to configured upstreams only;
  `fg-net` refuses it any other destination.
* **B5, secrets at rest.** `fg-keys` holds private keys and answers only constrained signing
  requests; `fg-auth` holds credential verifiers and answers yes or no.
* **B6, the configuration.** `fg-config` parses the file and produces a plan; `fg-super` accepts
  only a plan that `fg-config` validated, and each process checks its own part again
  (`CONFIG.md` §5).
* **B7, the rest of the machine.** ferrgate's job holds no handle to `linuxd`, to any safety
  partition, to `devmgr` or to a device. Its handles out are: one ring port from `netd`, its
  `btrfsd` channels (read-only content, its own state volume), its `lode` door, and its
  bootstrap from the manager.

## 6. What a compromise of each process yields

"Compromise" means arbitrary code execution inside the process with every handle it holds.

| Process | Holds | An attacker in it gets | It does not get |
|---|---|---|---|
| `fg-net` | the ring port from `netd`; the socket channels to its clients | every frame on ferrgate's steered ports: TLS and QUIC ciphertext, plaintext on clear listeners and clear upstreams; the ability to drop, delay or inject packets on ferrgate's flows; spoofed frames from the machine's MAC and address, which `netd` forwards as it would `linuxd`'s | any key, any plaintext of a TLS flow, any file, any other partition's frames (`netd` steers only ferrgate's ports to it), `linuxd`'s flows |
| `fg-tls[g]` (one per isolation group, possibly several shards) | traffic keys of its live connections; the certificate chains of its group; a signing channel to `fg-keys` restricted to TLS 1.3 CertificateVerify for its group's keys; byte rings to `fg-net` and `fg-http[g]` | plaintext of the live connections of its group in that shard; the ability to complete handshakes as its group's hosts **while it lives and `fg-keys` serves it** (a signing oracle limited to CertificateVerify, rate-limited and logged) | the private keys; another group's traffic or certificates; signatures for anything but a TLS 1.3 server CertificateVerify (no CSR, no JWS, no TLS 1.2-style signature); files; upstreams |
| `fg-quic[g]` | the same as `fg-tls[g]`, for QUIC; its stateless-reset and Retry token keys | the same, for HTTP/3; forged Retry tokens and stateless resets for its group's connections | as `fg-tls[g]` |
| `fg-http[g]` | rings to its TLS/QUIC peers; request channels to `fg-files`, `fg-proxy`, `fg-auth`, `fg-cache`, `fg-acme`; its group's part of the plan | plaintext of its group's live requests; the ability to ask `fg-files` for any file **its group's routes may serve**, `fg-proxy` for any request **to its group's upstreams**, `fg-auth` for verdicts (rate-limited: an online guessing oracle at the configured rate) | keys; files outside its routes' roots; other groups' upstreams; the credential store; other groups' cache entries |
| `fg-files` | read-only `btrfsd` channels for the configured roots | read access to all configured static roots (all groups); a lie to `fg-http` about content | write access (the channels are read-only at `btrfsd`, `ROUTING.md` §3); anything outside the roots; keys; network |
| `fg-proxy` | outbound socket rights at `fg-net` for the configured upstream addresses; upstream client keys by `fg-keys` (TLS 1.3 client CertificateVerify only); request channels from every `fg-http[g]` | plaintext of all proxied traffic (all groups, unless the operator splits `fg-proxy` per group, `PROCESSES.md` §4.4); connections to configured upstreams | keys; files; arbitrary destinations; listeners |
| `fg-cache` | cached response bodies | read and alter cached responses: **A5 for every cached route** (so caching is off unless a route asks for it, and private responses are never cached) | anything else |
| `fg-auth` | password verifiers (Argon2id), bearer verification keys, its request channels | offline guessing material (Argon2id hashes); the power to say yes to every auth check | TLS keys; content |
| `fg-keys` | every private key; generation; persistent key store channel | **A1 and A2**: this is the asset, which is why it parses almost nothing (`TLS.md` §5), runs no network protocol, and has the smallest interface | traffic plaintext |
| `fg-acme` | outbound socket rights to the CA's addresses and its resolver; JWS signing by `fg-keys` with the account key; challenge tables pushed to `fg-http` and `fg-tls` | the ability to order, revoke and deactivate with the account (A2's power, while it lives, rate-limited); to answer challenges, so to get certificates issued for the configured names | the account key itself; certificate private keys; traffic |
| `fg-config` | read access to the configuration file; the channel to `fg-super` | the power to propose plans; but each process re-checks its part, and the supervisor refuses a plan whose hard invariants fail (`CONFIG.md` §5.3) | any other handle |
| `fg-super` | job handles of every child, the children's sealed images, the plan | **everything above**, by restarting a child with altered handles or a different plan. It parses no network input and no configuration text: its inputs are child exits, plans in a fixed binary schema and its bootstrap | the private keys (`fg-keys` hands them to no one, the supervisor included); the rest of the machine |
| `fg-metrics` | read-only mappings of every process's counter page; its listener's ring | counter values | anything else |

Two consequences shape the design:

* **The signing oracle is the residual risk of B2.** A compromised `fg-tls` can complete
  handshakes as its group's hosts while it runs. Keys never leave `fg-keys`, so the attack ends
  when the process is restarted, the bug fixed, or the rate limit hit; nothing is learnt that
  survives the fix, and no new certificate is needed afterwards. This is the property the
  customer asked for: "a crypto or parser break yields nothing" after the break is closed.
* **`fg-super` and `fg-keys` are the processes to keep small.** Neither reads network bytes or
  configuration text. They are the only two in which a bug is worth more than one shard of one
  group, and the verification plan weights them so (`VERIFICATION.md` §2).

## 7. Assumptions

| # | Assumption | Held by |
|---|---|---|
| AS1 | The kernel enforces handles and rights, address-space isolation, job limits and K12/K16 reservations, and the windows frame | the item's own evidence (`docs/certification/`) |
| AS2 | The partition manager starts ferrgate's two units from sealed, measured images with exactly the handles of their generated rows (`PROCESSES.md` §2) | BOOT-AUTHORITY, K14, and Ferrix's generic NS-4/NS-5 (rows generated from MANIFEST.md, checked against the platform's policy) |
| AS3 | `netd` delivers to `fg-net` only frames for ferrgate's steered ports, and delivers ferrgate's frames to the wire unchanged | `netd`'s steering table, Ferrix's NS-6, host-tested and fuzzed there (`PROCESSES.md` §3) |
| AS4 | `btrfsd` refuses writes on a read-only channel and any name that leaves a channel's root | Ferrix's NS-7 (`btrfsd` by grant), with its own review |
| AS5 | The kernel's random numbers are seeded on the machine ferrgate runs on, and `fg-keys` can tell when they are not (`TLS.md` §5.4) | `src/kernel/src/random.rs`; Ferrix's NS-3 |
| AS6 | The wall clock is within the skew `TLS.md` §7 states. Under `max`, `runtime_settings=fixed` leaves no way to set the clock at run time (`docs/BUILD-FLAGS.md`, `clock_settime` is a run-time setting), so the clock is the RTC's from boot | Ferrix's NS-11 after its ND-6; ferrgate's D-13 |
| AS7 | The operator's configuration file is theirs (A6): the attack T8 is error, not intent | the deployment |
| AS8 | `lode` stores and shows records; ferrgate's guarantees about logs end at the door | `LOGS-AND-LODE.md` |

## 8. Out of scope

* Physical attacks, cold boot, DMA from a device ferrgate does not hold (the IOMMU's and
  `devmgr`'s job).
* Timing side channels across processors: `max` runs with `smt=off`,
  `partition_speculation=exit` and `program_barrier=switch`. Inside ferrgate, the crypto
  primitives are chosen for constant-time implementations (`TLS.md` §3) and comparisons of
  secrets are constant-time; nothing more is claimed.
* Traffic analysis beyond the record padding of `ROUTING.md` §9.
* The content's own security (an XSS in a site ferrgate serves). The secure headers of
  `SECURITY.md` §2 help the site; they do not fix it.
