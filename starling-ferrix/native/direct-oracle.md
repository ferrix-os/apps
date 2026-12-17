# Oracle direct boot

## 2026-12-17 unattended boot

The firmware discarded Boot0003 on reboot despite matching readback.
GRUB also failed to find the second ESP, F0E5-70A5. Both approaches
are obsolete. The primary disk entry Boot0002 now boots Ferrix directly
from EFI/BOOT/BOOTX64.EFI on 349D-B205. No BootNext is required.
`direct-primary.sh` was the one-time migration. The primary ESP now
holds the active kernel, command line and initrd. The second ESP has a
separate copy. Both contain a manual boot secret and encrypted TLS key.
The recovery units `starling-edge` and `ferrix-starling` are disabled to
prevent writes to their stale copy. Keep the second volume attached.
It contains the ESP and the authoritative Starling data.

The native web process uses IMDSv2 and OCI instance principal federation
before opening listeners. FerrixBoot can read the single ferrix-demo-boot
secret. The signer decrypts its authenticated P-384 envelope in RAM.
Any OS running on this instance can obtain the wrapping material, including
recovery. This demo trusts DMA drivers and the integrity of the ESP.
The operator HPKE path still uses the shared boot secret on that partition.

The client uses a fixed list of Frankfurt service addresses and a pinned
DigiCert root. Check these if startup fails. Look for OCI-VAULT-READY or
OCI failed stage in serial history. Changing the CURRENT secret requires
resealing the key. Certificate renewal and deployment remain manual.
The certificate expires 2027-03-16 21:18:56 UTC.

Linux is offline. Recovery requires firmware or offline disk access.
On the primary ESP, RECOVERY/redhat was EFI/redhat. RECOVERY/BOOTX64.EFI
and RECOVERY/fbx64.efi were in EFI/BOOT. Preserve Ferrix before restoring
these paths. The old GRUB custom.cfg is disabled as custom.cfg.off.
On the secondary ESP, MANUAL.IMG retains the previous manual-unlock boot.
The earlier pre-repair archive is INITRD.OLD or its compressed INITIAL.GZ.
Never rerun direct-switch.sh on the populated disk. Keep personalized
images, credentials and envelopes out of source control.

## 2026-12-17 storage repair

The initial serial capture showed `disk stopped Some(81)`. On the same
Oracle data LUN, READ CAPACITY and the marker read succeeded. SYNCHRONIZE
CACHE(10) returned CHECK CONDITION 05/20/00, invalid opcode. MODE SENSE(6)
with DBD and page 8 returned a 24-byte page response starting with
`17 00 10 00 08 12 00`. Write caching is disabled and DPOFUA is set.
Linux assigned the data disk sda on this recovery boot. Verify the
volume ID, SCSI path and partition GUID on each boot.

The driver now handles this specific refusal at startup by checking the
current cache page and requiring FUA on each synchronous WRITE(10).
Other failures still stop the service. In the private lab, use
`bash direct-rebuild.sh test-invalid` to substitute an unsupported
flush opcode. Run `FX_TEST_WRITETHROUGH=1 python3 direct-test.py`
and `DENY=writeback python3 direct-negative.py`.
Always rebuild with `bash direct-rebuild.sh normal` before release.
The installed normal driver SHA-256 is
`5f80e597edc52f6094a8a05224e76d05bff9070456fa247fca5c413db50d89e6`.
The original initrd is retained as FERRIX/INITRD.OLD. The installer
targets only the December 16 archive and refuses to overwrite a backup.
The recovery copy had 11 extra empty WAL files. Every pre-existing file
matched the direct volume before cutover.

On Oracle the new native boot passed two guest logins, a private message,
authenticated UDP pings, bidirectional Opus silence and replay rejection.
Both websites returned 200 over HTTP/2 and HTTP/3. BootNext was one-time.
The recovery disk is now a stale snapshot. Reconcile the direct volume
before accepting traffic on any recovery server.

## 2026-12-16 first boot

The supervised EFI BootNext trial reached the native Ferrix dashboard on
92.6.24.78. Both demo names returned HTTP/2 200 with default curl on Nazuna.
Windows Schannel curl failed the handshake. The dashboard reported 1,031,044
KiB managed and 55.37 MiB in use at 213 seconds with Starling offline.

The customer chose to leave this boot running with chat and voice down.
Both starling-blk and starling exited with zero restarts. Peak RSS was
52 KiB and 46,980 KiB respectively. The public TLS connection on port 64738
reset before a certificate arrived. The cause is unconfirmed. Capture the
OCI serial console history before another boot and match the block process
exit code against direct-scsi.rs. Preserve the device, capacity, partition
and identity checks. Two successful lab boots did not reproduce the outage.

Search the serial log for `disk     stopped Some(N)`. The negative controls
in direct-negative.py matched 83 for capacity and 84 for identity. Both a
wrong target and read-only media can produce 79 or 81, so those codes alone
cannot identify the cause. Code 77 means the completion timed out, 78 means
a descriptor or device status check failed, and 82 means an unexpected
response length, residual or sense length. Record the code before changing
the driver. Check the actual LUN and PCI address on recovery.

For a public read-only health check from a compatible TLS client, fetch
https://demo.ferrix-os.org/metrics.json and inspect the running flags for
`services.starling` and `services.starling-blk`. The fingerprint file is
static and can return HTTP 200 while the server is down.

