# ferrgate: its manifest, as a design example

Part of the ferrgate design ([DESIGN.md](DESIGN.md)). Design only: **this is not a live
`app.toml`**. It is written here, in a document, so that no tool reads it before ferrgate has code;
P1 turns it into `ferrgate/app.toml`.

It uses the schema of Ferrix's generic native-services design
(`docs/microkernel/NATIVE-SERVICES.md` §3, items NS-4, NS-5, NS-10), which names no app. Every value
is a string, a boolean or an array of strings, as `ferrix-pkg`'s manifest reader takes them.
Whether the platform grants each line is the image's decision within the platform's policy
(NATIVE-SERVICES §4.2-§4.3); a deployment can narrow it with a grants file.

## 1. The draft

```toml
# ferrgate, an app (docs/APPS.md): Ferrix's web server for max, a native service
# (docs/microkernel/NATIVE-SERVICES.md). Design: ferrgate/docs/DESIGN.md.

[package]
name = "ferrgate"
version = "0.1.0"
description = "ferrgate: static files, reverse proxy, rule-based routing and TLS termination, as a native service"
license = "MIT OR Apache-2.0"          # its own code; the vendored crates' licences are added (DEPENDENCIES.md §2)
abi = "native"
arches = ["x86_64", "aarch64"]
depends = []

# The two units' images and the eleven handed images, from the cargo build.
[[package.files]]
from = "fg-super"
to = "sbin/ferrgate"
mode = "755"

[[package.files]]
from = "fg-keys"
to = "sbin/ferrgate-keys"
mode = "755"

[[package.files]]
from = "usr/lib/ferrgate"              # fg-config, fg-net, fg-tls, fg-quic, fg-http, fg-files,
tree = true                            # fg-proxy, fg-cache, fg-auth, fg-acme, fg-metrics
to = "usr/lib/ferrgate"

[build]
kind = "cargo"

[image]
default = false                        # an image carries it only when asked (--app ferrgate)

[check]
host-tests = true

[service]
restart = "up-to 5"
level = "8"
window = "shared"                      # "own" once the platform can split the frame (ND-5, D-15)

[[service.unit]]
name = "keys"
image = "sbin/ferrgate-keys"
order = "early"                        # before super, so the first handshake has its signer
promise = "8MiB"
limit = "8MiB"

[[service.unit]]
name = "super"
image = "sbin/ferrgate"
order = "normal"
promise = "1536MiB"                    # the sum of PROCESSES.md §6.1's defaults, rounded up
limit = "1536MiB"
handed = ["config", "net", "tls", "quic", "http", "files", "proxy", "cache", "auth", "acme", "metrics"]

[[service.image]]
name = "config"
file = "usr/lib/ferrgate/fg-config"
# ... one [[service.image]] for each of the eleven, as above

[[service.link]]
from = "super"
to = "keys"
name = "keys"

[[service.port]]
unit = "super"
protocol = "tcp"
port = "80"

[[service.port]]
unit = "super"
protocol = "tcp"
port = "443"

[[service.port]]
unit = "super"
protocol = "udp"
port = "443"
ephemeral = "4096"                     # fg-proxy's and fg-acme's outbound connections

[[service.port]]
unit = "super"
protocol = "tcp"
port = "9100"                          # metrics, bound by the configuration to an internal address

[[service.grant]]
unit = "super"
name = "content"
volume = "data"
dir = "services/ferrgate/content"
mode = "ro"

[[service.grant]]
unit = "super"
name = "state"
volume = "data"
dir = "services/ferrgate/state"
mode = "rw"

[[service.grant]]
unit = "keys"
name = "store"
volume = "data"
dir = "services/ferrgate/keys"
mode = "rw"

# App tests (NATIVE-SERVICES §10): QEMU rows that live here and run through Ferrix's gate,
# `cargo xtask test-app --app ferrgate --test NAME --kernel-profile max`.
[[test]]
name = "start"
profiles = ["max"]
arches = ["x86_64", "aarch64"]
memory = "2048"
guest = "ferrgate-probe start"
expect = ["ferrgate-probe: every child ready", "ferrgate-probe: handle tables as designed"]
timeout = "300"

[[test]]
name = "static"
profiles = ["max"]
arches = ["x86_64", "aarch64"]
memory = "2048"
host = "tests/static.sh"               # drives the guest through xtask's gateway with curl
tools = ["curl"]
expect = ["static: PASS"]
timeout = "600"

# ... tls, proxy, h2, h3, ws, wt, acme (tools: pebble), reload, limits, isolation, restart,
# each as VERIFICATION.md §3 describes, with its [[test.control]] patches.
```

## 1a. The MVP's subset

The MVP (PHASES.md §2.1) uses only what Ferrix's MVP items give (NATIVE-SERVICES.md §11.1): the two
units, the eleven handed images cut to the MVP's six (`config`, `net`, `tls`, `http`, `files`,
`proxy`), a **data image** `site` (the sealed bundle with the configuration, the certificate
chain and the content, handed to `super`), the `super`-`keys` link, ports TCP 80 and 443 and a
**fixed outbound range** declared instead of `ephemeral` (`ports = "61000-61999"`, which the generator
checks against `linuxd`'s range), one grant (`keys`'s `store`, NS-13), the promises, the restart rule,
and the tests `start`, `static`, `tls`, `proxy`, `limits`, `isolation`. No `level` or `window` (the
manager's default for service rows), no `content` or `state` grant, no UDP 443, no metrics port.

## 2. What the platform should refuse in it, and does not need to

The draft asks for nothing NATIVE-SERVICES §3.2 forbids: no device, no job but its own, no link
outside the app, no kernel log or tokens, no level above the services' range. Its two `rw` grants
are under `services/ferrgate/`, the policy's default prefix; its `ro` content grant is too, and a
deployment that keeps its sites elsewhere grants that directory in its grants file.

## 3. What changes the platform's review

Changing this manifest changes the generated description of every image that carries ferrgate; the
Ferrix commit that bumps the `apps` pin then carries the rendered difference for the data review
(NATIVE-SERVICES §4.4). ferrgate's code is not reviewed by the platform's consultant (QM, D-21).
