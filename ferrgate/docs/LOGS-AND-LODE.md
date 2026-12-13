# ferrgate: logs, metrics, and `lode` under `max`

Part of the ferrgate design ([DESIGN.md](DESIGN.md)). Design only. §6 summarises how
`lode` runs under `max`, a generic platform item of Ferrix's (NS-1) that the customer asked to solve
first.

For the Linux-free live image, see [the BIOS integration guide](LODE-BIOS.md).

## 0. In the MVP

Until Ferrix's NS-1 brings `lode` under a user kernel (after the MVP), ferrgate's processes send
their records to `fg-super` on their control channels, and `fg-super` alone writes them as
structured lines (`key=value`, the fields of §2) through the kernel debug log's `WRITE` handle, under
the per-service bound Ferrix's NS-12 puts on it (ledger 11576 M1: one service cannot push the kernel's
own lines out of the 128 KiB ring). At that bound (proposed 2 KiB a second) the MVP writes every
security event (§4's per-reason summaries) and a sampled access summary, never anything of §3. The
lines are read where the kernel's console goes (QEMU's serial capture; the N150's serial line). The
record schema is the same as with `lode`, so the switch in step A1 is a transport change.

## 1. What ferrgate writes

Every ferrgate process writes records to `lode` on its own channel (§6), in `lode`'s native
record format (`src/lib/log/lode`, LOGGING.md §4): fields, not lines. Three kinds:

| Kind | `MESSAGE_ID` family | Severity | What |
|---|---|---|---|
| **Access** | `ferrgate.access` | info | one record per completed request or stream (§2) |
| **Security** | `ferrgate.security` | notice / warning | each refusal with its reason code: a parser rejection, a limit, a rate limit, an auth failure, a TLS alert sent, a filter match, a key holder refusal, a plan refusal |
| **Operations** | `ferrgate.ops` | as fits | starts, READY, restarts and quarantines, reloads (with every validation error), certificate orders and renewals, health changes, circuit changes, budget pressure |

Before `lode` answers, the supervisor writes its own few lines with `DEBUG_WRITE` on the debug
log's handle, bounded and rate-limited by the kernel (BOOT-AUTHORITY §3).

## 2. The access record

| Field | Value |
|---|---|
| `FG_TIME`, `FG_DURATION_US` | the request's start (realtime) and duration |
| `FG_LISTENER`, `FG_GROUP`, `FG_ROUTER`, `FG_SERVICE`, `FG_UPSTREAM` | names from the plan, and the upstream address chosen |
| `FG_CLIENT` | the trusted client address (`ROUTING.md` §5.2); `FG_PEER` the connection's peer when they differ |
| `FG_PROTOCOL`, `FG_TLS` | `http1`/`h2`/`h3`; the suite and group (`X25519MLKEM768`), so a classical fallback is visible |
| `FG_METHOD`, `FG_HOST`, `FG_PATH` | canonical forms, each truncated at 512 bytes with the truncation marked |
| `FG_QUERY` | per `log.query`: `drop` (default), `redact` (keys kept, values replaced by `-`), or an allow-list of keys whose values are kept |
| `FG_STATUS`, `FG_BYTES_IN`, `FG_BYTES_OUT`, `FG_UPSTREAM_STATUS`, `FG_UPSTREAM_US`, `FG_ATTEMPTS` | |
| `FG_REASON` | the reason code of a refusal (`h1.bare_lf`, `h2.rapid_reset`, `path.dot_segment`, `limit.header_section`, ...), a closed list so a dashboard can count them |
| `FG_AUTH` | `none`, `basic:ok`, `basic:fail`, `bearer:ok`, `cert:<fingerprint prefix>`; never a user name unless `log.users = true` |
| `FG_REQUEST_ID` | a random id, also sent upstream as `X-Request-Id` if configured (an incoming one is kept only from a trusted proxy) |
| `FG_HEADER_<NAME>` | only the request headers on `log.access_headers` (an allow-list; default `user-agent` and `referer`), each truncated |

`lode` keeps fields as bytes and escapes on output (LOGGING.md §9.3); ferrgate additionally
refuses to put a CR, LF or NUL in a field (replaced by `\x..`), so no reader that prints lines can
be given a forged line (log injection).

## 3. What is never logged

No configuration can turn these on:

* `Authorization`, `Proxy-Authorization`, `Cookie`, `Set-Cookie` values, and any header whose name
  the plan marks secret (`log.secret_headers`, default also `x-api-key`, `x-auth-token`);
* request and response bodies, WebSocket messages, WebTransport stream and datagram contents;
* passwords, tokens, JWTs (a JWT's `kid` and `iss` may be logged), key authorisations, ACME nonces;
* private keys, traffic secrets, the TLS key log (there is no `SSLKEYLOGFILE` equivalent: no
  process has the code);
* whole client certificates (a fingerprint and the subject only, by configuration);
* a refused configuration value judged a secret (CONFIG.md §5.1 rule 9): the error names the key,
  never the value.

A host test reads every record type's field list and fails if a field outside the allowed
schema appears; a fuzz property feeds requests with marked secrets in every header and checks no
marker reaches a record (`VERIFICATION.md` §2.5).

## 4. Floods of log records

A flood of bad requests must not become a flood of records. Per reason code, security records
are rate-limited in ferrgate (10 a second per code per process, then one summary record a second
with the count), and access records above `log.sample_over` per second are sampled with the rate
stated in each kept record (`FG_SAMPLE`). `lode`'s own limiter (LOGGING.md §7) is the second
line: ferrgate never waits for `lode`, and counts what it dropped.

## 5. Metrics

* **Format**: the Prometheus text exposition format (version 0.0.4, from memory), served by
  `fg-metrics` through an `fg-http` shard of the `metrics` group on a listener the configuration
  names, which the validator requires to be on an internal address or behind `client_ip_allow`,
  mTLS or a bearer token.
* **Collection**: each process keeps its counters and histograms in a page of its own that
  `fg-metrics` maps read-only; no message per increment. A process's counters restart with it,
  and a `ferrgate_process_starts_total` says so.
* **Families** (names prefixed `ferrgate_`): connections open and total per listener and protocol;
  handshakes by result, suite and group; requests by router, status class and protocol; durations
  as fixed-bucket histograms; bytes in and out; refusals by reason code; rate-limit and
  connection-limit hits; upstream requests, errors, latency, health and circuit state per
  service and upstream; cache hits, misses, size; ACME orders and certificate expiry times (as
  gauges); key holder signatures and refusals per purpose; reload results and the plan generation;
  restarts and quarantines per process; memory in use against budget per process.
* **Cardinality** is bounded by the plan: label values are names from the configuration, status
  classes and reason codes. **Nothing a client chooses is a label value** (no host header, no path,
  no user agent), so a client cannot grow the metrics without bound.

## 6. `lode` under `max`

ferrgate logs through `lode`, and under a user kernel nothing starts `lode` today. The customer
asked for that to be solved first. It is a generic platform item of Ferrix's (NS-1, the
description, `first_rows.rs`, the manager, the kernel, `lode`, init), designed in Ferrix's
`docs/microkernel/LODE-USER-KERNEL.md` for the consultant's review there, and it names no app. In
short:

* **The processor service token does not exist under `max`, by design**: the kernel makes it
  only under `runtime_settings = "live"` and not in the micro shape (`src/kernel/src/main.rs`,
  `init.rs`), by the customer's rule of `docs/CORE-QUARANTINE.md` §4. `lode` starts without it
  (it already can) and core quarantine is off under `max`.
* **The partition manager starts `lode`** from a `log` row, as it starts `btrfsd` (BD.6), first,
  with a `LOG` row of handles: its job, the debug log, a new kernel-log reader, and **doors**:
  channels from `linuxd` (init forwards `ferrix.log` CONNECTs down it), from `devmgr` (drivers,
  `netd`) and from each manager-started row (`btrfsd`, every native service's units), each held by its maker
  across `lode`'s restarts.
* **`lode` itself must become native**: as built it reads `/dev/kmsg` and writes its store through
  Linux calls (`lode/src/sys.rs`), which a native process does not have under a user kernel; it
  needs its native front, the kernel-log reader and a native store.
* **`lode-relay`**, a Linux program in `linuxd`'s partition, takes over `lode`'s Linux front.
* Storage: the RAM tier until `btrfsd` serves `lode` a volume by grant.

**ferrgate's side**: each of its units gets a door end through its row's `log` link, which the
platform gives every unit without asking; the supervisor makes one
channel per child with the door's CONNECT (the directory's existing message), so every ferrgate
record is attributed by the kernel's attested sender (K6), with the child's name beside it as the
supervisor's claim.
