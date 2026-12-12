# ferrgate: routing, static files, proxying, load balancing, caching, compression

Part of the ferrgate design ([DESIGN.md](DESIGN.md)). Design only. The routing model
follows the vocabulary Traefik's documentation uses (entrypoints, routers, middlewares,
services) because the customer named it; the matching, the data structures and every rule below
are ferrgate's own.

## 1. The model

| Object | What it is | Lives in |
|---|---|---|
| **Listener** (Traefik: entrypoint) | an address, a port, a protocol set (`http1`, `h2`, `h3`, `CONFIG.md` §3), TLS options, connection limits, timeouts | `fg-net`, `fg-tls`, `fg-quic` |
| **Group** | an isolation group (`PROCESSES.md` §4.4): host names, certificates, its shards | everywhere |
| **Router** | a rule over the canonical request, a priority, a chain of middlewares, one service | `fg-http` |
| **Middleware** | one step from a fixed vocabulary (§4), configured | `fg-http` (and `fg-auth`, `fg-cache` for theirs) |
| **Service** | `static` (a root), `proxy` (a pool of upstreams with a balancing policy), `redirect`, `status` (a fixed response), `wt`/`ws` endpoints (`PROTOCOLS.md` §6.3), `native` (§6) | `fg-files`, `fg-proxy`, `fg-http` |

A request is matched to exactly one router or none (404, with the listener's own minimal page).

## 2. Matching

### 2.1 Rules

A router's rule is a conjunction of matchers, each over the canonical request (`PROTOCOLS.md`
§1 rule 5); a router may list several rules (a disjunction).

| Matcher | Form | Notes |
|---|---|---|
| `host` | exact `example.com`, or one leading wildcard label `*.example.com` | lower-case A-labels; `*` matches one label, never more and never none |
| `path` | exact `/a/b`, prefix `/a/` (segment-aligned: `/a/` does not match `/ab`), or a pattern of literal segments and `{name}` segments | on decoded, checked segments |
| `method` | a set | |
| `header` | present, or equals one of a set of values | names lower-case |
| `query` | key present, or key equals one of a set | the raw query parsed only for this |
| `client_ip` | CIDR sets | the trusted client address of §5.2 |
| `sni`, `alpn`, `protocol` | equals | `protocol`: `http1`, `h2`, `h3` |
| `tls_client` | a verified client certificate is present, or its fingerprint / subject is in a set | |

**No regular expressions** in this design: a regex in a router is the usual source of both
surprising matches and super-linear matching. If they are wanted, D-18 proposes an engine of our
own with linear-time matching only (no back-references, no look-around) and length-capped
inputs.

### 2.2 Order and ambiguity

Routers are compiled by `fg-config` into a decision structure: a host table (exact names in a
hash map, wildcards in a suffix tree by label), then per host a segment trie of paths, then the
remaining matchers in priority order. Priority is explicit (`priority`, an integer) or derived
(exact before pattern before prefix, longer before shorter, more matchers before fewer).
**Two routers that can match one request with equal priority are a configuration error**, which
the validator reports with an example request that both match. The structure is built once per
plan generation, immutable, and shared read-only by the group's shards.

## 3. Static files

### 3.1 Roots

A static service names a root: a mount link (`PROCESSES.md` §2.4, a read-only `btrfsd` channel
rooted at a directory of a volume), and optionally a sub-directory. `fg-files` holds the channels;
`fg-http` asks `FETCH {service, segments, conditions, range}` and gets metadata and the bytes
through a ring.

### 3.2 Resolution that cannot leave the root

1. The path is the canonical one of `PROTOCOLS.md` §2.4: no `.` or `..` segments, no encoded
   separators, no NUL, no empty segments, at most 64 segments, each at most 255 bytes.
2. The route's prefix is removed segment by segment (never by string slicing).
3. `fg-files` checks the segments again (it trusts nothing `fg-http` says), then walks them with
   `btrfsd`'s `LOOKUP`, one component at a time, from the root handle. There is no path string at
   any layer below `fg-http`: a component is a name, and the walk is a loop of `LOOKUP`s.
4. Below `fg-files`, `btrfsd` refuses `.` and `..` as names and has no parent of the channel's
   root (the wall of `PROCESSES.md` §2.4, Ferrix's NS-7). So escaping the root needs two independent bugs in two processes, one of
   them the file server's, and a read-only channel means the second bug still writes nothing.

### 3.3 Symbolic links

**Not followed, by default**: a component whose `LOOKUP` answers a symbolic link ends the walk
with 404 (and a reason code in the log). Option `symlinks = "within-root"`: `fg-files` reads the
link (`READLINK`), refuses an absolute target, and resolves it against the link's own directory
**by the same component walk**, at most 8 links per request, never above the root (a `..` that
would leave it is 404). `"follow"` (anywhere) does not exist. nginx's `disable_symlinks` is off by
default; ferrgate's default is the safe one.

### 3.4 What is served

* Regular files only: directories, devices, sockets, FIFOs are 404 (a directory with a configured
  `index` file serves that file).
* **Hidden names**: a component starting with `.` is 404 unless the route allows them (default:
  only `/.well-known/`, `PROTOCOLS.md` §2.4).
* **Directory listings**: off, and not built until a phase that wants them (D-31); when built,
  every name is HTML-escaped and the listing is bounded.
* **Types**: a fixed table from extension to `Content-Type` in `fg-files`, overridable per root;
  unknown is `application/octet-stream`; `charset=utf-8` on text types;
  `X-Content-Type-Options: nosniff` always (`SECURITY.md` §2).
* **Validators**: `ETag` strong, from the file's node number, generation and size *as `btrfsd`
  reports them* (no content hash per request); `Last-Modified`; conditional requests (RFC 9110
  §13: `If-None-Match`, `If-Modified-Since`, `If-Match`, `If-Unmodified-Since`, `If-Range`).
* **Ranges** (RFC 9110 §14): one range per request by default (`max_ranges = 1`), a suffix or a
  closed range; several ranges, overlapping ranges, or more than `max_ranges` answer the whole
  file (200) rather than a multipart response, which removes the multi-range amplification class
  (the "Apache Killer" of 2011, from memory). nginx documents `max_ranges` as unlimited by default.
* **Precompressed variants**: with `precompressed = ["br", "zstd", "gzip"]`, a request accepting
  an encoding gets `name.br` (and so on) if it exists, is a regular file, and is not older than
  `name`; `Vary: Accept-Encoding` always.
* **Methods**: `GET` and `HEAD` only on a static route (405 with `Allow`).

### 3.5 Large files

`btrfsd`'s `READ` fills a slot of the channel's shared VMO; `fg-files` copies chunks into the ring
to `fg-http`, at the pace the ring's credits allow, so a slow client holds one chunk, not a file. A
zero-copy path (a read-only VMO of the file's pages mapped by `fg-tls` for encryption) waits for
K3's pager in `btrfsd` and is a later optimisation.

### 3.6 The sealed site bundle (until `btrfsd` grows grants, and as an option after)

A root may instead be a **bundle**: a file format of ferrgate's own (a header, a sorted index of
`{path segments, offset, length, type, etag}`, then the contents), built on the host by a tool from
a directory, its SHA-256 in the configuration. `fg-files` maps it read-only, checks the digest once
and walks the index with bounded binary search. Content then cannot change without a new bundle
and a reload, which is the strongest integrity a deployment can ask for (A5), at the cost of a
deploy step. Whether the default for `max` is the bundle or the `btrfsd` mount is D-7.

## 4. The middleware vocabulary

Each is a step with a fixed meaning and validated parameters. Order in a chain is the
configuration's, checked: auth before everything that touches upstreams; a step that needs the
body (none in phase 1) declares its cap.

| Middleware | What |
|---|---|
| `ip_allow`, `ip_deny` | CIDR sets on the trusted client address (§5.2) |
| `rate_limit` | token bucket keyed by client address, `/64` for IPv6 by default (`ipv6_prefix`), or a header, or a verified client certificate; 429 with `Retry-After` |
| `in_flight` | concurrent requests per key; 429 |
| `basic_auth` | RFC 7617 against `fg-auth`'s Argon2id verifiers; realm; on failure 401 after a fixed delay (`auth_delay`, nginx's documented defence against timing probes) |
| `bearer_auth` | RFC 6750: a static token compared by digest in constant time, or a JWT (RFC 7519) verified with configured public keys (ES256, EdDSA; `alg: none` and HMAC algorithms refused; `exp`, `nbf` with skew, `iss`, `aud` required as configured) |
| `forward_auth` | a subrequest to an auth service through `fg-proxy`: method, the request's line and the headers on its list (not all by default, unlike Traefik's `authRequestHeaders = []` which sends all), no body unless asked with a cap; 2xx passes, copying the configured response headers into the upstream request; 401/403 and any other answer go back to the client with only the configured headers; a timeout (default 5 s) is 503 |
| `client_cert` | require a verified client certificate, optionally matching a fingerprint or subject set |
| `headers` | add, set or remove request or response headers; the secure-header defaults (`SECURITY.md` §2) |
| `cors` | origins as an exact list (no wildcard with credentials, no regex), methods, headers, max age; preflight answered by ferrgate; `Vary: Origin` |
| `redirect` | scheme, host, path prefix; permanent or not; never to a URL built from an unchecked header |
| `strip_prefix`, `add_prefix`, `replace_path` | on segments, re-checked after the change: a result with a `.`/`..` or empty segment is 400 (Traefik added the same rejection in v3.7.3) |
| `body_limit` | per-route request body cap |
| `method` | allowed methods, 405 otherwise |
| `filter` | the small rule-based filter of `SECURITY.md` §3 |
| `compress` | §9 |
| `cache` | §8 |
| `error_pages` | ferrgate's own pages for status ranges; never forwards the client's `Authorization` or `Cookie` to an error service (Traefik's documentation records that it did by default until `errorRequestHeaders`) |

## 5. Proxying

### 5.1 The upstream request

Built by ferrgate (`PROTOCOLS.md` §2.6). `Host` is the client's (`pass_host = true`, the default)
or the service's own name. The path is the canonical path after the chain's rewrites, re-encoded.
Upstream protocol per service: HTTP/1.1, or HTTP/2 over TLS (and prior-knowledge cleartext HTTP/2
for a service that says so, for gRPC behind a local network). Request bodies stream with
back-pressure by default; `buffer_request = true` reads the whole body first (needed for retries
of requests with bodies, §7.3) within the route's cap.

### 5.2 Who the client is: forwarded headers and trusted proxies

* Every incoming `Forwarded` (RFC 7239), `X-Forwarded-For`, `-Proto`, `-Host`, `-Port`,
  `-Prefix`, `X-Real-IP`, `X-Forwarded-Tls-Client-Cert*` and the auth headers ferrgate sets are
  **removed** unless the connection's peer is in the listener's `trusted_proxies` CIDR set. (Traefik
  documents that it passes `Forwarded` through untouched; nginx appends to `X-Forwarded-For` in its
  documented `$proxy_add_x_forwarded_for`; ferrgate strips both by default.)
* From a trusted peer: the client address is the right-most address in `X-Forwarded-For` (or
  `Forwarded`'s `for=`) that is not itself trusted (the recursive rule nginx's realip module
  documents as `real_ip_recursive on`), and the chain is kept and appended to.
* PROXY protocol v1/v2 (from a load balancer in front) per listener, accepted only from
  `trusted_proxies`, with its header's own bounds; a listener that expects it refuses connections
  without it.
* Outgoing, ferrgate sets `Forwarded: for=...;proto=...;host=...` and the `X-Forwarded-*` set (both
  by default; each can be turned off), and `Via` (RFC 9110 §7.6.3) only if configured.

### 5.3 Telling the upstream about a client certificate

`client_cert_headers = ["fingerprint", "subject", "san"]`: `X-Client-Cert-Fingerprint`
(SHA-256), `X-Client-Cert-Subject` (RFC 4514 string, escaped), `X-Client-Cert-SAN` (a list);
never the whole certificate unless `"pem"` is listed. Names configurable; incoming headers with
those names are always removed (§5.2).

### 5.4 TLS to upstreams

Verification **on** (nginx documents `proxy_ssl_verify off` as its default; ferrgate has no way
to turn verification off: a test upstream gets its own CA file). SNI and the checked name are the
service's `server_name` (default the upstream's host). Trust anchors per service, or a pinned
SPKI set. Client certificates for upstream mTLS through `fg-keys` (`tls13-client`). The same TLS 1.3
profile, with `tls.upstream_min = "1.3"` fixed (an upstream on TLS 1.2 needs D-32).

### 5.5 Responses

Parsed strictly (`PROTOCOLS.md` §2.5). Hop-by-hop headers removed. `Server` and `X-Powered-By`
removed by default (`hide_upstream_identity`). The upstream's `Set-Cookie` may be rewritten to add
`Secure`, `HttpOnly` and `SameSite=Lax` (`cookie_flags`, nginx's `proxy_cookie_flags` in its
documentation, off by default there and here). Response header section capped; body streamed with
back-pressure; `limits.response_body` per route for buffered responses.

### 5.6 Errors

502 for an upstream that answers badly, 503 for none healthy or a circuit open or a queue timeout,
504 for an upstream timeout. Bodies are ferrgate's minimal pages: no upstream address, no internal
detail; the log has the reason code.

## 6. Native upstreams (a later phase)

A service of kind `native` reaches a Ferrix-native program on a channel instead of a socket: the
program offers a name on its own description row's link, and requests (or WebTransport and
WebSocket streams) cross as `ferrgate-proto` messages and rings. It is how a native service is
put on the web without a TCP stack of its own. Designed when the first such service exists.

## 7. Load balancing, retries, circuit breaking, health checks

### 7.1 Policies

| Policy | How |
|---|---|
| `round_robin` | smooth weighted round robin (weights 1-1,000, integers; negative or zero refused by the validator) |
| `least_connections` | fewest in-flight requests, weight-scaled, ties by round robin |
| `two_choices` | two random healthy upstreams (`RANDOM_FILL`), the less loaded |
| `hash` | a consistent hash (a bounded-load ring) of the client address or a configured header, for affinity without cookies |
| `sticky_cookie` | a cookie whose value is an HMAC (per-start key) of the upstream's index and an expiry; a cookie that does not verify, or names an unhealthy upstream, is ignored and replaced. The cookie is `Secure`, `HttpOnly`, `SameSite=Lax` |

### 7.2 Limits per upstream

`max_connections`, `max_in_flight`; requests over the limit queue for at most `queue_timeout`
(default 1 s) and `queue_depth` (default 100), then 503.

### 7.3 Retries

Only when nothing of the response reached the client, only for methods the route marks
idempotent (default `GET`, `HEAD`, `OPTIONS`), only with no body or a buffered one, at most
`retries` times (default 1), each to another upstream, and within a **retry budget**: retries at
most 20 % of requests over a 10 s window per service, so that a failing pool does not get twice
the load. Retried on connect errors, resets before the response, and the statuses the route lists
(default none).

### 7.4 Circuit breaking and outlier ejection

Per upstream: consecutive failures (default 5) or an error ratio over a window (default 50 % of
at least 20 requests in 10 s) open the circuit for `open_for` (10 s, doubling to 5 min on repeat);
then half-open, letting `probe` requests (3) through; success closes it. An upstream with an open
circuit takes no new requests; when every upstream of a pool is open, the pool answers 503 at once.
`slow_start` (default 30 s) ramps a newly healthy upstream's weight.

### 7.5 Health checks

Active: `GET` (or `HEAD`) of a configured path, interval (10 s), timeout (2 s), expected statuses,
`healthy_after` (2) and `unhealthy_after` (3) consecutive results, through `fg-proxy`'s own
connections with the service's TLS settings; jittered. Passive: the circuit breaker's counts.
Health is per upstream address and shared by every router using the service; changes are logged
and in the metrics.

## 8. Caching (RFC 9111)

Off unless a route enables it (`cache.enabled = true`), in `fg-cache` (one, or per group):

* **Size-bounded**: `cache.size` in bytes, entries at most `cache.max_entry`; eviction by
  segmented LRU; all in `fg-cache`'s job's limit.
* **What is stored**: responses to `GET` and `HEAD` with status 200, 203, 204, 206 (not combined),
  301, 308, 404, 410, with explicit freshness (`max-age`, `s-maxage`, `Expires`) or a route default.
  **Never**: `Cache-Control: private`, `no-store`; a request with `Authorization` unless the
  response says `public` or `s-maxage` (RFC 9111 §3.5); a response with `Set-Cookie` (unless the
  route says otherwise and strips it); `Vary: *`; more than 4 variants of `Vary`.
* **The key**: group, router, canonical host, canonical path, the query (raw, or with keys sorted
  and a configured set removed), and the `Vary` headers' normalised values. Headers that change a
  response but are not in the key are the poisoning vector (`X-Forwarded-Host`, `X-Original-URL`
  and the like): §5.2 removes them before the upstream sees them, so an upstream cannot be made to
  vary on them.
* **Collapsing**: concurrent misses for one key wait for one upstream request, at most
  `cache.collapse_wait` (default 5 s), then go upstream themselves.
* **Validation**: `If-None-Match`/`If-Modified-Since` to the upstream for stale entries;
  `stale-while-revalidate` and `stale-if-error` (RFC 5861) in a later phase.
* **Purging**: by reload only (no admin API): a new plan generation can name keys or prefixes to drop.

## 9. Compression, and BREACH

### 9.1 Encodings

`gzip` (RFC 1952, by `miniz_oxide`), `br` (RFC 7932, by `brotli`), `zstd` (RFC 8878; the encoder
crate is D-33, `DEPENDENCIES.md` §2). Chosen by the client's `Accept-Encoding` weights and the
server's preference (`br`, `zstd`, `gzip`); `Vary: Accept-Encoding`; only types on a list
(text, JSON, JavaScript, SVG, XML, WASM); only bodies over `compress.min_size` (1 KiB); never
`application/grpc`, never a response that already has a `Content-Encoding`, never a range response.
Compression runs in `fg-http`, at a configured level, with its memory per stream counted in the
connection's arena.

### 9.2 Requests

ferrgate never decompresses a request body: a `Content-Encoding` on a request is passed to the
upstream as is, or refused (415) on routes that say so. So no decompression bomb reaches
ferrgate's memory from a client. An upstream's compressed response is passed through when the
client accepts its encoding; when it does not, ferrgate decompresses with an output cap
(`compress.max_inflate`, 64 × the input and at most the route's response cap) or answers 502.

### 9.3 BREACH

BREACH (2013, from memory) recovers a secret in a compressed HTTPS response by reflecting
attacker-chosen text beside it and watching the compressed length. nginx's documentation warns
that gzip over TLS "may be subject to BREACH attacks". The conditions are: TLS, compression, a
secret in the body, attacker-controlled text reflected in the same body, and the attacker able to
make the victim's browser send many requests and observe lengths. ferrgate's policy, per route:

| `compress.policy` | Compresses |
|---|---|
| `"static"` (**default on TLS listeners**) | precompressed static files and static responses only: content that holds no per-user secret |
| `"anonymous"` | also dynamic responses to requests that carry no `Cookie` and no `Authorization` (the browser sends credentials, so a request without them has no per-user secret to leak); responses that `Set-Cookie` are not compressed |
| `"always"` | everything eligible: for a route whose operator states that its responses do not reflect input beside secrets, or that the application masks its CSRF tokens per response |
| `"off"` | nothing |

Two further mitigations are offered, neither sufficient alone: `SameSite=Lax` added to cookies by
`cookie_flags` (§5.5), which stops a cross-site page from making credentialed subresource requests,
the attacker's usual lever; and TLS record padding (`TLS.md` §2.1), which blurs lengths but
averages out over many requests. The same reasoning keeps WebSocket `permessage-deflate` off by
default (`PROTOCOLS.md` §5.1). D-11 asks the customer for the default.
