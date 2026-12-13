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
The DNS name is used for certificate verification and SNI. With just
these four variables, the exact relay leaf is also pinned. Rebuild that
profile after a leaf change. Unset all five variables for serial only.

### Unattended enrollment on an isolated appliance

This opt-in profile needs a dedicated, trusted second BIOS disk. Confirm
GRUB exposes it as hd1, with the boot disk on hd0. Verify this on the
target provider before rollout. A volume visible only to an OS driver
will not work. The native guest has no filesystem or SSH dependency.

Use a separate issuer directory and listener for each appliance. Generate
the device once on a trusted provisioning machine in a private, empty
directory. Generate the issuer keys on the private collector host under a
separate unprivileged issuer account. Neither command overwrites files.

```sh
umask 077
lode-live new-device /secure/provision
# On the issuer host
lode-live new-issuer /srv/lode/guest1
```

1. Install the 512 bytes of `identity.raw` as sector zero of a dedicated
   per-instance disk through a trusted provisioning path. Keep it attached
   across boots and read-only where possible. Never put this seed in the
   boot image, user data or relay directory. Protect or destroy staging
   copies. Do not snapshot or clone this disk. Anyone who obtains a copy
   can impersonate the appliance until revocation.
2. Authenticate the transfer of `device.pub` to the issuer directory.
   Installing this public key authorizes exactly one device for web events.
   Transfer only `issuer.pub` from the issuer to the image builder. This
   tagged bundle holds separate time and issuance public keys.
3. Give the issuer exclusive write access to its directory. Use a
   dedicated group shared with the relay and mode 2750 for the directory.
   Set `device.pub` and `issuer.pub` to 0640 with that group. Keep
   `issuer.key` issuer-owned at 0600. The relay needs group read on
   `current` and connect access to `issuer.sock`. The issuer creates
   these with modes 0640 and 0660. Keep the listener on a private,
   filtered network. Run the two processes under service supervision.
4. Use the four build variables above with a dedicated relay CA and add
   `FERRGATE_LODE_AUTHORITY=/private/build/issuer.pub`. Rebuild. This
   profile authenticates the relay via that CA and DNS name. The supplied
   relay leaf is still checked for DER format at build time. Renewal under
   the same CA and name requires updating the viewer pin and restarting
   the relay. Changing the CA or issuer keys requires rebuilding the guest.

```sh
# Issuer account
lode-live issuer /srv/lode/guest1
# Relay account, separate from the issuer
lode-live serve-auto 192.0.2.10:9443 viewer-ca.pem relay.pem relay.key /srv/lode/guest1 viewer.pem
```

Use the same watch command below. No serial pin is needed. A trusted
provisioner creates the persistent Ed25519 seed. GRUB loads it at boot
and the supervisor hands it to a separate native process, `fg-identity`.
Its only operation signs fixed-format device proofs. The logger generates
a new transport key for every enrollment and renewal. It authenticates
a nonce-bound signed time sample before checking TLS and advances that
time using its monotonic clock. The time sample and fresh challenges
are public. No log records or device proofs travel in cleartext.

The enrollment connection uses TLS 1.3 and ALPN `lode-enroll/1`. Both
keys sign the challenges and requested key under separate domains. The
relay supplies its TLS exporter as an authenticated server challenge.
The unbuffered client cannot independently compare the exporter. Trust
the relay to associate that challenge with the right TLS connection.
The local issuer accepts only the registered device and a fixed
clientAuth certificate profile. It waits for a signed receipt before
atomically replacing the active pin. It handles one request at a time.
The relay verifies the signed device binding, certificate and lifetime,
then requires possession of the exact key over a fresh mTLS connection.

Certificates last 24 hours. Renewal starts at 12 hours with up to 30
minutes of jitter. The single socket reconnects during rotation, which
can interrupt viewers. Restart watch after disconnection. A failed
exchange can reuse a still-valid certificate until the next attempt.
Enrollment retries back off from five seconds to 15 minutes plus jitter.
An uncertain final confirmation makes the next attempt eligible within
five seconds. TCP has its own reconnect backoff of up to 30 seconds plus
jitter. No valid identity means no remote stream. HTTP and serial stay
independent.

Remove `device.pub` to revoke. The relay rechecks the active lease every
second and closes a revoked or expired guest connection. Remove `current`
before reauthorizing a recovered device. For suspected compromise,
provision a new seed and public registration. Protect the issuer host,
clock, boot path, hypervisor and DMA environment. This diagnostic profile
has no hardware attestation or protection against disk cloning.

Use `python3 tools/common/test/lode-bios.py --auto` for the KVM test with
a disposable identity disk, issuer restart, reboot and active revocation.
Run it separately from the manual test since both use the same ports.

### Manual alternative for one logger generation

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
The logger checks time, hostname, chain and the configured trust policy
before releasing events. The 15-second HTTP sweep excludes only this outbound connection.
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
