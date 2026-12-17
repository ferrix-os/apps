# Ferrix Oracle demo security review

16 December 2026 · Read-only review of the deployed Starling appliance, host
service configuration, current boot logs, and recorded KVM tests. No active
penetration testing, stress testing, or production configuration changes.
This does not assess other Ferrix profiles or establish certification.

## Decision

Use this demo for disposable test accounts and non-sensitive conversations.
Defer sensitive workloads until the controls below have been verified.
Priorities reflect the deployment's trust assumptions and consequences.
No successful compromise was demonstrated.

## Findings and acceptance checks

1. **Guest isolation.** The current boot reports degraded trusted mode and
   unrestricted device DMA within the guest. The privileged device drivers
   therefore belong to the trusted computing base. Process permissions alone
   cannot isolate their DMA. There is no evidence here of access outside the
   VM. Enable and validate per-device DMA domains or keep untrusted workloads
   on separate VMs. Check that the boot log confirms translation for every
   DMA-capable device and run the project's isolation tests on that topology.
   [DMA isolation background](https://docs.kernel.org/driver-api/vfio.html)

2. **Starling identity.** A TLS 1.3 connection to the guest matched the saved
   pin. The self-signed certificate has only localhost in its DNS names and
   expires in 4096. The public name demo.ferrix-os.org will fail ordinary
   hostname verification. A pinned client and a first-time client have
   different trust guarantees. Use a dedicated matching certificate and
   automate rotation, or distribute a verified fingerprint independently.
   Plan migration for clients that pin the existing identity. Test a new
   client and a returning client through renewal. The web gateway's certificate
   does not cover this separate service automatically.
   [RFC 9525](https://www.rfc-editor.org/rfc/rfc9525.html)

3. **Audit continuity.** The serial log contained 27 warnings of potential
   queued log loss and three restart cooldown messages. Actual lost record
   count is unknown. Establish durable delivery or bounded local retention
   with drop counters. Verify sequence continuity across a controlled
   service restart and confirm authentication and administrative events are
   available without recording secrets.
   [OWASP logging guidance](https://cheatsheetseries.owasp.org/cheatsheets/Logging_Cheat_Sheet.html)

4. **Availability.** The deployed relay matches oracle-edge.py and bounds
   total connections and UDP mappings. It has no per-source fairness policy.
   The guest's host service peaked at about 235.5 MiB against 260 MiB with
   zero cgroup OOM events at inspection. This is separate from the guest
   dashboard. Define per-source limits with shared networks in mind, monitor
   legitimate session latency and rejections, and qualify capacity in an
   isolated lab before increasing traffic. The observed headroom alone
   cannot predict denial-of-service resistance.
   [OWASP resource controls](https://owasp.org/API-Security/editions/2023/en/0xa4-unrestricted-resource-consumption/)

## Verified protections and limits

- SELinux was enforcing. SSH password and keyboard-interactive authentication
  were disabled. SSH configuration permits root key authentication, although
  authorization of any actual root key was not checked.
- The guest service had no Linux capabilities, NoNewPrivileges, strict
  filesystem protection and loopback-only IP policy. Live Doc listened on
  loopback. The web gateway and Starling relay matched the reviewed files by
  SHA-256. The public web routes intentionally expose telemetry.
- The paging medium was root-owned and read-only to the service. No demand
  refusal appeared in the current boot log. [Lab results](demand-verified.txt)
  include malformed media rejection, denial of a guest ACL request, and
  rejection of an invalid Live Doc token. Those checks cover specific cases.
- Unverified areas include client trust behavior on first use, host patch
  currency, independent backup restoration, broader privilege separation,
  end-to-end log completeness, and broader network and kernel security.

