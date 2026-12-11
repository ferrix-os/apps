# ferrgate: MVP status, 2026-12-11

What runs under Ferrix's `max` profile today, the gates that showed it, what is stubbed, and what
remains for the MVP (`PHASES.md` §2.1). Nothing here claims a certified level.

Apps branch `wip/d11f-ferrgate-mvp2`; gated through the main-repo pin branch `wip/d11f-apps-pin-5`
(never landed). Gate logs: `~/.local/share/ferrix/logs/queue/<tag>.log` on nazuna.

## 1. What runs under `max`

Each process is a unit row of one native service (Ferrix's NS-4a), in a job of its own, restarted
with the whole service when any unit ends. Every unit reads its configuration (`fgconf`), handed to
it as a sealed data file, and refuses to start on any problem in it.

| App test (`test-app --kernel-profile max --accel kvm`) | Units | What the client sees |
|---|---|---|
| `serve` | fg-net, fg-http, fg-files, test client | `GET /` over TCP: 200, the bundle's page |
| `https` | fg-net, fg-tls, key holder (test), fg-http, fg-files, TLS test client | HTTPS: a TLS 1.3 handshake with X25519MLKEM768 alone, the CertificateVerify signed by the key holder, then 200 and the bundle's page; a classical-only client refused; a misdirected Host 421; an unrouted name 404; port 80 answers 308 to https |
| `proxy-https` | the `https` units, fg-proxy, a test upstream | `GET /app/hello` over HTTPS, proxied to the upstream as `GET /hello` (`strip_prefix`), ferrgate's forwarding fields alone, the upstream's `Server` and `X-Powered-By` dropped, `x-served-by` set (`headers`) |
| `start` | fg-super's self-test, shell-started | the bundle and fg-http's and fg-files' code in one process |
| `tls`, `proxy` | d11t's self-tests, shell-started | TLS 1.3 and the proxy logic in one process each |

Responses carry no `Date`: a unit has no trusted clock under `max` yet (RFC 9110 §6.6.1).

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
| the site bundle built into fg-files (its digest from the plan) | the bundle as a handed data image | NS-5a |
| test rows through test-app's `rows` hook | the manifest's `[service]` rows | NS-5a (d11t moving them now) |
| no `Date` | a trusted realtime clock for units | the platform (raised by the coordinator) |
| polling with 10 ms idle waits | ring doorbells | after the MVP |

## 4. What remains for the MVP

* The rows from the manifest's `[service]` table instead of the `rows` bridge (d11t, on NS-5a).
* netd (NS-6a): steered ports, DHCP, outbound routing in place of the test wire, lease and uplink.
* The TPM-sealed key: `fg-keys` (`proc/keys-unit`) is the deployment's key holder, its key generated
  and sealed in TPM slot 0 at the first start and unsealed after (app test `keys-tpm`, once
  test-app images carry a TPM). Left: Ferrix's TPM rows landing on develop, and a chain for its key.
* The bundle and chain as data images (NS-5a), and a deployment's configuration.
* Request bodies on the proxied route (413 today), concurrent proxied requests (fg-http waits for
  each), upstream connection reuse.
* ACME, HTTP/2 and the other phase-2 items of `PHASES.md` are after the MVP, as are the middlewares
  of `ROUTING.md` §4 beyond `headers`, `strip_prefix` and `redirect`.
* Platform quirk to carry into netd's work: ferrix-net reports a SYN_SENT socket readable and its
  `recv` answers 0 bytes before the handshake ends (`d11f-px-row-2`).
