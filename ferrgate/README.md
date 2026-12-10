# ferrgate

Ferrix's web server for the `max` profile: static files, a reverse proxy with load balancing,
rule-based routing and TLS termination, over HTTP/1.1, HTTP/2, HTTP/3, WebSockets and
WebTransport, as a native Ferrix program in thirteen isolated processes.

**Design only, for the customer's approval and the certification consultant's review: nothing is
built yet.** Start with [docs/DESIGN.md](docs/DESIGN.md).

This folder has no `app.toml` until its first code lands (`docs/PHASES.md`, P1), so `cargo xtask
apps` refuses a checkout of the design branch: it is not to be pinned as it is. The work ferrgate
needs in Ferrix's main repository is listed in its `docs/FERRGATE.md`.
