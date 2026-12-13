# ferrgate: processes, handles and the network path

Part of the ferrgate design ([DESIGN.md](DESIGN.md)). Design only. Read against
`develop` 3042e1065: `docs/MICROKERNEL.md`, `docs/microkernel/BOOT-AUTHORITY.md`, K1, K2, K4,
K6, K7, K9, K11, K12, K14, K15, K16, M8, BTRFSD, `src/lib/proto/native-abi`,
`src/user/system/native/{partmgr,netd,lode,btrfsd}`, `src/kernel/src/boot_authority.rs`,
`first_rows.rs`, `src/lib/network/{net,nettcp,netwire}`, `docs/NET-RING.md`.

## 1. What the native ABI gives a program today, and what it does not

What ferrgate is built from, as the tree has it (each read in `nr.rs` and the K-documents):

| Need | Native ABI today | Used for |
|---|---|---|
| Processes | `PROCESS_MAKE` 0x10A0, `PROCESS_RUN` 0x10A1 and `ferrix-process-builder` (K15); `PROCESS_CREATE` and `PROCESS_START` are compiled out of `personality=user` | the supervisor builds each child from a sealed image |
| Jobs and memory | `JOB_CREATE`, `JOB_KILL`, `JOB_SET_LIMIT` with `JOB_RESERVE` (K12), every kernel object from the job's promise under `kernel_memory=retyped` (K16) | one job per child, a promise and a limit each |
| Messages | channels (`CHANNEL_*`, 64 KiB and 64 handles a message, 256 queued, `types.rs`, `object/channel.rs`); the kernel's attested sender, process and job, on every message (K6, `CHANNEL_READ_ATTESTED` 0x1014) | control protocols |
| Bulk data | VMOs (`VMO_CREATE`, `VMO_MAP`, `VMO_READ`/`WRITE`), `VMO_HOLD` 0x10C4 so a mapped peer's memory cannot be decommitted under a reader (BTRFSD BD.2, `personality=user` only) | the byte rings between processes |
| Waiting | ports (`PORT_CREATE`, `PORT_QUEUE`, `PORT_WAIT`, `OBJECT_WAIT_ASYNC`), timers (K10, `TIMER_*` 0x1071-0x1073), address waits (K5) | each process's event loop |
| Threads | `THREAD_CREATE` 0x1099 (btrfsd uses it) | shards that want more than one processor |
| Faults | exception channels (K4): `SUPERVISE` on a job handle from `job_create` | the supervisor hears its children's faults |
| Charging | `CHARGE_TICKET` 0x1070 (K7): memory a server holds for a request charged to the client | `fg-files`, `fg-cache` |
| Time | `CLOCK_READ` 0x10B5: 0 monotonic, 1 realtime | timeouts; certificate validity, logs |
| Entropy | `RANDOM_FILL` 0x10B6: the kernel's ChaCha20 generator (`src/kernel/src/random.rs`) | every key, nonce and connection id |
| A log line before `lode` | `DEBUG_WRITE` 0x10B0 on the debug log's handle, bounded and rate-limited (BOOT-AUTHORITY §3) | the supervisor's first lines |

**What it does not give: a socket.** There is no network call in the native ABI. Under
`personality=user` the IP stack (`ferrix-net`, `nettcp`, `netwire` in `src/lib/network`) runs
inside `linuxd`, which speaks the net ring (`docs/NET-RING.md`) to a driver or to `netd`. `netd`
(M8 §2) is a link-level switch: it gives each Linux partition a NIC-shaped ring, `eth0` with the
wire's own MAC to the first and `int0` to the others, and it is in test images only
(`FERRIX_TEST_NETD`); no profile ships it. So a native program on `max` today cannot reach the
network at all, and the customer's "no `linuxd` in its path" rules out borrowing `linuxd`'s
sockets. Ferrix's generic native-services design (`docs/microkernel/NATIVE-SERVICES.md`, its item
NS-6) gives any app steered ports; §3 says what ferrgate declares and runs over them.

**What else it does not give**:

* No way for a native program to be started by anyone but the kernel, the partition manager,
  `devmgr` or a native process holding a job and a sealed image. Init cannot start native
  services under a user kernel (`PROCESS_CREATE` is compiled out; that is why `lode` does not
  start, `LOGS-AND-LODE.md` §6). NATIVE-SERVICES.md (NS-4, NS-5) makes any app's declared units
  rows the partition manager starts; §2 says what ferrgate declares.
* No file system for a native program except a `btrfsd` channel, and `btrfsd` serves one client,
  `linuxd`, over channels the kernel makes (BTRFSD §3; BD.3's mount rows are not built).
  NATIVE-SERVICES.md §6 (NS-7) gives grants by manifest; `ROUTING.md` §3 uses them.
* No way to tell whether the kernel's random generator was seeded: `random.rs` answers every read
  on a machine with no seed and says so only in the boot log. NATIVE-SERVICES.md §8 (NS-3) asks for
  a way to read it; `TLS.md` §5.4 relies on it.

## 2. Who starts ferrgate, and with what

### 2.1 Two units, by manifest

Ferrix's main repository knows no app. It provides native services generically
(`docs/microkernel/NATIVE-SERVICES.md`): an app declares **units** in its `app.toml` (the processes
the partition manager starts from measured description rows), **handed images**, ports, storage
grants, budgets, a level and a restart rule; the image build generates the rows; a checker holds
them to the platform's policy; the manager starts them as it starts `btrfsd`. ferrgate's
declaration is [MANIFEST.md](MANIFEST.md). In short:

* **Two units**: `super` (`fg-super`, the supervisor) and `keys` (`fg-keys`, the key holder).
* **Why the key holder is a unit of its own.** If the supervisor started `fg-keys`, a compromised
  supervisor could seal a VMO of its own making and start it as `fg-keys` with the key store's
  channel: the keys would be one bug away. As a unit, `fg-keys` is started by the manager from a
  measured image and holds its store's grant itself; the supervisor holds only a door to it, the
  same door every other client has (`TLS.md` §5). The manager restarts it by its row's rule.
* **Eleven handed images** go to `super`, sealed by the kernel with their digests in its row, from
  which it builds the other processes in its own job (K15's builder).
* **A link** `super` to `keys`, which the manager makes and keeps across either's restart.
* **Grants**, **ports** and **budgets** as MANIFEST.md lists them; every unit gets its job, the
  debug log and a `lode` door without asking.

### 2.2 The alternatives, and why not

| Alternative | Why not |
|---|---|
| One unit, the supervisor starting `fg-keys` itself | the forged-key-holder attack above |
| Thirteen units, the manager starting every process | the manager would supervise ferrgate's shard counts, internal restarts and reloads: per-app policy in the certified manager, and thirteen rows to review as data |
| init starts it as a `Type=native` unit | init is a Linux program under `linuxd`: `linuxd` in ferrgate's start path and authority (and init cannot start native processes under a user kernel) |
| `devmgr` starts it | `devmgr` holds every device's authority; a web server is not a driver |

### 2.3 What `super` holds

| Handle | Rights | From | For |
|---|---|---|---|
| its job | `JOB` with `RESERVE` under `kernel_memory=retyped` (NATIVE-SERVICES §3.4's `SERVICE` table) | the manager | the children's jobs and promises |
| the eleven handed images | `IMAGE_RIGHTS` (sealed) | the manager | `ferrix-process-builder` |
| the debug log | `WRITE` | the manager | lines before `lode` answers |
| its `lode` door | `CHANNEL` | the manager | per-child log channels (`LOGS-AND-LODE.md` §6) |
| the link to `keys` | `CHANNEL` | the manager | per-client signing channels it asks `fg-keys` for (§4.3) |
| its network link | `CHANNEL` | the kernel, through the manager | handed to `fg-net` whole: the control channel `netd` opens ferrgate's ring on (§3) |
| the `content` grant(s) | `CHANNEL` | `btrfsd`, through the manager | handed to `fg-files`: read-only mounts of the site roots |
| the `state` grant | `CHANNEL` | `btrfsd`, through the manager | narrowed (§2.4) for `fg-config` (configuration, last good plan) and `fg-acme` (orders, certificates) |
| its bootstrap | `CHANNEL` | the manager | READY; nothing else |

**It holds no device, no root job, no handle to `linuxd`, `devmgr` or a safety partition**, and
the platform's policy refuses a manifest that asks for one (NATIVE-SERVICES §3.2).

### 2.4 Storage, as ferrgate uses the platform's grants

NATIVE-SERVICES §6 (NS-7) gives grants with a read-only mode enforced by `btrfsd`, a wall at the
channel's root and `NARROW`. ferrgate asks for: `content` (read-only, the site roots) and `state`
(read-write, `services/ferrgate/state`) for `super`, and `store` (read-write,
`services/ferrgate/keys`) for `keys`. `super` narrows `state` into `config/` (read-only for
`fg-config`, with `config/last-good/` read-write) and `acme/` (read-write for `fg-acme`); `keys`'s
store never passes through `super`. **The MVP** has only `keys`'s `store` (Ferrix's NS-13, the first
slice of NS-7: one read-write grant on a volume `linuxd` does not mount, since the initramfs, which
`linuxd` holds whole, may hold no secret, BA.7). Its configuration, certificate chain and content
come in a sealed data image handed to `super` (`ROUTING.md` §3.6; 11576 M2): nothing in it is secret.
`content` and `state` grants come with NS-7b, after the MVP.

## 3. The network path

### 3.1 Ports, steered by the platform

NATIVE-SERVICES §5 (NS-6) steers any declared TCP and UDP port, an assigned ephemeral range and
the ICMP errors about them from `netd` to the declaring unit's ring; one MAC, one address, the
Linux side's one DHCP client, as the customer's "one machine outside" (2026-11-04) requires;
`linuxd` refuses to bind a steered port. ferrgate declares, for `super` (which hands the link to
`fg-net`): TCP 80 and 443, UDP 443, the metrics listener's port (TCP 9100 by default), and 4,096
ephemeral ports for `fg-proxy`'s and `fg-acme`'s outbound connections. A listener in the
configuration on a port the image did not grant is a validation error (`CONFIG.md` §5.1 rule 4).

### 3.2 Why steering, for ferrgate (D-1)

| Option | For ferrgate |
|---|---|
| **Steered ports** (the platform's proposal, ND-1) | ferrgate shares the machine's address with the Linux side; the address comes from the image's build input or from `netd` (ND-1b) |
| The service owns `eth0` | a dedicated web appliance: ferrgate's `fg-net` would run DHCP; the Linux side reaches only the internal link |
| A second MAC and address | reverses "one machine outside" |
| A system-wide native socket server (ND-8) | `fg-net` is written so that it could become one |

### 3.3 `fg-net`: Ferrix's own stack, as a process

`fg-net` runs `ferrix-net`'s `Stack` (`src/lib/network/net`), the value `linuxd` already runs:
"a `Stack` holds no lock, no clock, no thread and no device", driven by `receive`,
`poll_transmit`, `poll_at` and `on_timer`, with `nettcp` (RFC 9293, RFC 5681, RFC 6582) and
`netwire` underneath, host-tested and fuzzed (`netwire_parse`, `nettcp_state`, `net_input`). That
is Ferrix's code, written for this tree, not a web server's: reusing it is the customer's "own"
and spares a second TCP implementation. Over it, `fg-net` serves its clients a small socket
protocol on channels and byte rings (§4):

* **Listeners** belong to the plan: `fg-net` opens exactly the plan's TCP and UDP listeners on
  the steered ports and hands each accepted TCP connection to the `fg-tls` shard (or, for a clear
  listener, the `fg-http` shard) the plan names for that listener, and each UDP datagram on a QUIC
  listener to the `fg-quic` shard its connection id names (§5.3).
* **Outbound connections** are capabilities: `fg-proxy` may connect only to the plan's upstream
  addresses and ports, `fg-acme` only to its resolver and the CA's addresses it resolved (re-checked
  against the CA host's name by `fg-acme`'s TLS), and nobody else may connect at all. A request
  outside the client's set answers `ACCESS_DENIED` and is logged.
* **Per-connection buffers** are small and fixed (the plan's `tcp.receive_window` and
  `tcp.send_buffer`, 64 KiB each by default), so a slow reader costs its own window, never
  another's.
* **SYN flood**: SYN cookies (RFC 4987 §3.6) once the half-open table is over its bound; the
  table's bound is the plan's.
* It parses no TLS, no QUIC beyond the destination connection id of a short header (§5.3), and
  no HTTP.

## 4. Processes

### 4.1 The table

All are native, `no_std` and `alloc` on `ferrix-rt`, each in a job of its own under the
supervisor's job, each with a K12 promise and a limit from the plan (§6). "Shards" are processes
of one image started more than once; "groups" are the isolation groups of §4.4.

| Process | Image | Count | Reads from the network | Holds (beyond its bootstrap, its log channel and its plan part) | Never holds |
|---|---|---|---|---|---|
| `fg-super` | `ferrgate` | 1 | nothing | its job (`JOB`, `RESERVE`), the children's images, the doors and links of §2.3, each child's job (`JOB_CREATED`, so `SUPERVISE`: an exception channel per child) | keys, sockets, files |
| `fg-config` | `fg-config` | 1 | nothing | read-only `config/` and read-write `config/last-good/` (narrowed state link) | everything else |
| `fg-net` | `fg-net` | 1 (2 threads) | **frames** | the net link's control channel and ring; one socket channel per client process | keys, plaintext of TLS flows, files |
| `fg-tls` | `fg-tls` | per group, 1-N shards | TLS records | traffic keys of its connections; its group's certificate chains; a signing channel to `fg-keys` for its group's keys, purpose `tls13-server` (and `acme-tls-alpn` while a challenge runs); rings to `fg-net` and to its group's `fg-http` | private keys, files, upstreams |
| `fg-quic` | `fg-quic` | per group, 1-N shards | QUIC packets | as `fg-tls`, plus its Retry-token and stateless-reset keys (generated at its start, `RANDOM_FILL`) | as `fg-tls` |
| `fg-http` | `fg-http` | per group, 1-N shards | HTTP/1.1, HTTP/2, HTTP/3 frames, WebSocket and WebTransport framing (plaintext) | rings to its TLS/QUIC peers; request channels to `fg-files`, `fg-proxy`, `fg-auth`, `fg-cache`, `fg-acme` (challenge lookups) | keys, files, sockets, credential stores |
| `fg-files` | `fg-files` | 1 | nothing (requests from `fg-http` in a fixed binary form) | read-only `btrfsd` mounts of the site roots | network, keys |
| `fg-proxy` | `fg-proxy` | 1, or per group | upstream HTTP/1.1, HTTP/2 responses | outbound socket rights to the plan's upstreams; a signing channel for upstream client keys, purpose `tls13-client`; trust anchors for upstreams | listeners, files, server keys |
| `fg-cache` | `fg-cache` | 0 or 1, or per group | nothing | cached bodies in its own VMOs | network, keys, files |
| `fg-auth` | `fg-auth` | 1 | nothing | password verifiers (Argon2id PHC strings), bearer verification public keys, static token digests | network, TLS keys, files |
| `fg-keys` | `ferrgate-keys` (its own row) | 1 | nothing | every private key; its store (its own `files` link); its door | network, traffic |
| `fg-acme` | `fg-acme` | 0 or 1 | ACME JSON, DNS answers, the CA's TLS | outbound rights to its resolver and the CA; a signing channel, purposes `acme-jws` (account key) and `csr`; read-write `acme/` | listeners, traffic, private keys |
| `fg-metrics` | `fg-metrics` | 0 or 1 | nothing (its listener is served by an `fg-http` shard of the `metrics` group) | read-only mappings of each process's counter page | everything else |

### 4.2 What talks to what

```text
 netd ══ring══ fg-net ══fgring══ fg-tls[g]* ══fgring══ fg-http[g]* ──req──► fg-files ── btrfsd (ro)
                 ║  ╚══fgring══ fg-quic[g]* ══fgring══╝    │  │  │  │
                 ║                 │                         │  │  │  └─req─► fg-auth
                 ╠══sock══ fg-proxy ◄────────────req─────────┘  │  └─req─► fg-cache
                 ╚══sock══ fg-acme ◄──challenge lookup──────────┘
   fg-tls, fg-quic, fg-proxy, fg-acme ──sign──► fg-keys (own row) ── btrfsd (its store)
   fg-super ──plan──► every child;   fg-config ──plan──► fg-super;   every process ──log──► lode
   ═ shared-memory byte rings with doorbells;  ─ channels with fixed little-endian messages
```

### 4.3 The two kinds of link

**Control: channels.** Every protocol between ferrgate's processes is a set of fixed,
little-endian structures, every length checked once on receipt, a crate of its own
(`ferrgate-proto`), host-tested, under Miri and fuzzed from both sides, as `fsproto` is
(`fsproto_wire`, `fsproto_serve`). Each process treats its peers as hostile: a compromised
`fg-http` is exactly the attacker `fg-files` must survive. Messages carry no pointers and no
lengths that are not checked against both the message and a constant bound. The receiving side
reads the kernel's attested sender (K6) and refuses a message from a process that is not the
channel's peer (a handle sent on is the case K6 makes visible).

**The files channel.** `fg-http` queues up to 32 static fetches and assembles one file
at a time while it keeps handling the other links. A request, the reply head and every chunk
start with the same nonzero little-endian 64-bit ticket. A link never reuses a ticket.
Both processes must be updated together. The HTTP stream key and the ticket must both
match before delivery. A cancelled request is dropped and late chunks are ignored. The
two-second deadline starts when a fetch is queued. HTTP/1 waits in order with up to 64 KiB
of following input held, while other HTTP/2 streams can continue. This path still serves
the sealed bundle. A ticket correlates a reply and grants no filesystem authority.

**Data: `fgring`.** Byte streams (TLS records, plaintext, bodies) go through single-producer,
single-consumer rings in a VMO, the net ring's discipline (`docs/NET-RING.md` §3-§5): private
indices, the peer's index read once and checked, a want-bell handshake on a port so a busy ring
costs no call per chunk, the payload **copied before it is checked** (BTRFSD BD.5's rule: the
peer can change shared memory at any moment). A ring is made by its reader, charged to the
reader, and the writer takes `VMO_HOLD` on it, so neither side can fault the other by
decommitting (BD.2). One ring per direction per shard pair, carrying chunks tagged with a
connection id; per-connection **credits** granted by the reader bound how much of the ring one
connection may hold, so one stalled connection cannot fill a ring for the others.

**Signing and other doors.** A door is a channel on which a holder asks the server for a new
client channel with stated limits (`OPEN {client, purposes, keys}` with the new end). The
supervisor opens each client's channel to `fg-keys`, `fg-auth`, `fg-files`, `fg-proxy` and
`fg-cache` before starting the client and hands it in the bootstrap. The server binds each
channel's limits at open and checks every request on it against them; the supervisor's word
decides only which of a key's **fixed** purposes a client may ask for (`TLS.md` §5.2: a key's
purpose is set when it is made and never changes).

### 4.4 Isolation groups

A deployment that serves several sites, or several owners (T6), names **isolation groups** in
the configuration: a set of host names, their certificates and their routes. Each group has its
own `fg-tls`, `fg-quic` and `fg-http` shards, its own plan part, and optionally its own
`fg-proxy` and `fg-cache` (`isolate_upstream = true`). A compromise of a group's shard yields
that group's traffic and nothing of another's (THREAT-MODEL §6). The default is one group.

The first bytes of a connection do not say its group: a TLS ClientHello names the host only in
its SNI. So a new connection goes to the listener's **front** group's `fg-tls` shard, which reads
only the ClientHello (a bounded parse of public bytes, before any key exists) and, if the SNI is
another group's, hands the connection back to `fg-net` with a **rehome** naming the group: the
ClientHello's bytes are handed to the new shard with the connection. No key material is derived
before the rehome. QUIC does the same with the Initial packet (its keys are derived from public
values, RFC 9001 §5.2), and the new shard issues connection ids that carry its own routing byte
(§5.3).

### 4.5 Shards and threads

A shard is single-threaded by default: one event loop on one port, which keeps each process's
state free of locks. Throughput grows by shards (more processes of a group), not by threads, so a
shard's compromise or crash costs its own connections. `fg-net` has two threads (the ring and the
socket side) and `fg-keys` signs on one. The plan states each group's shard count; `fg-net`
spreads new connections over a group's shards by least connections.

## 5. Life cycle

### 5.1 Start

1. The manager starts `fg-keys` and `ferrgate` (`fg-super`), in the description's order.
2. `fg-super` starts `fg-config` alone, which reads the configuration, validates it whole and
   answers a plan or a refusal with reasons (`CONFIG.md` §5). On refusal it answers the last good
   plan, marked so, or nothing if there is none (D-10). With no plan ferrgate stays down, says why
   on its log channel and on the debug log, and the supervisor waits for a new file.
3. `fg-super` makes each child's job with its promise and limit from the plan, opens each child's
   channels and rings, builds and runs each child with its part of the plan in its bootstrap,
   and waits for each READY. Order: `fg-net`, `fg-auth`, `fg-files`, `fg-cache`, `fg-proxy`,
   `fg-http`, `fg-tls`, `fg-quic`, `fg-acme`, `fg-metrics`. Listeners open last (`fg-net`'s
   OPEN_LISTENERS), so nothing is accepted before its path exists.
4. READY to the manager.

### 5.2 Restart and quarantine

* **Faults**: each child's job has an exception channel on the supervisor's port (K4). A fault
  kills the child (the supervisor never resumes a faulted context: resuming is the `SUPERVISE`
  power, and nothing in ferrgate needs it).
* **Restart policy**: `src/lib/init/restart`'s policy, the one init and `devmgr` share: a delay
  that doubles from 100 ms, at most five starts in ten seconds, then the child is
  **quarantined**: left down, its group marked degraded in the metrics and in a log record at
  error. A quarantined `fg-tls` shard's connections go to the group's other shards; a group with
  no shard left refuses new connections on its hosts (handshake failure with `internal_error`)
  rather than moving them to another group.
* **What a restart costs**, per process: `fg-net` drops every connection (a cable pulled, as
  M8's `netd` restart); `fg-tls`/`fg-quic`/`fg-http` drop their own shard's connections; `fg-files`,
  `fg-auth`, `fg-cache`, `fg-proxy` fail their requests in flight with 502/503 and nothing else;
  `fg-keys` (the manager restarts it) fails handshakes until it is back; `fg-acme` resumes its
  orders from `acme/`; `fg-super`'s death ends its job, every child with it, and the manager
  restarts the row.
* **Recycling**: a shard may be restarted on purpose after a configured lifetime or count of
  connections, draining first (`process.recycle_after`, off by default). It bounds how long a
  silent compromise lives in a process and how long heap fragmentation grows. Proposed as an
  option, not a default (D-22).
* **Watchdog**: each child answers a PING on its control channel within a bound; one missed is a
  kill and a restart, as init's `WatchdogSec=` for `lode` (LOGGING.md §11.3).

### 5.3 QUIC connection ids and `fg-net`

`fg-quic` shards choose their connection ids: 16 bytes, the first byte the shard's route
(group, shard), the rest from `RANDOM_FILL`. `fg-net` routes a UDP datagram on a QUIC listener by
the first byte of the destination connection id of a short-header packet, or by the 4-tuple to
the front shard for a long-header Initial (RFC 9000 §17.2, §17.3; the idea is the IETF QUIC-LB
draft's, from memory, simplified since one machine issues every id). That is the one QUIC byte
`fg-net` reads.

### 5.4 Reload

`CONFIG.md` §6: prepare, commit, drain. A connection keeps the plan generation it started with
until it ends or the drain limit passes.

## 6. Budgets

### 6.1 Memory

Under `kernel_memory=retyped` every kernel object a process makes is drawn from its job's
promise (K16), and its pages from its limit. The supervisor promises each child a share of its
own promise, from the plan. **The configuration's limits decide the budgets, and the validator
refuses a configuration whose worst case does not fit** (`CONFIG.md` §5.2). The figures below are
the defaults, sized from per-connection state the protocols in `PROTOCOLS.md` bound; each is an
estimate until `VERIFICATION.md` §6 measures it.

| Process | Bound by | Default |
|---|---|---|
| `fg-super` | children, plan | 8 MiB |
| `fg-config` | the file's size cap (1 MiB) and the plan's | 32 MiB |
| `fg-net` | connections × (receive window + send buffer + 1 KiB state), the half-open table | 10,000 connections × 129 KiB ≈ 1.3 GiB at the default windows: so the default windows are 64 KiB but the default connection cap is 4,000 (≈ 520 MiB) |
| `fg-tls` shard | connections × (2 × 16.6 KiB records + about 8 KiB state, from memory of rustls's sizes, to measure) | 2,000 × 42 KiB ≈ 84 MiB |
| `fg-quic` shard | connections × (stream and crypto buffers, bounded by the flow-control windows of `PROTOCOLS.md` §4) | 1,000 × 256 KiB = 256 MiB |
| `fg-http` shard | connections × header buffers, HTTP/2 and HTTP/3 streams × header and body buffers | 2,000 × 64 KiB + streams ≈ 160 MiB |
| `fg-files` | open files × slot | 32 MiB |
| `fg-proxy` | upstream connections × buffers, buffered bodies (route caps) | 256 MiB |
| `fg-cache` | the configured cache size | 0 (off) |
| `fg-auth` | Argon2id memory cost × concurrent verifications | 64 MiB × 2 + 8 MiB |
| `fg-keys` | keys, one signature at a time | 8 MiB |
| `fg-acme` | JSON documents (capped at 256 KiB each) | 16 MiB |
| `fg-metrics` | counters | 4 MiB |

The total is the `super` unit's declared promise (MANIFEST.md), its row's `reserve_pages`
(BOOT-AUTHORITY §5), drawn from the partitions' promise (`promise_for_partitions`), which Ferrix's
NS-4 counts for `ROLE_SERVICE`
rows as it counts `ROLE_PLAIN` ones. A `max` machine's size (640 MiB minimum with `fs=server`,
`max.toml`) leaves little: an app test runs ferrgate with small caps and `--memory 2048`, as
`test-btrfs` does (K16).

**Heap**: each process has a heap over VMOs, `lode`'s pattern (`lode/src/heap.rs`), every
allocation fallible (F-23's habit), with its own cap below the job's limit, so an allocation
failure is a refusal (503, a closed connection) and never an abort. Per connection, an arena
with a hard cap holds what the protocol layer allocates, freed with the connection.

### 6.2 Time

Under `schedule=windows` the default frame gives partition 1 nine milliseconds in ten on each
processor, and every job the manager starts is in partition 1 (K9 §4, W.4). Inside the window
the policy is fixed priority with round robin among equals; native processes of the image take
levels 0-9 and Linux programs 10-39 (K9 §4, WN.10).

* **ferrgate's level**: its units ask for level 8 by manifest (NATIVE-SERVICES §7, NS-8; the
  platform's policy keeps services at 6-9, below drivers, `btrfsd` and `netd`), and every child of
  `super` takes its job's level. Finer levels inside ferrgate (`fg-net` above the workers) would need
  K9 to let a job set a lower level for a child job; until then all of ferrgate runs at one level.
* **The consequence to state**: fixed priority means a ferrgate kept busy by a flood starves every
  Linux program in partition 1, since all of ferrgate's levels are above theirs. The limits of
  `SECURITY.md` §1 bound the work a flood can cause, not the time a legitimate peak takes. The
  remedy is a window of ferrgate's own: `window = "own"` in its manifest, which the platform
  honours once the frame can be split by the description (NATIVE-SERVICES §7, ND-5; K9's open
  BACKLOG row bound to M7 and R.3). Until then ferrgate declares `"shared"`, and D-15 asks the
  customer whether to wait for its own window before deploying.
* **Per-request time is not charged to the client** (K9 §1's server-time charging is not built
  for ferrgate's channels); fairness between clients is ferrgate's own: per-connection work
  budgets per turn of each event loop (as `netd`'s `BUDGET` of 32 frames a turn).

## 7. Where everything runs under `max`

```text
 kernel ─starts─► partition manager ─starts─► btrfsd (files), lode (log)     (the platform's rows)
        │                             ├─────► ferrgate unit `keys`           (rows generated from
        │                             └─────► ferrgate unit `super`           MANIFEST.md)
        │                                        └─builds─► fg-config, fg-net, fg-tls*, fg-quic*, fg-http*,
        │                                                   fg-files, fg-proxy, fg-cache, fg-auth, fg-acme, fg-metrics
        ├─starts─► devmgr ─starts─► the wire's driver, netd (steering ferrgate's declared ports)
        └─starts─► linuxd ──► init ──► Linux programs (no ferrgate handle)
 All in partition 1 of the default frame (K9 W.4) unless ND-5 / D-15 gives ferrgate its own window.
```

Nothing of ferrgate's is in the certified item, and nothing in Ferrix's main repository names it:
its rows exist because an image's build carries the app and its manifest (NATIVE-SERVICES §4).
