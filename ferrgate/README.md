# ferrgate

Ferrix's web server for the `max` profile: static files, a reverse proxy with load balancing,
rule-based routing and TLS termination, over HTTP/1.1, HTTP/2, HTTP/3, WebSockets and
WebTransport, as a native Ferrix program in isolated processes. Start with
[docs/DESIGN.md](docs/DESIGN.md); the MVP being built is [docs/PHASES.md](docs/PHASES.md) §2.1.

For the live HTTP server, see [Connecting Ferrgate to Lode on the BIOS web image](docs/LODE-BIOS.md).

**TLS key migration.** This version requires a P-384 certificate and a matching
P-384 key. Follow the [staged migration](docs/TLS.md#23-signatures) before
upgrading a VM with a sealed P-256 key.

**Being built: the MVP's first code.** What is here:

| Path | What |
|---|---|
| `app.toml` | the manifest, its `[package]` part; the `[service]` and `[[test]]` tables of [docs/MANIFEST.md](docs/MANIFEST.md) §1a follow once Ferrix's manifest reader takes them (its NS-5a and NS-10a) |
| `lib/pathrules` | the path rules (`docs/PROTOCOLS.md` §2.4): a path decoded once into checked segments, encoded back one way |
| `lib/http1` | HTTP/1.1 (`docs/PROTOCOLS.md` §1, §2, §7): the strict sans-IO request parser with its limits, chunked bodies, the upstream serialisation, responses with the secure headers of `docs/SECURITY.md` §2 and ferrgate's own error pages, and the parser's properties (`check`) |
| `lib/bundle` | the sealed site bundle (`docs/ROUTING.md` §3.6): its format, its builder, its reader that checks the digest and every entry once |
| `lib/ring` | `fgring` (`docs/PROCESSES.md` §4.3): byte rings between processes, copy before check, credits |
| `lib/proto` | `ferrgate-proto`: the control messages, the TLS boundary's among them |
| `lib/fgconf` | the configuration: a bounded TOML reader of ferrgate's own and the MVP's schema validated whole into a plan, every problem with its line |
| `proc/shm` | a ring's VMO, made, mapped and seen as atomic words |
| `tools/bundle` | the host's bundle builder: a directory into the bundle, and the digest line for the configuration |
| `proc/unit` | a process as a unit of a native service: its start read, its links by name, two units' fgrings joined over their channel |
| `tests/client`, `tests/site`, `tests/serve.rows.toml` | the app test `serve`: fg-net, fg-http and fg-files as units of one service under max, and a client unit on fg-net's wire in netd's place |
| `proc/heap` | the native processes' allocator: size classes over a static arena, then VMOs, bounded |
| `proc/files` | `fg-files`' answers from the bundle, every segment checked again |
| `proc/net` | `fg-net`'s decisions over Ferrix's `ferrix-net` stack: the plan's listeners on steered ports only, the leased address as a fact, connection limits; driven end to end on the host behind a narrow frames-and-lease interface until Ferrix's NS-6a |
| `proc/http` | `fg-http`'s turn on a connection: the static route, secure headers, refusals |
| `proc/super` | `fg-super`'s decisions (start order, restart with back-off, quarantine, its children's log lines and their budget), its self-test, and its native program; started from a shell it runs the self-test (the app test `start`), as a service row it is a skeleton until Ferrix's NS-4a |
| `lib/http3` | HTTP/3 stream framing and field validation over static QPACK (RFC 9114), host tested without a QUIC listener |
| `lib/qpack` | Static QPACK for HTTP/3 (RFC 9204), with incremental bounded decoding, sensitive field handling and instruction stream checks. `tools/qpack_table.py` generates the 99 static entries. |
| `lib/hpack` | HPACK (`docs/PROTOCOLS.md` §3.2, RFC 7541): an incremental decoder fed a header block's fragments, the header list counted as it decodes, and an encoder with never-indexed fields; its tables generated from the RFC's text by `tools/hpack_tables.py` |
| `lib/http2` | HTTP/2's frame layer (`docs/PROTOCOLS.md` §3, RFC 9113): the preface, a sans-IO frame reader with every frame type checked, the header-block guard against the CONTINUATION flood, the frame writer, and the flood budgets of §3.4 (`budget`). Not yet the streams' states, flow control or the server: step A3 |
| `fuzz/` | fuzz targets: the parser under any cutting, the upstream round trip, the path rules, HPACK and QPACK under splitting and round trips, HTTP/2's frames |

`cargo xtask check-apps` (Ferrix's) runs the host tests of every crate here. Ferrix's main
repository knows no app: ferrgate relies on its generic native-services capabilities
(`docs/microkernel/NATIVE-SERVICES.md` there) and declares what it needs in its own manifest.
