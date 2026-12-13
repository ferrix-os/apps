# Reading Ferrgate logs on the Linux-free BIOS image

The `--linuxless-web` build packages `net`, `web`, `signer` and `fg-lode` together. The supervisor starts web first. Logging attaches asynchronously and can miss early events. There is no runtime switch. Rebuild the guest with the pinned apps revision and publish the matching dashboard and gateway together. Older guests have no log channel. The [managed service design](LOGS-AND-LODE.md) describes the separate max profile.

## Optional outbound live feed

The Linux-free diagnostic image can send sampled web events directly to
a private Lode relay. The serial stream remains available. No SSH, Linux
ABI, guest filesystem or new inbound port is required. The host viewer
is the `lode-live watch` command. The feed carries fixed web event fields.
It cannot retrieve older console output or change device log levels.

### Prepare an image and a relay

Use the matching Ferrix and apps revisions. Build the host binary with
`cargo build --locked --release --bin lode-live` in the Ferrix
`src/user/system/linux/lode-net` workspace. Provision a private Ed25519
relay certificate with the correct DNS SAN, its key, a separate viewer
certificate and key, and the issuers. Keep the CA signing keys offline.
Give each private key only to its own role. Restrict private keys to
mode 0600. Limit the listener to a private interface and restrict the
guest's egress to the configured endpoint.

Alongside the usual BIOS build environment, set these four values.
The addresses below are examples. Use absolute paths to individual
DER certificates. Convert PEM with `openssl x509 -in relay.pem -outform DER -out relay.der`.

```sh
export FERRGATE_LODE_ADDR=192.0.2.10:9443
export FERRGATE_LODE_NAME=logs.example.org
export FERRGATE_LODE_CA=/private/build/relay-ca.der
export FERRGATE_LODE_SERVER=/private/build/relay.der
bash tools/common/test/bios.sh --linuxless-web
```

The address selects one outbound IPv4 destination at build time.
The DNS name is used for certificate verification and SNI. Only the
issuer and exact server leaf are included. A relay leaf change requires
a new image. Unset the four variables and rebuild for serial only.

### Enroll one logger generation

At startup the logger generates a fresh Ed25519 key from kernel random
bytes. The guest signs a client-only certificate valid for seven days.
The supervisor prints its public DER as a single line beginning with
two spaces followed by `lode-pin `. **The trusted private console is the
enrollment authority.** Verify that the line belongs to the intended
machine and current boot. Copy only its hexadecimal value to a protected
file named `boot.hex`. Never accept the pin from a web page, application
log, untrusted capture or a network peer. Without trusted console access,
leave the relay disabled.

Start the relay under a dedicated unprivileged user. The relay takes a
viewer CA, its own server identity, the boot pin and one viewer leaf.
The viewer runs elsewhere with its own key and the pinned relay leaf.

```sh
lode-live serve-bios 192.0.2.10:9443 viewer-ca.pem relay.pem relay.key boot.hex viewer.pem
lode-live watch 192.0.2.10:9443 logs.example.org relay-ca.pem viewer.pem viewer.key relay.pem web info
```

The relay verifies the boot certificate only against itself. It checks
the viewer independently against its own CA and exact leaf. All roles
use TLS 1.3 and mandatory ALPN `lode-live/1`. No client private key is
stored in the image. A TCP reconnect reuses the process identity.
A reboot, logger replacement or web replacement requires new enrollment.
Schedule a controlled restart and fresh enrollment before seven days.
There is no automatic certificate renewal. Stop and restart the relay
with updated pins to revoke access. The BIOS wall clock is not trusted
time. Implausible time disables enrollment, and clock skew can prevent
connection. Enforce certificate expiry at the relay with a reliable
clock. This image uses the existing unisolated diagnostic DMA profile.
It provides no attestation or protection against a hostile hypervisor.

### Limits and recovery

Only `web info` subscriptions are accepted. Each request expires within
60 seconds unless renewed. No event stream leaves the guest when no one
is watching. A 45-second heartbeat keeps the connection alive. New demand
can replay up to 32 projected records from the last 30 seconds. A reconnect
can repeat records. The projection preserves sequence, timestamp, priority,
event class, HTTP status and a limited loss counter. It excludes paths,
addresses, headers, payloads and free text. Read the dashboard for producer
losses. The live feed is not durable and cannot prove delivery.

Web owns the existing network stack and pumps encrypted bytes over a
dedicated channel. The supervisor grants read, write and wait on that
channel. Neither endpoint has transfer rights and both sides reject
messages containing handles. The original one-way log pipe is unchanged.
The logger checks time, hostname, chain and relay pin before releasing
events. The 15-second HTTP sweep excludes only this outbound connection.
Setup retries every five seconds. TCP retries with jitter and exponential
backoff. Temporary queue pressure can drop events or reset TCP. A poisoned
channel after attachment can require logger replacement and re-enrollment.
The web and serial paths continue independently.

For a disposable x86-64 KVM build with the usual test site certificate,
SPKI, BIOS tooling and absolute `CARGO_TARGET_DIR`, run
`python3 tools/common/test/lode-bios.py` from the Ferrix root. It rebuilds
the diagnostic image using temporary relay credentials. It uses loopback
ports 28471 and 29443, checks HTTP status events, denies a driver
subscription, waits across a heartbeat and restarts the relay. Do not
publish this test image.

## Collect the stream

Capture the guest console on a trusted host. With QEMU, set its existing serial destination to `-serial file:/private/path/boot.log` at launch. Use a directory restricted to the operator. With a hosted VM, use its private serial console capture. Lode records go only to the serial transmit queue. Keep serial access private. The framebuffer and kernel history omit these records.

From the capture directory, follow Lode JSON records with

```sh
tail -F boot.log | sed -un 's/^.*lode  *\({.*}\)\r*$/\1/p' | jq --unbuffered -c .
```

To group historical errors by protocol, status and route category, run

```sh
sed -n 's/^.*lode  *\({.*}\)\r*$/\1/p' boot.log |
  jq -r 'select(.MESSAGE_ID == "ferrgate.access" and (.FG_STATUS | tonumber) >= 400) | [.FG_PROTOCOL,.FG_STATUS,.FG_ROUTER,.FG_METHOD] | @tsv' |
  sort | uniq -c | sort -nr
```

The native receiver uses `ferrix-lode-core` records and its JSON formatter. The guest has a volatile delivery queue. Keep and rotate captures on the host for historical queries. There is no on-disk guest journal, public log endpoint or Linux journal socket.

## Interpret the fields

- `ferrgate.access` records a prepared HTTP/1 or HTTP/3 reply. `FG_STATUS` is the final code. Delivery to the client can still fail. Gateway-generated replies do not reach the guest.
- `FG_METHOD` distinguishes GET, HEAD, other and unknown. `FG_ROUTER` is a fixed category derived from the first canonical path segment. It distinguishes root, static, metrics, health, control, other and unknown. Raw URLs, query strings, peer addresses, headers, bodies and key material never enter this format.
- `ferrgate.ops` reports logger attachment, TLS and QUIC failures, lost records and packet discard deltas. Group by `FG_REASON` and sum `FG_COUNT`. A backlog or allocation refusal warrants investigation separately from unmatched TCP or unbound UDP. Packets may arrive without any HTTP request.
- `FG_CHANNEL` names the configured input. Only `_FERRIX_PROCESS` and `_FERRIX_JOB` come from kernel sender metadata. Normal QUIC closes and stream cancellations have separate reason codes.
- `FG_MONOTONIC_US` is the producer timestamp in microseconds since guest boot. Lode stamps receipt separately. Sequence numbers restart with the receiver. This version does not measure individual request duration or assign distributed trace IDs.

## Local INTEREST

At 32 pending lines the receiver may ask the supervisor to reduce successful
access samples. Serial enqueue failure triggers the same policy. The
supervisor accepts only a fixed hint, sets its own expiry of at most two
seconds, and sends at most one update per second on the existing status
FIFO. Web skips access statuses below 400 before encoding them during that
interval. Filtered samples do not increase the loss counter. Operational
events and HTTP errors retain their existing budgets. Reattachment clears
the lease. This uses no reverse rights on the record channel and exposes
no remote control. Use matching kernel, runtime and apps revisions.

## Delivery and recovery

The supervisor hands web a write-only channel tagged `FX-LODE1`. Its peer goes to the receiver with read and wait rights. Each 32-byte `FGL1` message carries fixed numeric codes and counters. The receiver has no NIC or signing handle. A separate supervisor channel carries formatted output. The console drain accepts at most two printable records of up to 1024 bytes per 100 ms tick and excludes them from the kernel log ring.

Web buffers up to 32 replies per connection dispatch. Its normal budget is 16 records per second, with the last three slots withheld from replies below 500. A separate loss summary retries after a failed send. The receiver buffers up to 64 formatted lines in addition to the bounded kernel channels. Web continues on a full pipe. On the dashboard, `logDropped` counts web-side losses since web started. It cannot detect records lost later in the receiver or by the host console. The separate `serialDrops` counter counts whole records rejected at serial enqueue since boot, including when interrupt-driven serial output is unavailable. Neither counter detects loss downstream of the guest. Use the HTTP counters for unsampled totals. Upgrade kernel and apps together because the sample grew from 33 to 34 words.

The supervisor replaces both channels after receiver exit, a malformed channel head or web replacement. It waits five seconds and limits launch attempts to three per minute. `logResets` counts retired generations since boot. Queued records can be lost at each reset, and this counter cannot tell how many were lost. Check the Lode row for uptime and restarts. If records stop, inspect the console for receiver errors, compare web and Lode uptimes, and check loss counts before interpreting silence as a lack of traffic.
