# Ferrgate BIOS signer migration

## Provisioning

Generate four fresh independent random 32-byte binary files outside the repositories and site tree. Never reuse the previous shared key. Restrict access to the build operator and appropriate edge service. The build variables take absolute paths.

| Build variable | Edge file | Consumer |
|---|---|---|
| FERRGATE_METRICS_KEY | metrics.key | Gateway via METRICS_KEY |
| FERRGATE_BOOT_KEY | boot.key | unlock.py |
| FERRGATE_ACTIVATE_KEY | activate.key | unlock.py |
| FERRGATE_ACME_KEY | acme.key | auth.py |

The Python helpers look beside their scripts. Separate their service accounts and file permissions. Keep the existing public chain, SPKI, account thumbprint, site and network configuration. All four keys must be set together. Omitting all four disables authenticated samples, tickets, boot attestation and activation. No legacy fallback is provided.

Build the BIOS web and signer together in a protected clean workspace. Treat Cargo output, signer, disk image, backups and build caches as sensitive. The four keys are embedded in the isolated signer. The TLS private scalar is still provisioned in memory. Never publish a provisioned image.

## Rollout

1. Stage the matching image, gateway, unlock helper and certificate hook together. The replica script generates its own temporary keys. Run it on a Linux KVM host before production rollout.
2. Check the console fingerprint independently before unlocking. Verify the TLS certificate, a fresh authenticated sample, ACME registration and a worker restart. Reject stale samples and activation proofs from another boot.
3. Switch traffic only after these checks. If staging fails, keep traffic on the prior deployment. Retire the shared credential and any copies once cutover is verified.

For other sample verifiers, compute HMAC-SHA256 with the metrics key over ASCII 'ferrix-stats-v2', LF, the 32-character nonce, LF and the raw SHA-256 digest of the exact JSON bytes. The response remains lowercase hex MAC, LF and JSON. Older v1 monitors require an update.

## Assurance and limits

The existing signer owns all four operations. Terminating it affects all four. It binds boot and activation proofs to its own fresh recipient key and verifies authorization before HPKE unwrap. The HTTP process can still ask for a tag on arbitrary sample digests, serve misleading responses, bypass its own ACME response policy or read decrypted HTTP data. Metrics tags establish origin and nonce binding only. Independent measurement would require a trusted collector.

With ordinary BIOS build inputs, run cargo test --example auth in ferrgate/deploy/bios and run node edge/test.mjs with PAGES_DIR set to a built website. Host tests use synthetic keys.
