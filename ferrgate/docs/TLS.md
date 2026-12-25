# ferrgate: TLS, crypto, keys and ACME

Part of the ferrgate design ([DESIGN.md](DESIGN.md)). Design only. The state of each
library was read on 2026-12-10 from crates.io, the RustSec advisory database, the projects'
READMEs and the papers named; claims marked *(from memory)* were not re-read for this design.

## 1. The customer's six layers, and where each is met

| Layer | Met by |
|---|---|
| (1) Formally verified primitives where they exist | provider A (§3.2): libcrux's HACL*-derived X25519, Ed25519, ChaCha20-Poly1305, SHA-2, HMAC/HKDF, and its hax/F*-verified ML-KEM; provider B (§3.3): graviola's HOL Light-proven s2n-bignum arithmetic and curve25519's fiat-crypto field arithmetic |
| (2) Minimal TLS surface | §2: TLS 1.3 only, two suites, one group, no resumption, no 0-RTT, no renegotiation (absent from 1.3), no compression (absent from 1.3), no certificate compression |
| (3) Isolation so a break yields nothing | private keys in `fg-keys`, which signs one purpose per key (§5); TLS in `fg-tls`/`fg-quic`, which hold traffic keys only (`PROCESSES.md`, THREAT-MODEL §6) |
| (4) Crypto agility | §3.1: one small interface, two providers compiled in, chosen by configuration, each held to the same known-answer and cross tests |
| (5) Hybrid post-quantum key exchange | §2.2: X25519MLKEM768 required |
| (6) Pinned, vendored, built from source | `DEPENDENCIES.md` §5 |

## 2. The TLS profile

### 2.1 Versions and suites

* **TLS 1.3 only** (RFC 8446). rustls is built without its `tls12` feature, and the build checks
  the feature is off in the resolved graph, since Cargo's feature unification can turn it back on
  from another crate (rustls's documentation warns of this).
* **Cipher suites**. The server offers `TLS_CHACHA20_POLY1305_SHA256` first,
  followed by `TLS_AES_128_GCM_SHA256`. Both use SHA-256 for the transcript.
* **Record padding** (RFC 8446 §5.4): off by default, configurable per route (`tls.pad_records`),
  as a length-hiding aid with the limits of `ROUTING.md` §9.

### 2.2 Key exchange

Ferrgate requires TLS 1.3 and `X25519MLKEM768` (D-4). The hybrid combines
ML-KEM-768 and X25519 as specified by [RFC 10024](https://www.rfc-editor.org/rfc/rfc10024.html).
The key exchange and the record ciphers do not depend on the certificate curve.

### 2.3 Signatures

The server accepts only ECDSA P-384 with SHA-384
(`ecdsa_secp384r1_sha384`, D-5 revised 2026-12-13). The key holder uses
RustCrypto for randomized ECDSA. The holder builds the CSR and the TLS
CertificateVerify message itself. The TLS channel still carries a transcript
hash of the negotiated cipher suite, which can be 32 bytes even with P-384.
The 120-byte uncompressed SubjectPublicKeyInfo and the DER signature of at
most 104 bytes fit the existing 128-byte response body.

#### Migration from P-256

1. Preserve the running image and its TPM state as a pair. Stage a separate
   VM with fresh TPM state. An existing 32-byte slot or P-256 PKCS#8 key
   fails closed. The new holder never overwrites a populated slot.
2. Configure the production host names before the sealing boot. An empty
   slot gets a fresh 48-byte scalar derived from both entropy sources.
   Retrieve the public CSR from the guest log. Verify the CSR signature,
   names and SHA-256 digest of the DER public key against the boot log.
3. Issue a new certificate from that CSR, verify its chain and compare its
   public key with the CSR. Install the public chain leaf first, approve
   the updated image for that TPM and reboot with the staged TPM state.
   The checked-in test chain cannot authenticate a newly generated key.
4. Test hostname verification with OpenSSL using `-groups X25519MLKEM768`
   and `-sigalgs ecdsa_secp384r1_sha384`. Confirm that a P-256-only offer
   fails. Switch the relay only after the staged guest serves HTTPS.
   Restore the previous VM and TPM pair together if rollback is needed.

Run `cargo test --locked --offline -p ferrgate-tls --test openssl -- --nocapture`
with OpenSSL 3.5 or later for the CSR, issuance, restart and handshake test.
It uses an in-memory TPM and a disposable test issuer.

### 2.4 Extensions and features

| Feature | ferrgate |
|---|---|
| SNI | required on TLS listeners by default (`tls.sni = "strict"`): a ClientHello with no SNI or an unknown name is refused (`unrecognized_name`) and no default certificate is shown. Traefik calls this `sniStrict` (off by default there); nginx documents `ssl_reject_handshake on` in a default server |
| ALPN | `h2`, `http/1.1`; `h3` on QUIC; `acme-tls/1` only for a name with a TLS-ALPN-01 challenge in flight. A client omitting ALPN gets HTTP/1.1 only if the listener serves it. A listener restricted to h2 refuses that client. A client offering only unknown protocols is `no_application_protocol` |
| Session tickets, PSK resumption | **off by default**; `limits.tls.sessions` turns on **stateful** resumption (D-6): a ticket is a random id into `fg-tls`'s own memory and works once, for at most two hours, `psk_dhe_ke` only, so every resumed handshake still runs the hybrid exchange. There is no ticket key. What it saves is the ECDSA signature, which costs a call to the vault where the key is in one, and those are limited. What it costs: `fg-tls` holds each session's resumption secret for up to two hours, and whoever reads that memory can stand in for the server to that client until then. HTTP/3 has none |
| 0-RTT | **never**: replayable (RFC 8446 §8; nginx's documentation warns the same of `ssl_early_data`) |
| Post-handshake client authentication | no |
| `KeyUpdate` | answered; at most one per 1,000 records from the peer, else closed |
| Certificate compression (RFC 8879) | **off**: rustls's RUSTSEC-2026-0348 was a brotli decompression allocating up to 1 GiB before authentication |
| OCSP stapling | not built at first: Let's Encrypt has ended its OCSP service *(from memory, 2025)* and issues short-lived certificates; a stapling option returns if a deployment's CA needs it |
| Encrypted Client Hello | not at first: rustls supports ECH as a client only (its roadmap lists the server side, #1980). A later phase, D-25 |
| Heartbeat, renegotiation, compression, export ciphers | absent from TLS 1.3 |

### 2.5 Client certificates (mTLS)

Per route group (`tls.client_auth`): `none`, `optional` (verified if given), `required`. Trust
anchors are the group's own CA files; path validation by `rustls-webpki` with the group's CRLs
(loaded from files, reloaded with the configuration; a CRL past its `nextUpdate` is a refusal
by default, D-26); depth at most 4; an `extendedKeyUsage` of `clientAuth` required. What
reaches the upstream about the certificate is ferrgate's to say (`ROUTING.md` §5.3): a
fingerprint, the subject and the SANs, in headers ferrgate strips from every incoming request.

## 3. Crypto providers and agility

### 3.1 The interface

`ferrgate-crypto` is one trait set, small enough to read in a sitting, which both providers
implement and through which rustls's `CryptoProvider`, the QUIC packet protection, `fg-keys`,
`fg-acme`, `fg-auth`'s token checks and the stateless-reset and Retry tokens reach every
primitive:

| Trait | Operations |
|---|---|
| `Aead` | AES-128-GCM, AES-256-GCM, ChaCha20-Poly1305: seal, open in place |
| `Hash`, `Hmac`, `Hkdf` | SHA-256, SHA-384; HMAC; HKDF extract and expand |
| `Kem` | X25519; ML-KEM-768; the X25519MLKEM768 hybrid built from the two in our code, to the draft |
| `Verify` | ECDSA P-384 with SHA-384 |
| `Sign` | ECDSA P-384 with SHA-384 in `fg-keys` |
| `HeaderProtect` | QUIC header protection: AES-ECB-128 block and ChaCha20 (RFC 9001 §5.4) |
| `Random` | `RANDOM_FILL`, the kernel's generator alone: no user-space seeding, no fallback, a failed read fails the operation (`lode-net`'s rule, LOGGING.md, "TLS and lode-receive") |

**Selection**: `crypto.provider = "a" | "b"` in the configuration, per process kind if wanted;
both are compiled in. Changing it is a reload. **Every start runs known-answer tests** of the
chosen provider (RFC and NIST vectors, the hybrid's draft vectors) before READY, and a process
whose provider fails one does not start (the shape of a FIPS power-on self-test). In the test
build, a **cross mode** runs every operation through both and compares (differential testing,
`VERIFICATION.md` §2.4).

Agility does not mean negotiating algorithms with the peer: the profile of §2 is fixed. It means
that a broken *implementation* is replaced by configuration, without a rebuild, the day an
advisory lands.

### 3.2 Provider A: libcrux

What libcrux (CE Labs, formerly Cryspen; github.com/celabshq/libcrux) offers, as its README and
crates.io say on 2026-12-10:

| Primitive | Crate (version) | Assurance |
|---|---|---|
| X25519 | `libcrux-curve25519` 0.0.11 | HACL* (F*) extracted to C, then to safe Rust; no heap |
| Ed25519 | `libcrux-ed25519` 0.0.12 | the same |
| ChaCha20-Poly1305 | `libcrux-chacha20poly1305` 0.0.12 | the same |
| SHA-2, HMAC, HKDF | `libcrux-sha2`, `-hmac`, `-hkdf` 0.0.11 | the same (zeroisation added by hand is outside the proofs) |
| P-384 ECDSA | RustCrypto `p384` 0.14.0 | Tested with an independent known answer and OpenSSL interoperability. No formal verification claimed. |
| ML-KEM-768 | `libcrux-ml-kem` 0.0.13 | hax → F*: the portable and AVX2 arithmetic, NTT and serialisation; **the AArch64 Neon path is unverified**, and parts of the generic code are not proved panic-free (its `verification_status.md`) |
| AES-GCM | `libcrux-aes` | **not verified** ("pre-verification") |

Caveats that shape how it is used:

* Every crate is pre-release (0.0.x), and the README asks to be contacted before production use.
* The README says the top-level Rust APIs around HACL* code may not be verified, and that the
  binaries are not verified to be side-channel resistant (the code is written to be).
* ePrint 2026/192 ("Verification Theatre", Kobeissi) reports 13 vulnerabilities in libcrux and
  hpke-rs that escaped verification, four of them in the F* specification or proof code itself
  (an ML-KEM decompression constant, a missing inverse NTT, a false serialisation proof); RustSec
  lists RUSTSEC-2025-0133 (a wrong AArch64 SHA-3 fallback that silently broke ML-KEM output) and
  others for the family. Verification shrinks the space bugs live in; it does not empty it.
* `max` claims AArch64 (`max.toml`), where ML-KEM's Neon path is unverified: provider A runs
  ML-KEM's **portable** path on AArch64 (verified, slower), a build setting the provider fixes.
* AES-GCM from libcrux is unverified, so provider A takes AES-GCM from provider B's source
  (§3.3) and says so; ChaCha20-Poly1305 is the verified suite, and the default preference on
  processors where AES-GCM is not hardware-backed.

### 3.3 Provider B: an independent lineage

The point of a second provider is that one bug does not sit in both. Provider B therefore shares
no code and no verification tool with A:

| Primitive | Source | Assurance |
|---|---|---|
| X25519, Ed25519 | `curve25519-dalek` 5.1 (with `x25519-dalek`, `ed25519-dalek` 3.0) built with `curve25519_dalek_backend = "fiat"` | field arithmetic from fiat-crypto (Coq-proven, constant-time, straight-line); the curve code above it is not verified. Not the AVX-512 backend (RUSTSEC-2026-0620 was a wrong scalar multiplication there) |
| P-256, P-384, ML-KEM-768 arithmetic, AES-GCM | `graviola` 0.4 | assembly from s2n-bignum, proven in HOL Light, on x86-64 (AVX2, ADX, BMI2) and AArch64 (*from memory: graviola's AES-GCM is its own assembly, not HOL Light-proven*); whether graviola builds `no_std` is to be checked in P0 (§3.5) |
| ChaCha20-Poly1305, AES-GCM (fallback), SHA-2, HMAC, HKDF | RustCrypto (`chacha20poly1305` 0.11, `aes-gcm` 0.11, `sha2` 0.11, `hmac`, `hkdf`) | the AEADs were reviewed by NCC Group in 2020 (no significant findings); not verified |
| ML-KEM-768 (fallback) | RustCrypto `ml-kem` 0.3 | not audited ("never been independently audited", its README) |

Both providers hold the same interface tests; neither is trusted to be the reference for the
other: the reference is the standards' vectors.

### 3.4 What was considered and left out

| Candidate | Why not |
|---|---|
| **aws-lc-rs / AWS-LC** | the strongest assurance story today (FIPS 140-3 certificates, SAW proofs of AES-GCM and SHA-2, HOL Light-proven s2n-bignum, ML-KEM from mlkem-native with CBMC and HOL Light proofs), but it is C and assembly built with CMake against a C library: no `no_std` build exists for a Ferrix native process, and the tree has no C toolchain for its native targets (`lode-net` met the same wall on musl Arm, LOGGING.md). Revisit if a C toolchain for Ferrix native targets ever exists (D-27) |
| ring | C and assembly too; no post-quantum algorithms (rustls's README) |
| `rustls-libcrux-provider` (CE Labs) | ChaCha20-Poly1305 only, not on crates.io, no licence in its repository metadata, and a third-party review (Symbolic Software, March 2026, not read in full here) reported it rejected most valid P-256 signatures. ferrgate writes its own glue to libcrux, small and tested, as `lode-net` wrote its own provider |
| `rustls-rustcrypto` | an alpha (`0.1.0-pre.0`) |
| Our own primitives | the customer asked for verified primitives where they exist; they exist |

### 3.5 Open on providers

`no_std` builds of graviola and of each libcrux crate on Ferrix's native targets, and the
constant-time behaviour of the AArch64 builds, are not checked by this design; P0.6 builds both
and runs their vectors before anything depends on them.

## 4. The TLS 1.3 state machine: ours, or vetted?

### 4.1 The decision proposed: rustls's state machine, pinned and narrowed

ferrgate uses **rustls** (0.23.48 on 2026-12-10; `#![no_std]` with `alloc`,
`#![forbid(unsafe_code)]`, its unbuffered API, which is sans-IO) for the TLS 1.3 handshake and
record layer, with our providers, our certificate selection and our policy, inside `fg-tls` and
`fg-quic`. The alternative of writing ferrgate's own TLS 1.3 state machine is kept as a later,
optional second implementation (§4.4), not as the first.

### 4.2 The argument

**The customer's worry**: if a vulnerability is found in a vetted library, ferrgate has it too.
That is true, and the answer is not to avoid vetted code but to bound what any TLS bug can do,
and to be able to act on a published one the same day:

1. **A new implementation is not safer for being unknown.** A TLS 1.3 handshake and record
   layer is about ten thousand lines of the most security-sensitive code ferrgate would hold
   *(an estimate, from memory of rustls's and other implementations' sizes)*. Written for
   ferrgate it would have no outside review, no fuzzing history, no interoperability exposure,
   and nobody but us looking. That an attacker does not know its bugs is obscurity, the thing the
   customer ruled out. rustls has a decade of use, an audit (Cure53, 2020: two informational and
   two low findings), continuous fuzzing in OSS-Fuzz, and public advisories.
2. **What its advisories show.** rustls's RustSec history: RUSTSEC-2024-0336 (an infinite loop
   in `complete_io`), RUSTSEC-2024-0399 (a panic in `Acceptor` on a fragmented ClientHello),
   RUSTSEC-2026-0285 (handshake messages accepted across encryption levels), -0346 (`Debug` output
   showing secrets), -0347 (an ECH rejection leaking data, client side), -0348 (brotli certificate
   decompression allocating 1 GiB), -0349 (an unauthenticated ServerHello downgrading later
   connections to classical key exchange, client side). Most are denial of service or features
   ferrgate does not use; one is a logic bug of the kind a new state machine would be as likely
   to have. None is a memory-safety bug: the code is `forbid(unsafe_code)`. Several 2026 reports
   came from AI-assisted bug hunting, which is reaching every public library, rustls first; a
   private implementation would meet the same tools only in an attacker's hands.
3. **What ferrgate does around it** (each of these holds whatever rustls's next bug is):
   * **Isolation**: a bug in rustls yields one `fg-tls` shard of one isolation group: its live
     connections' plaintext and a rate-limited CertificateVerify oracle while it lives; no
     private key, no file, no upstream, no other group (THREAT-MODEL §6).
   * **Reduced reachable code**: server side only, TLS 1.3 only (`tls12` compiled out), no
     resumption, no 0-RTT, no ECH, no certificate compression, no client authentication unless a
     group asks. Of rustls's seven advisories above, four are in code ferrgate does not reach
     (client side, ECH, compression, `Debug`).
   * **Our own checks before rustls**: `fg-tls` reads the first record's length and the
     ClientHello's outer framing with its own bounded parser (it needs the SNI for isolation
     groups anyway, `PROCESSES.md` §4.4), refusing a record or handshake message over its size
     before rustls sees it.
   * **Bounded resources**: every connection's buffers and time are ferrgate's, not rustls's to
     decide (`PROTOCOLS.md` §7, `PROCESSES.md` §6).
   * **Fuzzing in our configuration**: rustls with our provider and policy is a fuzz target of
     ferrgate's (`VERIFICATION.md` §2), plus tlsfuzzer and TLS-Anvil against a running `fg-tls`.
4. **Same-day response**: vendored source pinned by hash (`DEPENDENCIES.md` §5), the RustSec
   database checked in CI daily (`cargo deny check advisories`, already the tree's practice), a
   patched release or a local patch built and gated within a stated window (D-28 sets it), and
   the provider switch of §3.1 for a primitive's bug.
5. **The state machine is swappable.** `fg-tls` speaks bytes to `fg-net` and `fg-http` and
   signing requests to `fg-keys`. Replacing rustls changes one process and touches no other
   interface.

### 4.3 Why not the verified ones

There is no production-ready verified TLS 1.3 in Rust. Bertie (Cryspen's, now CE Labs'; hacspec,
hax, ProVerif and SSProve; CCS 2025, ePrint 2025/980) says of itself "not yet ready for public
consumption ... do not use in production", implements one version and one suite, and a review
(Symbolic Software, March 2026, read through a summary only) reported its client did no
certificate-chain or host-name validation. rustls's own type-state transitions have no formal
proof yet.

### 4.4 Our own state machine, later and as a second

If the customer wants a TLS 1.3 implementation under Ferrix's own review, the right shape is a
second implementation behind the same `fg-tls` interface, written from RFC 8446 alone for the
narrow profile of §2 (server side, no resumption, one group, two suites), fuzzed differentially
against rustls on every input, and selectable per isolation group. That is N-version
programming: a bug in one is caught by the other's disagreement in testing, and a deployment can
run the two on different groups. It is about 60 points (`PHASES.md`), and it is a decision (D-2),
not a default.

## 5. The key holder, `fg-keys`

### 5.1 What it is

A small native process, started by the partition manager from its own measured row
(its own unit, `PROCESSES.md` §2.1, MANIFEST.md), with: its job; its key store (its own `btrfsd` link, read-write, a
directory nobody else's channel reaches); its door; its log channel. **No network, no
configuration file, no traffic.** It parses only its own fixed-format requests and its own key
files. Every private key ferrgate uses is generated or imported here and never leaves.

### 5.2 Keys have one purpose each

Every key is made with exactly one purpose, recorded with it, never changed:

| Purpose | What `fg-keys` signs with a key of this purpose |
|---|---|
| `tls13-server` | the TLS 1.3 server CertificateVerify content, built **by `fg-keys`**: 64 × 0x20, `"TLS 1.3, server CertificateVerify"`, 0x00, then the transcript hash the client sends (32 or 48 bytes, exactly) (RFC 8446 §4.4.3). Nothing else |
| `tls13-client` | the same with the client context string, for upstream mTLS |
| `acme-account` | a JWS (RFC 7515, RFC 8555 §6.2) whose protected header `fg-keys` parses with its own small parser and checks: `alg` the key's, `url` on the configured CA's host, `nonce` present, exactly one of `kid`/`jwk`; payload signed as given |
| `acme-challenge` | the self-signed certificate of a TLS-ALPN-01 challenge (RFC 8737), **built by `fg-keys`** from a name and a key authorisation digest; the key is generated for the challenge and deleted with it |
| `csr` (a use of `tls13-server` keys) | a PKCS#10 request **built by `fg-keys`** from the SAN list `fg-acme` sends, signed with the server key being certified (proof of possession); never an arbitrary blob |

So a compromised `fg-tls` cannot get a CSR, a JWS or any other message signed with a server key:
the cross-protocol use of a key is closed by construction, not by trusting the caller.

### 5.3 Requests

`GENERATE(purpose, algorithm) → key id, public key`; `IMPORT(...)` only from files in its own
store's `import/` directory, put there by the operator's deployment, each consumed and deleted;
`SIGN(key id, purpose, input)`; `PUBLIC(key id)`; `DELETE(key id)` (challenge keys, and keys
whose certificates are retired). Each client channel is opened by the supervisor with the key ids
and purposes it may use (`PROCESSES.md` §4.3); `fg-keys` refuses anything outside them, rate-limits
each channel (signatures a second, configured, a burst allowed), and writes one record per
refusal and a periodic count per key and client to `lode`.

### 5.4 Randomness and keys at rest

* **Generation refuses on an unseeded generator.** `random.rs` answers reads on a machine with
  neither firmware nor processor randomness and only says so at boot. `fg-keys` needs to know:
  Ferrix's generic NS-3 (`docs/microkernel/NATIVE-SERVICES.md` §8) makes it possible to read whether the
  generator was seeded with credited entropy, and until it exists `fg-keys` refuses to generate
  on an architecture or machine where the boot line was not seen by the deployment's checks.
* **At rest**: PKCS#8 DER in its store, readable through no one's channel but its own. Encrypted
  at rest only if a key is available that is not on the same disk: a TPM or the board's secure
  element. Ferrix has neither in its native ABI today, so the default is unencrypted and isolated,
  stated (D-8).
* **In memory**: keys in a VMO that is anonymous and never pager-backed, zeroised on delete
  (`zeroize`), never formatted for debugging (no `Debug` on key types: the lesson of
  RUSTSEC-2026-0346).

## 6. Certificates

* **Sources**: ACME (§7), or files the operator places (chain in PEM; key imported into
  `fg-keys`). A certificate is bound to a key id.
* **Checks at load** (`fg-config` with `fg-keys`'s public key): the leaf's public key equals the
  key id's; the chain is in order and each signature verifies; validity covers now with the skew
  of §7.4; the SANs cover every host name the configuration binds to it (else the configuration is
  refused, not warned about); key usage `digitalSignature`, EKU `serverAuth`; no RSA leaf (§2.3).
* **Selection**: by SNI, exact name first, then one wildcard label; the isolation group's own
  certificates only.
* **Renewal and swap**: a new chain is a new plan generation (`CONFIG.md` §6); connections in
  flight keep theirs.

## 7. ACME (RFC 8555)

### 7.1 Shape

`fg-acme` is its own process (`PROCESSES.md` §4.1): outbound rights to the configured resolver and
to the CA's addresses only; its JSON parser of its own, bounded (documents at most 256 KiB, depth
at most 16, strings at most 16 KiB, numbers as integers only where RFC 8555 uses them); a TLS 1.3
client (rustls, the same profile, trust anchors from a pinned file of the CA's roots, D-29);
signatures only through `fg-keys`.

### 7.2 Flow

1. **Account**: `GENERATE(acme-account, P-384)` in `fg-keys`; `newAccount` with
   `termsOfServiceAgreed` only if the configuration says the operator agreed; External Account
   Binding (RFC 8555 §7.3.4) when the CA needs it, its MAC key a file in `fg-keys`'s import
   directory (a MAC is a signing purpose of its own, `acme-eab`).
2. **Order** per certificate (a set of names from the configuration); **authorisations** by
   HTTP-01 or TLS-ALPN-01, the configuration's choice per name.
3. **HTTP-01** (RFC 8555 §8.3): `fg-acme` pushes `{token → key authorisation}` to every
   `fg-http` shard serving the name on a port-80 listener; `/.well-known/acme-challenge/<token>`
   is answered from that table **before any route**, exact token match, `text/plain`, nothing else
   under the prefix; entries expire with the challenge.
4. **TLS-ALPN-01** (RFC 8737): `GENERATE(acme-challenge)`; `fg-keys` builds the certificate with
   the `acmeIdentifier` extension; `fg-acme` pushes `{name → chain, key id}` to the group's
   `fg-tls` shards, which answer a ClientHello offering exactly `acme-tls/1` for that name with it,
   complete the handshake, and close.
5. **Finalise**: `GENERATE(tls13-server, P-384)` (or reuse by policy), CSR built by `fg-keys`,
   finalise, download the chain, check it as §6 does, store it in `acme/`, hand it to `fg-super`
   for a new plan generation.
6. **Renewal**: at the time the CA's renewal information says (ACME Renewal Information,
   *from memory RFC 9773*) when it offers it, else at two thirds of the lifetime; with jitter;
   backing off on errors with the CA's `Retry-After` and its rate limits respected.
7. **Revocation**: only by the operator's configuration (a `revoke` list), never automatically.

### 7.3 What a lying CA or DNS can do (T5)

At most: refuse, delay, or hand back a certificate that fails §6's checks (refused, logged). The
JSON is bounded; the CA's TLS is verified; the resolver's answers only choose which of the CA's
addresses to try, and the TLS check binds the host name. DNS-01 is not in this design: it needs
credentials for a DNS provider's API, a secret with wide power (D-30 if wildcards are wanted).

### 7.4 Time

ACME and every certificate check need the wall clock. Under `max` the clock cannot be set at run
time (`runtime_settings = "fixed"`), so it is the RTC's from boot: drift goes uncorrected. The
design accepts a skew of `tls.clock_skew` (default 5 minutes) on `notBefore` and none on
`notAfter`, logs at warning when a CA's `Date` header differs from the clock by more than a
minute, and asks the customer whether `max` gets a time service (D-13).

### 7.5 Testing

Against Pebble, Let's Encrypt's test CA *(from memory, a Go program)*, on the host through
xtask's gateway, as `test-log-remote` reaches `lode-receive` (`VERIFICATION.md` §3).
