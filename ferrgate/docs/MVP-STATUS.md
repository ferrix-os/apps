# ferrgate: MVP status, 2026-12-11

What runs under Ferrix's `max` profile today, the gates that showed it, what is stubbed, and what
remains for the MVP (`PHASES.md` §2.1). Nothing here claims a certified level.

Apps branch `wip/d11f-ferrgate-mvp3`: one line with d11t's deployment `[service]` and test service
files (`wip/d11t-fg-service-4` merged at eae78f9); gated through the main-repo pin branch
`wip/d11f-apps-pin-8` on develop (never landed). Gate logs: `~/.local/share/ferrix/logs/queue/<tag>.log` on nazuna.

## 1. What runs under `max`

Each process is a unit row of one native service (Ferrix's NS-4a), in a job of its own, restarted
with the whole service when any unit ends. Every unit reads its configuration (`fgconf`), handed to
it as a sealed data file, and refuses to start on any problem in it.

| App test (`test-app --kernel-profile max --accel kvm`) | Units | What the client sees |
|---|---|---|
| `serve` | fg-net, fg-http, fg-files, test client | `GET /` over TCP: 200, the bundle's page |
| `https` | fg-net, fg-tls, key holder (test), fg-http, fg-files, TLS test client | HTTPS: a TLS 1.3 handshake with X25519MLKEM768 alone, the CertificateVerify signed by the key holder, then 200 and the bundle's page; a classical-only client refused; a misdirected Host 421; an unrouted name 404; port 80 answers 308 to https |
| `proxy-https` | the `https` units, fg-proxy, a test upstream | `GET /app/hello` over HTTPS, proxied to the upstream as `GET /hello` (`strip_prefix`), ferrgate's forwarding fields alone, the upstream's `Server` and `X-Powered-By` dropped, `x-served-by` set (`headers`); a 3000-byte request body carried up whole, a 40000-byte one refused 413; a second GET on the first's upstream connection (reuse); a fast request answered while a slow one waits (concurrency); three slow ones on at most two upstream connections (the pool's cap); a 200000-byte answer within 900 ms |
| `start` | fg-super's self-test, shell-started | the bundle and fg-http's and fg-files' code in one process |
| `tls`, `proxy` | d11t's self-tests, shell-started | TLS 1.3 and the proxy logic in one process each |

Responses carry no `Date`: a unit has no trusted clock under `max` yet (RFC 9110 §6.6.1). The
site bundle is a sealed data file handed to fg-files, mapped read-only and opened only by the
plan's digest (no bundle is built in). Units sleep on doorbells: a ring's writer sends `Wake` on the
link, and each unit waits on a port armed on all its links (the platform has no user signal on an
object; a channel message and `object_wait_async` are its doorbell), with fg-net's stack timers and
a 1 s ceiling; a GET over HTTPS takes tens of milliseconds (41-92 ms in `d11f-m3-proxy`). A
ring's reader that takes records from a ring too full for the largest record rings its writer
(the room bell). Proxied requests are concurrent: fg-http sends each and goes on, fg-proxy runs
each as a job on the pool (two upstream connections, reused while the upstream allows).

## 2. Gates (the latest passing run of each, and the controls)

On the final pin (link names unique within the app): `d11f-un-serve`, `d11f-un-https-2` and
`d11f-un-proxy` PASSED, `d11f-un-apps` (check-apps), `d11f-un-docs` and `d11f-un-boot` PASSED. The
controls below ran on the pin before it, whose code differs only in the `fg-net` to `fg-http` link's
name.

| Behaviour | Row | Control (FIRED) |
|---|---|---|
| one request end to end, cleartext | `d11f-gp-serve` PASSED | `d11f-e2e-ctl-digest` (fg-files' digest zeroed) |
| HTTPS end to end, hybrid key exchange | `d11f-gp-https-3` PASSED | `d11f-https-ctl-2` (a classical group also offered: the classical client ANSWERED) |
| fg-tls's names and chain from the plan | `d11f-gp-https-3` | `d11f-ctl-names` (config names `other.test`: the client's handshake for ferrgate.test refused) |
| host routing, 421 on SNI/Host mismatch | `d11f-gp-https-3` | `d11f-ctl-421` (the check removed: 404 instead of 421) |
| `redirect_to_https` | `d11f-gp-https-3` | `d11f-ctl-redirect` (config `false`: 404, no redirect) |
| the proxy in the service | `d11f-gp-proxy` PASSED | `d11f-px-ctl` (fg-http's peer trusted: the client's `X-Forwarded-For` went up) |
| `headers` middleware | `d11f-gp-proxy` | `d11f-ctl-headers` (fields not set: `x-served-by MISSING`) |
| `strip_prefix` middleware | `d11f-gp-proxy` | `d11f-ctl-strip` (not stripped: forwarding NOT as sent) |
| configuration from a handed file, steered ports | `d11f-cf-proxy-2` PASSED | `d11f-cf-ctl` (port 8443: every unit refuses the plan at start) |
| no `Date` without a clock | host test | `d11f-date-ctl-2` (host) |
| the bundle as a handed data file | `d11f-m3-serve` PASSED | `d11f-ctl-bundle-2` (a digest the bundle is not: fg-files refuses it) |
| request bodies on the proxied route | `d11f-m3-proxy` PASSED | `d11f-ctl-body` (body not kept: NOT carried), `d11f-ctl-limit` (limit raised: the 40000-byte body is not refused) |
| doorbells | `d11f-m3-https-3` PASSED | `d11f-ctl-bell-2` (fg-net rings no bell: a GET took 1024 ms, past 900 ms) |
| concurrent proxied requests | `d11f-cc-proxy-4` PASSED | `d11f-ctl-apart` (one connection at a time: NOT apart) |
| upstream reuse | `d11f-cc-proxy-4` | `d11f-ctl-reuse` (never reusable: NOT reused) |
| the pool's cap | `d11f-cc-proxy-4` | `d11f-ctl-cap` (cap 8: at most 3 open, NOT capped) |
| the room bell | host test; the big answer in `d11f-cc-proxy-4` | `d11f-ctl-pressed` (host). In the row, removing fg-net's or fg-proxy's room bell did not slow the 200000-byte answer (`d11f-ctl-room`, `-room-2` DID NOT FIRE): fg-net's TCP timers, fg-proxy's 100 ms tick and fg-tls's bells on every move wake the writers too |
| the test-app `rows` hook (main repo, landed at 0173e540e) | `d11f-rows2-check` | `d11f-rows2-ctl-2` (host) |

Host tests (`check-apps`) cover each unit's logic: the fg-net stack end to end with outbound
connections, fg-tls's stage through a full handshake with the key holder, fg-http's routing, the
proxy channel against hostile messages, fgconf's schema and refusals.

## 3. Stubbed until the platform has it

| Stub | Stands in for | Until |
|---|---|---|
| a test client unit with its own `ferrix-net` stack on fg-net's `wire` link | netd's steered port and the real network | NS-6a |
| a fixed address (10.0.2.15/24) | netd's DHCP lease (`ADDRESS`) | NS-6a |
| an `uplink` wire with a fixed address, a test upstream unit on it | netd routing fg-proxy's outbound connections | NS-6a |
| steered ports 80 and 443 and a 32 MiB promise, fixed in `proc/unit` | the image's grants | NS-6a, NS-5a |
| the key holder with the host tests' public test key in a test TPM (`fg-keys-test`), in the `https` and `proxy-https` tests only | a chain issued for `fg-keys`'s own TPM-sealed key, which the deployment's `[service]` now runs (`keys-tpm` test) | a CA's certificate for the printed request |
| the test certificate chain as a public handed file | a deployment's chain | NS-5a's data images |
| test service files (d11t) beside the deployment `[service]` | a test's own service in its image | NS-5a, landing |
| no `Date` | a trusted realtime clock for units | the platform (raised by the coordinator) |

## 4. What remains for the MVP

* NS-5a's test service files landing (d11t).
* netd (NS-6a): steered ports, DHCP, outbound routing in place of the test wire, lease and uplink.
* The TPM-sealed key: `fg-keys` (`proc/keys-unit`) is the deployment's key holder, its key generated
  and sealed in TPM slot 0 at the first start and unsealed after (app test `keys-tpm`, once
  test-app images carry a TPM). Left: Ferrix's TPM rows landing on develop, and a chain for its key.
* A deployment's configuration, chain and bundle in place of the test ones.
* Request bodies are buffered whole up to 32 KiB, not streamed; one answer's messages are written
  to fg-http together.
* ACME, HTTP/2 and the other phase-2 items of `PHASES.md` are after the MVP, as are the middlewares
  of `ROUTING.md` §4 beyond `headers`, `strip_prefix` and `redirect`.
* Platform quirk to carry into netd's work: ferrix-net reports a SYN_SENT socket readable and its
  `recv` answers 0 bytes before the handshake ends (`d11f-px-row-2`).

## 5. Findings

### FG-F1: fg-net ended on a 2 MiB allocation, and the service stayed down (2026-12-11)

* **Seen.** On the N150 (d11z, `mk-handover/d11z/box/down-pstore.txt`), fg-net panicked with
  `memory allocation of 2097152 bytes failed`, exit 101:
  * first after some 85 TLS connections through the WireGuard relay;
  * then twice more, each time after a single connection, once the service had restarted.
  * partmgr then logged `service ferrgate stays down: no restart left`.
* **Cause.** Each connection's bytes from fg-tls or fg-http that were waiting for TCP
  (`Flow.to_network`) were held in one `Vec`:
  * nothing bounded it, and fg-net filled it from the ring whether or not the client read;
  * `ferrgate-heap` serves nothing larger than its largest class, 1 MiB. A `Vec` doubling past
    1 MiB asks for exactly 2 MiB and fails whatever the unit's limit.
  * A client that asks and reads nothing, or a path that stalls TCP's send queue while answers keep
    coming, reaches that size on one connection.
* **Fix.** fg-net's `Outbox` holds those bytes in pieces of 16 KiB, filled in order:
  * a piece is exactly one heap class, so no allocation is larger and the heap held is counted
    exactly;
  * each connection's pieces hold at most `MOST_UNSENT` (1 MiB) of the heap, and all connections'
    at most `MOST_UNSENT_ALL` (8 MiB), each taken fallibly;
  * a connection past either bound, or whose room the heap refuses, is reset (fg-tls or fg-http is
    told `Refused`) instead of fg-net ending. A log line, at most one every 10 s, counts the resets.
* **Heap reporting.** fg-net now says its heap's use, high water, bytes taken and refused requests
  (`ferrgate_heap::usage`), when the high water rises by 256 KiB and once a minute.
* **The row.** `soak` (tests/soak.service.toml) runs the demo site with every unit at its 32 MiB
  limit. The client:
  * asks on 1000 connections one after another;
  * holds 20 idle connections;
  * cuts 20 handshakes part-way;
  * opens 140 connections, 14 at a time, that each pipeline 1000 requests and read nothing.
  The row passes only if every GET is answered 200 and the service never restarts.
* **Left.** A connection's answer is still bounded by `MOST_UNSENT`, not flow-controlled:
  * an answer larger than 1 MiB to a client slower than fg-http writes is reset, where flow control
    would only slow it;
  * before the fix, such an answer ended fg-net;
  * flow control across fg-http, fg-tls and fg-net, as credits on the rings, is owed.
  * Allocations elsewhere in the units still panic when they fail. `Outbox` is the path that grew
    with a client's behaviour.
