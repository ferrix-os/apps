# ferrgate

Ferrix's web server for the `max` profile: static files, a reverse proxy with load balancing,
rule-based routing and TLS termination, over HTTP/1.1, HTTP/2, HTTP/3, WebSockets and
WebTransport, as a native Ferrix program in thirteen isolated processes.

The design is [docs/DESIGN.md](docs/DESIGN.md); the MVP's plan is [docs/PHASES.md](docs/PHASES.md)
§2.1. The first code is MVP.6's TLS: the crypto interface and provider A (`crypto/`), the key
holder's protocol (`lib/keyproto`), the key holder (`proc/keys`) and the TLS process's logic
(`proc/tls`), libraries with host tests and no program yet. Outside crates are vendored in
`third_party/` by `tools/vendor.py` and built offline (DEPENDENCIES.md §5). Ferrix's main
repository knows no app: ferrgate relies on its generic native-services capabilities
(`docs/microkernel/NATIVE-SERVICES.md` there) and declares what it needs in its own manifest.
