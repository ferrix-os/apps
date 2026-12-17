# Oracle deployment verification, 16 December 2026

This record updates the [pre-deployment review](SECURITY-REVIEW.md).
The scope is the native Ferrix appliance on the existing Oracle Linux host.
No certification, penetration-test pass or general security assurance is implied.

## Guest and release

- Lab kernel SHA-256 `ebb2fb0acc762b1499e2efb02f1a13ac487911f5696d09edeb3d7a86a54cc7de`.
- Staged QCOW2 SHA-256 `00758d7ea3b7c44482d1a6ae0445cf3bdaf1e6f91c3b1f6c26993c069b1dd03a`.
- Unpersonalized raw SHA-256 `052269aad574e26804d98da7dc1e55d589a6c0e85931b141fb5d2209e2f941d0`.
- The build scripts specialize the existing isolated lab tree. The packaging
  step reuses the tested kernel, network, disk and logger executables and
  substitutes the Oracle website assets. The tests use disposable credentials.
  The host injects its metrics secret only into the local copy. The stopped
  data partition was matched by SHA-256 before boot. The previous disk remains
  on the host. After reopening, preserve new writes before any disk rollback.
- The deployment scripts are one-time migration records. Their paths, hashes,
  and expected previous state are specific to this run. Do not rerun them as
  a generic updater. Keep disk images, secrets and raw serial output private.

## Checks and boundaries

1. Q35, VT-d and ACCESS_PLATFORM. Both KVM lab and live Oracle reported
   stream 0x18 in network domain 1 and stream 0x30 in disk domain 2.
   Seven PCI functions were covered, zero untranslated, bypassing or unresolved.
   Interrupt remapping remains off. The check covers DMA translation only.
   This virtual CPU also reports incomplete Spectre v2 protection into ring 0.
2. The exact NFIT describes one 64 MiB image at 4 GiB. The monitor reported
   nv-rom at 0x100000000 through 0x103ffffff on both hosts. The backing is
   root-owned, read-only and unarmed. Page copies are verified before mapping.
   Lab refusal controls passed for missing network and disk ACCESS_PLATFORM
   (driver 5 and disk 105), missing VT-d and armed backing (power off),
   and corrupt executable pages (DEMAND refused). Oracle detached 11,724 pages.
   Read count rose from 3,771 to 3,796 during private acceptance.
3. The logger now accepts the variable-size record format. Only numeric
   counters from its status message are emitted to serial. Lab session, UDP,
   admin and plugin tests passed with 31 records, zero drops and zero clipping.
   Oracle sampled 13 records with zero drops, clipping or restarts. On orderly
   stops a best-effort hook keeps up to four local snapshots of at most 1,024
   entries each. It retains timestamps, sequence numbers, priorities and
   counters only. A pre-switch snapshot exists. Crash recovery and complete
   authentication and administrative audit coverage remain unverified.
4. The proxy limits each IPv4 source to 8 TCP connections and 16 UDP mappings.
   Burst and refill limits apply to new sessions, packets and bytes.
   Local mock tests verified separation and expiry. Shared NATs share these
   budgets. No sustained load test was performed. Both public sites and two
   pinned TLS clients passed, including authenticated bidirectional UDP voice
   and replay rejection. Live Doc remains private.
5. The [public fingerprint](https://demo.ferrix-os.org/starling-fingerprint.txt)
   matched the previously saved pin and the live TLS leaf. The self-signed
   localhost identity still needs pinning. This static publication must be
   updated with any certificate change. Web certificate renewal is separate.
6. Only the Oracle Linux host runs sshd. Its effective settings now deny root
   and password logins. A fresh opc public-key session and sudo passed.
   No additional cloud resources were provisioned.
