# ferrgate

Ferrix's web server for the `max` profile: static files, a reverse proxy with load balancing,
rule-based routing and TLS termination, over HTTP/1.1, HTTP/2, HTTP/3, WebSockets and
WebTransport, as a native Ferrix program in thirteen isolated processes.

**Design only, for the customer's approval and the certification consultant's review: nothing is
built yet.** Start with [docs/DESIGN.md](docs/DESIGN.md).

This folder has no `app.toml` until its first code lands (`docs/PHASES.md`, P1; its draft is
`docs/MANIFEST.md`), so `cargo xtask apps` refuses a checkout of the design branch: it is not to be
pinned as it is. Ferrix's main repository knows no app: ferrgate relies on its generic
native-services capabilities (`docs/microkernel/NATIVE-SERVICES.md` there) and declares what it
needs in its own manifest.
