# Reading Ferrgate logs on the Linux-free BIOS image

The `--linuxless-web` build packages `net`, `web`, `signer` and `fg-lode` together. The supervisor starts web first. Logging attaches asynchronously and can miss early events. There is no runtime switch. Rebuild the guest with the pinned apps revision and publish the matching dashboard and gateway together. Older guests have no log channel. The [managed service design](LOGS-AND-LODE.md) describes the separate max profile.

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
