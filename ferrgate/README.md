# ferrgate

Ferrix's web server for the `max` profile: static files, a reverse proxy with load balancing,
rule-based routing and TLS termination, over HTTP/1.1, HTTP/2, HTTP/3, WebSockets and
WebTransport, as a native Ferrix program in isolated processes. Start with
[docs/DESIGN.md](docs/DESIGN.md); the MVP being built is [docs/PHASES.md](docs/PHASES.md) §2.1.

**Being built: the MVP's first code.** What is here:

| Path | What |
|---|---|
| `app.toml` | the manifest, its `[package]` part; the `[service]` and `[[test]]` tables of [docs/MANIFEST.md](docs/MANIFEST.md) §1a follow once Ferrix's manifest reader takes them (its NS-5a and NS-10a) |
| `lib/pathrules` | the path rules (`docs/PROTOCOLS.md` §2.4): a path decoded once into checked segments, encoded back one way |
| `lib/http1` | HTTP/1.1 (`docs/PROTOCOLS.md` §1, §2, §7): the strict sans-IO request parser with its limits, chunked bodies, the upstream serialisation, responses with the secure headers of `docs/SECURITY.md` §2 and ferrgate's own error pages, and the parser's properties (`check`) |
| `proc/super` | `fg-super`'s decisions (start order, restart with back-off, quarantine, its children's log lines and their budget) and its native program, a skeleton until Ferrix's NS-4a starts service rows |
| `fuzz/` | fuzz targets: the parser under any cutting, the upstream round trip, the path rules |

`cargo xtask check-apps` (Ferrix's) runs the host tests of every crate here. Ferrix's main
repository knows no app: ferrgate relies on its generic native-services capabilities
(`docs/microkernel/NATIVE-SERVICES.md` there) and declares what it needs in its own manifest.
