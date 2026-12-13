# ferrgate: dependencies, where the code lives, and how outside code is pinned

Part of the ferrgate design ([DESIGN.md](DESIGN.md)). Design only. Versions, dates,
licences and advisories were read on 2026-12-10 from the crates.io API, the RustSec advisory
database (its repository's head that day), OSV, and the projects' READMEs; entries marked
*(not checked)* were not, and P0.6 checks them before anything depends on them.

The 2026-12-13 D-5 revision uses RustCrypto `p384` 0.14.0 with default
features disabled and `ecdsa` enabled. The lockfile and vendored sources
pin its transitive dependencies. This replaces libcrux ECDSA for both the
holder and verifier. See [the TLS profile](TLS.md#23-signatures).

## 1. The policy it starts from

`deny.toml` keeps the tree's dependency budget "deliberately near zero" ("code that runs in ring 0
with no memory protection above it is code we want to have read"), and `docs/certification/SOUP.md`
records no external crate in the item. The tree writes its own parsers, its own btrfs and its own
TCP stack. ferrgate follows that for everything but cryptography and compression:

* **Ours**: HTTP/1.1, HPACK, HTTP/2, QPACK, HTTP/3, QUIC, WebSocket, WebTransport, routing, the
  path rules, the configuration's TOML parser and validator, the plan, the inter-process
  protocols, load balancing, caching, the ACME client and its JSON, DNS stub resolution, the site
  bundle, Prometheus output, and the glue to every crate below. The customer: "own HTTP parsing,
  routing, proxying".
* **Ferrix's own, reused**: `ferrix-net`, `nettcp`, `netwire` (the TCP/IP stack), `ferrix-netring`,
  `ferrix-rt`, `ferrix-native-abi`, `ferrix-process-builder`, `ferrix-fsproto`, `ferrix-lode-core`'s
  record format, `ferrix-argon2` (`src/lib/crypto/argon2`), `ferrix-sha256` where a digest needs no
  provider (bundle digests), `src/lib/init/restart`.
* **Outside, by decision**: cryptographic primitives (the customer: verified primitives where they
  exist), the TLS 1.3 state machine (`TLS.md` §4), X.509 path validation, and the deflate and brotli
  encoders. Each below with its reason.

None of it is in the certified item, and none of the outside crates may enter the root workspace
(§4), so `deny.toml`'s root policy and SOUP.md §1's "0" are unchanged.

## 2. The outside crates

| Crate | Version (date) | Licence | Used by | For | Assurance and audit | Advisories (RustSec) | `no_std` |
|---|---|---|---|---|---|---|---|
| `rustls` | 0.23.48 (2026-12-03) | Apache-2.0 OR ISC OR MIT | `fg-tls`, `fg-quic`, `fg-proxy`, `fg-acme` | TLS 1.3 state machine and record layer, `tls12` off | Cure53 2020 (with webpki and ring); OSS-Fuzz; `forbid(unsafe_code)`; no formal verification | RUSTSEC-2024-0336, -2024-0399, -2026-0285, -0346, -0347, -0348, -0349 (`TLS.md` §4.2) | yes, with `alloc`; unbuffered API |
| `rustls-pki-types` | 1.16.0 | MIT OR Apache-2.0 | with rustls | key and certificate types | — | none found | yes |
| `rustls-webpki` | 0.103.17 (2026-11-12) | ISC | `fg-tls`, `fg-proxy`, `fg-acme`, `fg-config` | X.509 path validation, CRLs | Cure53 2020 (as webpki); fuzzed | RUSTSEC-2023-0053, -2026-0049, -0098, -0099, -0104, -0382 (accepted distrusted intermediates) | yes, `alloc` optional |
| `libcrux-curve25519`, `-ed25519`, `-chacha20poly1305`, `-sha2`, `-hmac`, `-hkdf` | 0.0.11-0.0.12 (2026-12-09) | Apache-2.0 | provider A | primitives | HACL* (F*) via C to safe Rust; "top-level Rust APIs ... may not be verified"; no independent audit found; ePrint 2026/192's findings in the family | the family's: RUSTSEC-2025-0133 and others (`TLS.md` §3.2) | yes (`hkdf` needs an allocator) |
| `libcrux-ml-kem` | 0.0.13 (2026-12-09) | Apache-2.0 | provider A | ML-KEM-768 | hax → F*: portable and AVX2 verified, Neon not | as above | yes |
| `graviola` | 0.4.6 (2026-12-04) | *(not checked)* | provider B | P-256, P-384, ML-KEM-768, AES-GCM | s2n-bignum assembly proven in HOL Light, full assurance on x86-64 with AVX2/ADX/BMI2 and on AArch64 | none found | *(not checked)* |
| `curve25519-dalek` (fiat backend), `x25519-dalek`, `ed25519-dalek` | 5.1.0 (2026-11-29); 3.0.0 (2026-07-06) | BSD-3-Clause | provider B | X25519, Ed25519 | field arithmetic from fiat-crypto (Coq); partial Verus and Lean efforts exist (not relied on) | RUSTSEC-2024-0344, -2026-0620 (AVX-512 backend, not used), -2022-0093 (ed25519) | yes |
| `fiat-crypto` | 0.3.0 (2025-06-04) | MIT OR Apache-2.0 OR BSD-1-Clause | through dalek, `p384` | proven field arithmetic | Coq | none found | yes |
| `chacha20poly1305`, `aes-gcm` | 0.11.0, 0.11.1 | Apache-2.0 OR MIT | provider B; provider A's AES-GCM | AEAD | NCC Group 2020, no significant findings | RUSTSEC-2023-0096 (aes-gcm) | yes |
| `sha2`, `hmac`, `hkdf` | 0.11.3 (sha2); others *(not checked)* | MIT OR Apache-2.0 | provider B | hashing | none stated | RUSTSEC-2021-0100 (sha2, AVX2) | yes |
| `p384` | 0.14 (fiat backend) | Apache-2.0 OR MIT | provider B fallback | P-384 verification | fiat field arithmetic | none found | yes |
| `ml-kem` | 0.3.7 (2026-12-09) | Apache-2.0 OR MIT | provider B fallback | ML-KEM-768 where graviola does not run | "never been independently audited" | none found | yes |
| `rsa` (RustCrypto) | *(not checked)* | Apache-2.0 OR MIT | both providers, **verification only** | RSA-PSS / PKCS#1 v1.5 signatures of others' certificates | — | RUSTSEC-2023-0071 (timing, private-key operations, which ferrgate never does) | yes |
| `der` | 0.8.3 (2026-10-25) | Apache-2.0 OR MIT | `fg-keys`, `fg-acme` | DER for CSRs, challenge certificates, PKCS#8 | — | none found | yes, without an allocator |
| `zeroize`, `subtle`, `base64ct`, `pem-rfc7468` | *(not checked)* | Apache-2.0 OR MIT | every key-holding process | zeroising, constant-time comparison and decoding | — | *(not checked)* | yes |
| `miniz_oxide` | 0.9.1 (2026-03-13) | MIT OR Zlib OR Apache-2.0 | `fg-http` | gzip/deflate encode, capped decode | `forbid(unsafe_code)`; OSS-Fuzz | none | yes |
| `brotli` (Dropbox) | 9.1.5 (2026-12-04) | BSD-3-Clause AND MIT | `fg-http` | brotli encode, capped decode | OSS-Fuzz | none (rustls's RUSTSEC-2026-0348 was its caller's unbounded use) | yes |

Licences: every one is on `deny.toml`'s allow list *(graviola's to check)*.

### 2.1 zstd

The zstd C library's binding is C (and has 2026 advisories); `ruzstd` (0.9.1, MIT, pure Rust,
`no_std`) has two decoder advisories (RUSTSEC-2024-0400, -2026-0344) and its encoder offers few
levels *(from memory)*. Proposed (D-33): **zstd only as precompressed static files**, made on the
host when a bundle or a site is built; ferrgate then contains no zstd code at all. Dynamic zstd
waits until a pure-Rust encoder is worth its review.

## 3. Considered and not used

| Crate | Why not |
|---|---|
| `aws-lc-rs`, `aws-lc-sys` (1.19.0, AWS-LC v5.16.0) | the best-verified option (FIPS 140-3; SAW, HOL Light, CBMC proofs), but C and assembly with a CMake build and a C library underneath: no `no_std` build for a Ferrix native process, and no C toolchain for its targets in the tree (D-27) |
| `ring` (0.17.14) | C and assembly; no post-quantum algorithms |
| `rustls-libcrux-provider`, `rustls-rustcrypto` | see `TLS.md` §3.4; ferrgate writes its own glue |
| `quinn-proto` (0.11.19) | sans-IO, but `std`; eleven RustSec advisories, nine of them in 2026, most remote denial of service. Ferrix wrote its own TCP; QUIC gets the same (D-3) |
| `s2n-quic`, `quiche`, `tquic`, `neqo` | not sans-IO (s2n-quic) or tied to C TLS libraries (BoringSSL, NSS); s2n-quic's Kani proofs and Duvet RFC tracking are practices worth copying, not code to link |
| `h2` (0.4.21), `httparse` (1.10.1), `hyper`, `h3` (0.0.9, "very experimental") | the customer asked for ferrgate's own HTTP; h2's advisories (CONTINUATION flood RUSTSEC-2024-0332, empty DATA frames -2026-0258) are the cases `PROTOCOLS.md` §3.4 budgets |
| `wtransport`, `web-transport-quinn`, `h3-webtransport` | on quinn and tokio |
| `instant-acme`, `rustls-acme` | `std` and async runtimes; ACME's client side is small and its JSON is attacker-influenced (T5), so ferrgate's own bounded parser is preferred |
| `toml`, `serde`, `serde_json` | `std` (toml) and a large surface for a bounded need; the configuration and ACME parsers are ferrgate's own |
| `regex` | no regex in routing (D-18) |
| `webpki-roots` | a pinned roots file per use is narrower than a bundle of every public root |
| Bertie, Verdict, Vest, EverParse/EverCBOR, ARMOR | research-grade or without releases (Bertie says not for production; Verdict has no crates.io release). Verdict (Verus-verified X.509 parsing and validation, USENIX Security 2025) is the one to watch as a later replacement for `rustls-webpki`'s path validation |

## 4. Where the code lives

### 4.1 The apps component (the customer's decision)

The customer decided (2026-12-10, through the coordinator) that ferrgate lives in the **apps
component**, `github.com/ferrix-os/apps`, checked out at `src/user/apps` (`components.toml`), in a
folder `ferrgate/`, with its design documents (this set), its code and its tests. An app is "a
workspace of its own, with its own Cargo.lock" (Ferrix's `docs/APPS.md` §2), which is the shape
§5's vendoring wants anyway: the outside crates of §2 stay out of Ferrix's root workspace, whose
`deny.toml` and SOUP.md §1 are unchanged.

Ferrix's main repository knows no app (the customer, 2026-12-10). What ferrgate needs from it is
generic, for any native app, in `docs/microkernel/NATIVE-SERVICES.md`; Ferrix's apps rules, as
ferrgate meets them:

* **Rule 1, "an app changes only its folder."** Kept whole: ferrgate's manifest, code, tests and
  fuzz targets are all in `ferrgate/`. Its units become description rows because the image build
  reads every carried app's manifest (NS-5), and its tests run through the generic app-test hook
  (NS-10); no Ferrix file names it.
* **Path dependencies into Ferrix's tree.** `docs/APPS.md` §3.2 names the runtime as a native
  app's one outside reference. ferrgate also needs `ferrix-native-abi`, `ferrix-net`, `nettcp`,
  `netwire`, `ferrix-netring`, `ferrix-process-builder`, `ferrix-fsproto`, `ferrix-lode-core`,
  `ferrix-argon2` and `src/lib/init/restart`, by relative path, as `lode-viewer` already depends on
  `ferrix-lode-core` and the compositor's crates. NS-9 widens the sentence for every native app.
* **Rule 2, "no `asm!` in an app", and the system's unsafe and panic audits.** ferrgate's own
  crates have no `asm!` and no `unsafe` but their system calls (the runtime's pattern). Vendored
  crates do: `graviola` is assembly by design, and the RustCrypto and libcrux crates use
  intrinsics. NS-9's generic rule: the audits skip an app's `third_party/`, which its own
  `deny.toml` and the vendoring checks of §5 hold instead (D-17, Ferrix's ND-7).
* **Rule 3, "the lints are xtask's."** Kept; ferrgate's parser crates add `forbid(unsafe_code)`
  in their own sources, which the rule allows.
* **The image.** ferrgate's two units and eleven handed images go into the initramfs, sealed and
  named by generated rows, because its manifest says so (MANIFEST.md, NATIVE-SERVICES §4).

### 4.2 Layout of `ferrgate/` in the apps repository

| Path | Holds |
|---|---|
| `ferrgate/app.toml` | the contract with xtask, including the `[service]` and `[[test]]` tables of NATIVE-SERVICES §3 and §10, drafted in MANIFEST.md; added with P1's first code: **until then the folder makes `cargo xtask apps` refuse** ("every folder ... is an app, described by its app.toml"), so this design branch is never pinned as it is |
| `ferrgate/Cargo.toml`, `Cargo.lock` | the workspace |
| `ferrgate/lib/` | ferrgate's own libraries, **no outside crate**, `no_std` + `alloc`, `forbid(unsafe_code)`, host-tested, Miri: `http1`, `hpack`, `http2`, `qpack`, `http3`, `quic` (the transport, sans-IO, generic over a packet-protection trait), `websocket`, `webtransport`, `pathrules`, `route`, `fgconf` (TOML subset, schema, validator, budgets), `fgplan`, `proto` (`ferrgate-proto`), `lb`, `cachecore`, `acmecore` (state machine and JSON, no crypto), `dnsstub`, `bundle`, `promtext` |
| `ferrgate/crypto/` | `crypto` (the interface), `provider-a`, `provider-b`, `tlsglue` (rustls's `CryptoProvider` over the interface): the only crates that link outside code |
| `ferrgate/proc/` | the thirteen processes: `super`, `config`, `net`, `tls`, `quic`, `http`, `files`, `proxy`, `cache`, `auth`, `keys`, `acme`, `metrics` |
| `ferrgate/tools/` | `ferrgate-check` (the host validator, from `fgconf`) and the bundle builder, host programs |
| `ferrgate/fuzz/` | the fuzz targets of VERIFICATION.md §2.1 (a cargo-fuzz workspace of its own, found by NS-10's discovery) |
| `ferrgate/tests/` | the app tests' host-side drivers (VERIFICATION.md §3) |
| `ferrgate/third_party/` | vendored outside crates (§5) |
| `ferrgate/docs/` | this design |

## 5. Pinned, vendored, built from source

* **Pinned**: every outside crate as an exact version (`=0.23.48`) in ferrgate's workspace, and
  `Cargo.lock` committed; builds run `--locked --offline`.
* **Vendored**: `cargo vendor` into `ferrgate/third_party/`, committed, with
  the workspace's `.cargo/config.toml` replacing crates.io with that directory. Cargo checks each
  file against `.cargo-checksum.json`, so a vendored file changed by hand fails the build. The
  directory is `third_party`, not `vendor`, because LAYOUT.md gives `vendor/` to hardware vendors.
* **From source**: no prebuilt artefacts; no build script that downloads; build scripts of
  vendored crates read and listed (a crate whose build script runs a C compiler is refused, which
  is why the C-backed crates of §3 are out).
* **Checked**: ferrgate's `deny.toml` (advisories `deny`, yanked `deny`, the licence list, sources:
  the vendored directory only, no git); `cargo deny check advisories` daily on the gate host against
  the RustSec database's head, a failure filed as a row the same day; a check that rustls's `tls12`
  feature and dalek's non-fiat backends are off in the resolved graph.
* **Reviewed on update**: an update is its own commit, with the vendored diff (`cargo vet diff`
  between the two versions, or the diff of `third_party/`) read and summarised in the message; the
  fuzz targets, the known-answer tests, the differential tests and the QEMU rows rerun. `cargo vet`
  with audits imported from organisations that publish them *(from memory: Mozilla, Google, ISRG
  publish cargo-vet audit sets)* records who looked at what, as advice to the reviewer, never in
  place of the diff.
* **Response time**: for an advisory that reaches ferrgate's configuration, a patched build gated
  and offered within the window the customer sets (D-28); a provider's primitive bug is answered at
  once by switching provider in the configuration (`TLS.md` §3.1).
* **Registered**: `gen-soup.py` extended to list ferrgate's workspace in a section of its own (SOUP
  outside the item, with each crate's advisories evaluated), so the register stays generated from
  the graph.

### 5.1 Local patches

A vendored crate is the published one, file for file, except where a patch below says otherwise.
Each patch is a unified diff in `tools/patches/<name>-<version>.patch`, which `tools/vendor.py`
applies after `cargo vendor` and then records, rewriting the changed files' SHA-256 in the crate's
`.cargo-checksum.json` (its `package` hash, the published `.crate`'s that `Cargo.lock` repeats,
stays). So the checksum file always describes the patched source, cargo and xtask's vendoring
check accept it, and a re-vendor reapplies the patch or fails if it no longer applies. A patch
adds no file to the crate (xtask's check wants every file listed), stays as small as its reason,
and is re-read, and dropped if upstream has made it unneeded, whenever the crate is updated.

**Warm builds.** Cargo can reuse an unpatched vendored artifact when its package id and features
stay the same. The pinned libcrux release has no default features upstream. Its local manifest
enables only a marker, `ferrgate-quic-v1`, by default. This changes the artifact fingerprint even on
a host that previously built provider A. Bump that marker when changing the patch. The num-traits
patch removes a build dependency, which changes the dependency graph.

| Crate | Patch | Why |
|---|---|---|
| `num-traits` 0.2.19 | Declare `has_total_cmp` directly and drop the `autocfg` build dependency. | All supported Rust toolchains provide `f64::total_cmp`. Vendored build scripts may not launch compiler probes. |
| `libcrux-chacha20poly1305` 0.0.12 | adds `pub fn chacha20_block(key, nonce, counter) -> [u8; 64]` to `src/lib.rs`: one block of the crate's own HACL* ChaCha20, which it keeps `pub(crate)` inside a private `mod hacl` (11 lines, no change to existing code) | QUIC header protection with ChaCha20 (RFC 9001 §5.4.4) needs the bare cipher at a chosen counter and nonce, which the AEAD's API cannot give; the patch keeps the primitive provider A's verified one rather than adding a second ChaCha20 crate (d12h, 2026-12-12) |
| `rustls` 0.23.48, `rustls-pki-types` 1.16.0, `rustls-webpki` 0.103.17, `once_cell` 1.21.4 | Add a native-target manifest dependency named `std`. The workspace resolves it to Ferrix's in-tree `ferrix-std` with its default allocator disabled. | The QUIC handshake API requires the std feature. Native services already supply a bounded allocator. TLS receives an explicit time provider. Host builds keep the toolchain's std. |
