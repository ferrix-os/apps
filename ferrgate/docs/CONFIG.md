# ferrgate: configuration

Part of the ferrgate design ([DESIGN.md](DESIGN.md)). Design only.

## 1. Principles

* **One file**, TOML (v1.0), at `config/ferrgate.toml` on ferrgate's state link (`PROCESSES.md`
  §2.4), read only by `fg-config`. Optional `include` of files in the same directory, at most 32,
  no globbing, no cycles.
* **Strict**: an unknown key, a wrong type, a duplicate key (TOML forbids it), a value outside its
  range, or a reference to something that does not exist is an error. Nothing is ignored with a
  warning.
* **Validated whole** before any of it is used, then compiled to a **plan**: a binary,
  versioned, fixed-schema document (`ferrgate-plan` crate) that every other process reads. No
  process but `fg-config` parses TOML.
* **No secrets in the file.** Passwords appear only as Argon2id PHC strings, bearer tokens only as
  SHA-256 digests, keys only as key ids in `fg-keys` (or a key file name in its import directory).
  A value that looks like a private key, an unhashed password or a token is refused
  (§5.1, rule 9).
* **Defaults are the safe ones** (`SECURITY.md`). Every default is printed by
  `ferrgate-check --defaults`, so the operator sees the configuration ferrgate actually runs.
* **The same code on the host.** `ferrgate-check`, a host program built from the same `fgconf`
  crate, validates a file before it is deployed and prints the plan's summary; its verdict is the
  verdict `fg-config` will reach (`VERIFICATION.md` §2.3 tests that they agree).

## 2. Schema

Top-level tables. Every duration is a string with a unit (`"10s"`, `"500ms"`); every size a
string with a unit (`"64KiB"`, `"1MiB"`); every address `"[2001:db8::1]:443"` or
`"192.0.2.1:443"`.

| Table | Holds |
|---|---|
| `[ferrgate]` | `version` (the schema's, 1), `crypto.provider`, `log`, `metrics` |
| `[limits]`, `[timeouts]` | defaults for every listener and route (`PROTOCOLS.md` §7) |
| `[[listener]]` | `name`, `address`, `protocols`, `tls`, `trusted_proxies`, `proxy_protocol`, `groups`, `max_connections`, `max_connections_per_ip`, limits and timeouts overriding the defaults |
| `[[group]]` | `name`, `hosts`, `certificates`, `shards`, `isolate_upstream`, `tls` (client auth) |
| `[[certificate]]` | `name`, `hosts`, `source = "acme" | "files"`, `key` (a key id or an import file name), `chain` (a file) |
| `[acme]` | `directory`, `contact`, `agree_terms`, `roots`, `resolver`, `challenge` per host, `eab` |
| `[[router]]` | `name`, `group`, `rule` (or `rules`), `priority`, `middlewares`, `service` |
| `[[middleware]]` | `name`, `kind`, parameters by kind (`ROUTING.md` §4) |
| `[[service]]` | `name`, `kind`, parameters by kind |
| `[[upstream]]` (inside a `proxy` service) | `address`, `weight`, `tls`, `server_name` |
| `[auth.users]`, `[auth.tokens]`, `[auth.jwt]` | verifiers for `fg-auth` |
| `[cache]`, `[compress]` | defaults |
| `[process]` | budgets per process kind, recycling |

## 3. A full example

A ferrgate serving a static site, an application behind it with WebSockets and WebTransport, an
API with JWTs, a private admin area with client certificates, HTTP/3, ACME, and its metrics on an
internal address.

```toml
[ferrgate]
version = 1
crypto.provider = "a"                 # "a": libcrux; "b": graviola + fiat + RustCrypto (TLS.md §3)

[ferrgate.log]
access = "json"                       # lode records with fields (LOGS-AND-LODE.md §2)
access_headers = ["user-agent", "referer"]   # logged request headers: an allow-list
query = "redact"                      # "drop" | "redact" (keys kept, values replaced) | "allow-list"
query_allow = ["page", "lang"]
sample_over = 2000                    # access records a second above which 1 in 10 is kept, counted

[ferrgate.metrics]
listener = "internal"
path = "/metrics"

[limits]
request_target = "8KiB"
header_field = "8KiB"
header_section = "32KiB"
header_count = 100
path_segments = 64
body = "1MiB"
keepalive_requests = 1000
pipeline = 8

[timeouts]
handshake = "10s"
request_head = "10s"
body_min_rate = "1KiB/s"
keepalive_idle = "60s"
write_stall = "30s"
connection_lifetime = "24h"

[tls]
post_quantum = "required"             # "required" | "preferred" (TLS.md §2.2, D-4)
suites = ["chacha20-poly1305", "aes-128-gcm"]
sni = "strict"
clock_skew = "5m"

[[listener]]
name = "http"
address = "0.0.0.0:80"
protocols = ["http1"]
groups = ["public", "admin"]
redirect_to_https = true              # everything but ACME's HTTP-01 path answers 308 to https
max_connections = 2000
max_connections_per_ip = 32

[[listener]]
name = "https"
address = "0.0.0.0:443"
protocols = ["http1", "h2"]
tls = true
groups = ["public", "admin"]
front_group = "public"                # where a ClientHello lands before its SNI is read (PROCESSES.md §4.4)
max_connections = 4000
max_connections_per_ip = 64
trusted_proxies = []                  # nobody's X-Forwarded-For is believed

[[listener]]
name = "quic"
address = "0.0.0.0:443"
protocols = ["h3"]
groups = ["public"]
front_group = "public"
quic.retry = "always"
max_connections = 2000

[[listener]]
name = "internal"
address = "10.0.0.2:9100"             # the machine's address on the internal network
protocols = ["http1"]
groups = ["metrics"]
client_ip_allow = ["10.0.0.0/24"]

[[group]]
name = "public"
hosts = ["example.org", "www.example.org", "app.example.org", "api.example.org"]
certificates = ["example"]
shards = { tls = 2, quic = 1, http = 2 }

[[group]]
name = "admin"
hosts = ["admin.example.org"]
certificates = ["admin"]
shards = { tls = 1, http = 1 }
isolate_upstream = true               # its own fg-proxy: a public-group compromise never sees admin traffic
tls.client_auth = "required"
tls.client_ca = ["admin-ca.pem"]
tls.client_crl = ["admin-ca.crl"]

[[group]]
name = "metrics"
hosts = ["10.0.0.2"]
shards = { http = 1 }

[[certificate]]
name = "example"
hosts = ["example.org", "www.example.org", "app.example.org", "api.example.org"]
source = "acme"
key = { algorithm = "p384" }          # generated in fg-keys at the first order

[[certificate]]
name = "admin"
hosts = ["admin.example.org"]
source = "files"
chain = "admin-chain.pem"             # in config/
key = { import = "admin-key.pem" }    # placed in fg-keys's import/ by the deployment, consumed once

[acme]
directory = "https://acme-v02.api.letsencrypt.org/directory"
contact = ["mailto:ops@example.org"]
agree_terms = true
roots = "isrg-roots.pem"              # the CA's roots, pinned (TLS.md §7.1)
resolver = ["192.0.2.53:53"]
challenge = { default = "tls-alpn-01", "example.org" = "http-01" }

[[middleware]]
name = "secure-headers"
kind = "headers"
hsts = { max_age = "365d", include_subdomains = true, preload = false }
csp = "default-src 'self'; frame-ancestors 'none'; base-uri 'none'; object-src 'none'"
referrer_policy = "strict-origin-when-cross-origin"
permissions_policy = "camera=(), microphone=(), geolocation=()"
cross_origin_opener_policy = "same-origin"

[[middleware]]
name = "per-ip"
kind = "rate_limit"
key = "client_ip"
ipv6_prefix = 64
rate = "20/s"
burst = 40

[[middleware]]
name = "api-jwt"
kind = "bearer_auth"
jwt = { keys = ["api-signing.pub.pem"], algorithms = ["ES256"], issuer = "https://id.example.org", audience = "api", skew = "30s" }

[[middleware]]
name = "admin-users"
kind = "basic_auth"
realm = "admin"
users = "admin"                       # a set in [auth.users]

[[middleware]]
name = "no-scanners"
kind = "filter"
rules = [
  { deny = { path_prefix = "/wp-admin/" }, status = 404 },
  { deny = { header = "user-agent", contains = "sqlmap" }, status = 403 },
  { deny = { method = ["PROPFIND", "MKCOL"] }, status = 405 },
]

[[middleware]]
name = "brotli"
kind = "compress"
policy = "anonymous"                  # ROUTING.md §9.3, D-11

[[service]]
name = "site"
kind = "static"
root = { link = "sites", dir = "www" }    # a read-only btrfsd mount (PROCESSES.md §2.4)
index = ["index.html"]
precompressed = ["br", "zstd", "gzip"]
symlinks = "none"
max_ranges = 1

[[service]]
name = "app"
kind = "proxy"
policy = "least_connections"
health = { path = "/healthz", interval = "10s", timeout = "2s", healthy_after = 2, unhealthy_after = 3 }
retries = 1
circuit = { failures = 5, open_for = "10s" }
timeouts = { connect = "5s", first_byte = "30s", idle = "60s" }
websocket = { origins = ["https://app.example.org"], max_message = "4MiB" }
webtransport = { origins = ["https://app.example.org"], upstream = "wt-h2", max_sessions = 4 }
  [[service.upstream]]
  address = "10.0.0.11:8080"
  weight = 10
  [[service.upstream]]
  address = "10.0.0.12:8080"
  weight = 10

[[service]]
name = "api"
kind = "proxy"
protocol = "h2"
tls = { ca = "internal-ca.pem", server_name = "api.internal" }
  [[service.upstream]]
  address = "10.0.0.21:8443"

[[service]]
name = "admin"
kind = "proxy"
  [[service.upstream]]
  address = "10.0.0.31:8080"

[[service]]
name = "metrics"
kind = "metrics"

[[router]]
name = "site"
group = "public"
rule = { host = ["example.org", "www.example.org"] }
middlewares = ["secure-headers", "per-ip", "no-scanners"]
service = "site"

[[router]]
name = "app"
group = "public"
rule = { host = ["app.example.org"] }
middlewares = ["secure-headers", "per-ip", "brotli"]
service = "app"

[[router]]
name = "api"
group = "public"
rule = { host = ["api.example.org"], path_prefix = "/v1/" }
middlewares = ["per-ip", "api-jwt"]
service = "api"
body_limit = "4MiB"

[[router]]
name = "admin"
group = "admin"
rule = { host = ["admin.example.org"] }
middlewares = ["secure-headers", "admin-users"]
service = "admin"

[[router]]
name = "metrics"
group = "metrics"
rule = { path = "/metrics" }
service = "metrics"

[auth.users.admin]                     # the value below is a made-up example, not a real verifier
alice = "$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHRzYWx0$J4moa2MM0/6uf3HbY2Tf5Fux8JIBTwIhmhxGRbsY14qhTltQt+Vw3b7tcJNEbk8ium8AQfZeD4tabCnNqfkD1g"

[process]
fg-net = { memory = "520MiB" }
fg-tls = { memory = "96MiB", recycle_after = "off" }
```

## 4. Limits and ceilings

Each limit in the file has a range the validator enforces. The ceilings are compiled in, so a
configuration cannot buy unbounded behaviour by naming a large number:

| Limit | Default | Ceiling |
|---|---|---|
| `header_section` | 32 KiB | 256 KiB |
| `header_count` | 100 | 1,000 |
| `body` | 1 MiB | 64 GiB (streamed; buffered bodies ≤ 64 MiB) |
| `limits.h2.concurrent_streams` | 100 | 1,000 |
| `limits.h2.connection_window`, HTTP/2's window per connection | 1 MiB | 16 MiB (at least 65,535, RFC 9113's initial window) |
| `limits.quic.streams`, QUIC streams per connection | 100 | 1,000 |
| `limits.requests`, requests from one client address: `{ per_second, burst }`, 429 with `Retry-After` past it | none | 100,000 a second, 1,000,000 at once |
| `limits.handshakes`, TLS or QUIC connections one client address may begin: `{ per_second, burst }`, closed at once past it, before any signature | none | the same |
| `limits.tls.sessions`, tickets kept for clients that come back, in each listener's memory (`TLS.md` §2.4) | 0: no resumption | 10,000 |
| WebSocket message | 4 MiB | 64 MiB |
| Connections per listener | 4,000 | what the memory budget admits (§5.2) |
| Routers | — | 10,000 |
| Middlewares per chain | — | 16 |
| Upstreams per service | — | 256 |
| Timeouts | per `PROTOCOLS.md` §7 | each between 100 ms and 24 h |

`burst` is ten seconds' worth where it is left out. An IPv6 client is its /64. `fg-quic` counts
its own requests and connections apart from `fg-http`'s and `fg-tls`'s, so a client that uses both
has both allowances. Each tells 4,096 addresses apart; past that, new ones share one allowance.

The budgets `PROTOCOLS.md` names beyond this table (`limits.h2.continuation_frames`,
`limits.quic.unvalidated`, `timeouts.h2_goaway`, `timeouts.h2_stall`) are compiled-in defaults
until the step that serves their protocol adds them here with their ranges; `timeouts.h2_goaway`
has no default yet. `quic.retry` takes `"always"` alone: the threshold mode of `PROTOCOLS.md` §4.1
has no name until it is built.

**A protocol is configured only once it is served.** `fgconf` checks every rule of `h2` and `h3`
(h2 only with TLS, h3 only on its own listener, a TCP and a UDP listener on one port) and refuses a
plan naming one the build does not serve: one constant, `plan::SERVED`, says what it serves. It
serves all three. `h3` needs `fg-quic` and UDP 443 in the service, as `deploy/oci/service.toml` has
them; without them `fg-net` does not start on such a plan.

**Built of `[ferrgate.log]`: `access = "json"` alone.** Each request answered from here is a line
with its time, the client's network (/24, or /48 of IPv6), what carried it, method, path without the
query, status and bytes. The lines go to the unit that can keep them (`deploy/oci`), and nowhere in
a service without one.

## 5. Validation

### 5.1 The rules

`fg-config` (and `ferrgate-check`) run, in order, and report **every** error found, each with the
file, line and column and a sentence:

1. **Syntax**: TOML v1.0 by a parser of ferrgate's own (`fgconf::toml`), bounded: a file at most
   1 MiB, nesting at most 8, a key at most 128 bytes, a string at most 64 KiB, an array at most
   4,096 items; duplicate keys and tables refused as TOML requires.
2. **Schema**: every key known, every type right, every value in its range (§4).
3. **References**: every router's group, middlewares and service exist; every group's
   certificates; every listener's groups; every file named exists on the state link.
4. **Names**: host names valid (lower-case, A-labels, at most one leading wildcard), addresses
   valid, ports in the steered set the description gives ferrgate (`PROCESSES.md` §3.1). A listener
   on a port that is not steered is an error, not a silent dead listener.
5. **Coverage**: every host of every group is covered by a certificate of that group (by SAN, at
   load time for files, by the order's names for ACME); every TLS listener's groups have
   certificates; no host in two groups.
6. **Routing**: no two routers of a group can match one request at equal priority
   (`ROUTING.md` §2.2), reported with an example request.
7. **Chains**: middleware order rules (`ROUTING.md` §4); a retry with a body needs
   `buffer_request`; WebSocket and WebTransport routes need their `origins`.
8. **Safety**: no TLS listener without `sni = "strict"` unless it names a default certificate
   explicitly; `trusted_proxies` never `0.0.0.0/0` or `::/0`; a `basic_auth` route only on a TLS
   listener or an internal one marked so; `cors` with credentials never with `*`.
9. **Secrets**: a string that parses as a PEM private key, an Argon2 string with parameters below
   the floor (`m` 64 MiB, `t` 3), a bearer token that is not a digest, a value in an `auth` table
   that is not a PHC string: refused, and the error message never repeats the value.
10. **Budgets** (§5.2).

### 5.2 Budgets

From the configuration, `fg-config` computes each process's worst-case memory: connections ×
per-connection state at the configured windows and buffers, streams × their buffers, cache size,
and so on (the formulas of `PROCESSES.md` §6.1, in one module both the validator and the processes
use to size their arenas). A configuration whose total exceeds the description row's promise, or
whose per-process figure exceeds that process's limit, is refused with the arithmetic shown. The
budget a deployment gets is what it was told when the file was checked, not what it finds under
load.

### 5.3 Checked again where it is used

The plan is checked by its readers too, since `fg-config` may be wrong or compromised
(THREAT-MODEL §6): `fg-super` holds the hard invariants it can see (budgets within its promise,
listener ports within the steered set, every group's shards present); each process checks its own
part's ranges and references when it takes the plan, and refuses the generation if they fail.
Then a single bug in the validator is not enough to make a process run outside its bounds.

## 6. Reload

### 6.1 When

`fg-config` watches the file: every `config.poll` (default 5 s) it asks `btrfsd` for the file's
metadata (`GETATTR`) and, on a change, reads, validates and compiles. There is no admin API and no
signal; a deployment replaces the file (write a new one, rename it over the old, which `btrfsd`
makes atomic) and ferrgate picks it up. D-9 offers an explicit trigger instead.

### 6.2 How: prepare, commit, drain

1. `fg-config` sends `fg-super` the new plan, generation *n + 1*, or a refusal with the errors (logged at
   error, one record with every error, and in the metrics as `ferrgate_config_reload{result}`).
2. **Prepare**: `fg-super` sends each process its part; each checks it (§5.3), sets up what it
   needs (new listeners bound but not accepting, new certificates loaded, new router structures
   built, new upstream pools connected and health-checked once if the plan asks), and answers
   READY or REFUSED with reasons. Processes that must change shape (more shards, a new group) are
   started now, not yet routed to.
3. **Commit** if every process answered READY within `config.prepare_timeout` (10 s): `fg-super`
   sends COMMIT *n + 1* to all. Each switches with one pointer store: new connections and new
   requests take generation *n + 1*; requests in flight finish on *n*. New listeners start
   accepting, removed ones stop.
4. **Abort** otherwise: ABORT *n + 1*, each process discards what it prepared, generation *n* runs
   on unchanged, and the refusal is logged.
5. **Drain**: a connection keeps the generation it started with for its requests' routing until
   it closes, or until `config.drain` (default 5 min) passes, then it is closed gracefully
   (`GOAWAY`, `Connection: close` on the next response, a WebSocket close 1001). Removed shards are
   stopped when their connections have drained.

A process that dies during prepare aborts the reload; one that dies after commit is restarted on
*n + 1*. The supervisor never runs two generations' plans for longer than the drain.

### 6.3 A bad file never replaces a good one

* A file that fails validation changes nothing.
* A plan that any process refuses changes nothing.
* The last plan that committed is written by `fg-config` to `config/last-good/` with its digest.
  At start, a file that fails validation leads to the last good plan, with an error record and a
  metric (`ferrgate_config_last_good = 1`), if the customer chooses that (D-10); otherwise ferrgate
  stays down and says why. A last-good plan of another schema version is not used.

### 6.4 What reload can change

Everything in the file, including listeners, groups, certificates, routes, limits and the crypto
provider. What it cannot change: the generated description rows (ferrgate's images, its total promise, its
steered ports, its links), which is the image's.
