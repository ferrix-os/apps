# ferrgate on Oracle Cloud, its web key in Oracle's vault

`fg-keys-oci` takes the TPM key holder's place: the web key stays in an HSM
key of Oracle's vault, and each TLS handshake's transcript digest is signed
there. The machine proves itself with its instance certificate, which the
metadata service hands out and replaces; a dynamic group and a policy in the
tenancy say that this machine may sign with this key and nothing else.

| File | What |
| --- | --- |
| `src/` | the program, a workspace of its own because the login needs RSA (`deny.toml`, D-5) |
| `build.sh OUT` / `build.sh test` | build it for Ferrix / run its host tests |
| `service.toml`, `ferrgate.fgconf.toml` | the service and its configuration |
| `site/` | the page of demo.ferrix-os.org; its figures are `fg-status`'s |
| `publish.py` | make a publisher's key, and sign a site for a running machine |
| `overlay.py PROGRAM SITE CHAIN SETTINGS` | put all of it into this checkout's `app.toml` for one image build; never commit that |
| `mock.py`, `test.sh` | the vault, login, metadata, bucket and resolver as a stand-in, and the app test `oci` that `overlay.py --test` adds |

The settings file has at least six lines: `metadata`, `resolver`, `identity`,
`vault` (each `host:port`, the first two as addresses), `key` (the key's OCID)
and `root` (base64 DER of the one root Oracle's certificates must come from).
None is a secret, and the private key exists nowhere outside the vault.

## What changes while it runs

With `store` (`host:port`), `bucket` (`namespace/bucket`) and `publisher` (a
public key, which `publish.py key` makes) the unit looks into a bucket once a
minute, and the units that serve ask it every 15 seconds:

| Object | What becomes of it |
| --- | --- |
| `site.fgs` | the site from then on. `publish.py sign` makes it: compressed, bundled, and signed by the publisher, so whoever can write to the bucket still cannot change a page. The image keeps its own site and serves that until the first look; only a site signed later than the image was made replaces it |
| `chain.pem` | the certificate chain for new connections, if it is for the key in the vault, valid now, and newer |
| `renew` | a renewal before it is due, once: the object holds the moment of the wish, seconds since the epoch (`date +%s`) |
| `access-TIME.jsonl` | the access log, normally written every ten minutes. For 30-day archive retention, set a 30-day expiry on the bucket's `access-` prefix. |
| `system-TIME.jsonl` | what the machine itself printed, from the kernel's log: the kernel, every unit and the Linux side with its logins. Written every five minutes, and five seconds after a line that holds `log-prompt` if the settings have it. Each line has its number, `lost` when numbers before it are missing, and `kernel` when the kernel vouches for who wrote it; Linux can add lines and take none back. The unit reads the log by its service's `reads-log`; without that, or on a kernel without the call, there is none |

With `acme` (`host:port/path` of an authority's directory), `acme-root` (its own
root, base64 DER), `account` and `account-key` (a second key in the vault, and
its public point: never the web key) and `names`, the certificate is renewed
when two thirds of its time are over: the authority's question is answered on
port 80 by `fg-status`, the request is signed in the vault, and the new chain is
kept in the bucket for the next start. After a failure it tries again in an
hour, then in two, at most a day later. The machine's clock is the hypervisor's
and trusted for this.

The login must then also be allowed to read and write objects of that one
bucket and to sign with the second key. These two services take no
post-quantum exchange, so what is said to them, all of it public but the log,
goes over P-384; the login and the vault are never spoken to that way.

`../../../.github/workflows/watch-demo.yml` asks for the page from outside.

## Limits and figures

Without a login or the vault, a handshake fails and the visitor gets no page;
the signer logs in again by itself. It signs at most 16 times a second and
keeps one connection to the vault. It sends from ports 61100 to 61199, on which
nothing listens.

The figures at `/metrics/now.json` are counts each unit made itself, so a unit
that restarts starts again at zero. `/metrics/history.json` has the whole
uptime in at most 240 moments: when they are full, every second one goes.

HTTP/3 needs UDP 443 open in the
cloud's network rules too.

### Reading TCP memory

The demo's **TCP memory** section compares the network unit's memory with
the number of TCP stream sockets. In `/metrics/now.json`, look under
`units.net` while `live` is true. Once a second, `fg-net` counts all
`tcpStreams` and subtracts the following groups.

* `open` counts connections held by the service.
* `tcpPending` counts handshakes, ready sockets and clients waiting for a place.
* `tcpClosing` counts sockets the service gave back to TCP, including TIME-WAIT.

The remainder, `tcpUnaccounted`, should be zero. A failed handshake that
leaves the listener's queue without reaching cleanup increases it by one.
`fg-net: TCP memory` appears in the log when the count first becomes
positive and when it returns to zero. The history keeps `netMemory`,
`tcpStreams` and `tcpUnaccounted` together. A missing reading is `null`.

`tcpUnaccountedBytes` estimates the heap blocks for those socket records
using the native allocator's size class. It excludes table nodes and
buffers. `tcpRxQueued` and `tcpTxQueued` count unread and unacknowledged
payload bytes across all streams. The allocator keeps freed blocks for
reuse, so unit memory can stay high after the socket count drops.

`/metrics/history.json` also has a separate `tcpEvents` ring. Each pair
gives uptime in milliseconds and the unaccounted count when it first
rose above zero or returned to zero. The latest 64 transitions last up
to 30 days. `tcpEventsOverwritten` counts early evictions. Chart
compaction and access log traffic leave this ring alone.

### Access log memory

HTTP and HTTP/3 each queue up to 32 KiB or 512 complete lines. The relay
forwards each batch directly. The upload ring holds up to 512 KiB or
8,192 lines. Across the three access rings this allows 576 KiB of payload
and 144 KiB of line metadata on a 64-bit build, excluding temporary
messages and requests still awaiting an answer.

Each ring discards the oldest whole lines first when either
limit is reached and expires lines at 30 days of elapsed time. Successful
writes free the queued space for reuse. Failed sends at the source and
failed uploads leave the lines queued for retry. A restart clears the rings.

The dashboard reads `logLost` from the HTTP, HTTP/3, status and upload
units in `/metrics/now.json`. These count discarded lines at each stage,
including relay writes that failed. The upload unit also reports
`logQueuedBytes`. Uploaded objects have a separate bucket lifetime.
