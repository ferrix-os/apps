# Ferrix TLS keys on Oracle

## Architecture

The Ferrix TLS driver holds an instance-principal session and two fixed
key identifiers. It signs TLS 1.3 server CertificateVerify messages. The
two approved inputs are SHA-256 and SHA-384 transcript hashes. The driver
constructs the RFC 8446 context, computes SHA-384, and asks KMS to sign
that digest. The HSM holds both P-384 private keys. Enrollment uses a
separate host executable. No raw digest interface is exposed on the
guest's service channels.

Ferrgate uses its existing KeyChannel interface. Only key 1 is mapped
to the website identity. The Starling gateway's single certificate lookup
is redirected in a disposable build copy to ferrix-tls-key. Its public
ServerKey trait is independent of OCI. The Ferrix adapter supplies the
leaf certificate and SPKI, checks they match, then forwards only the
transcript hash and request ID over Starling's existing private channel.
The receiving end selects the voice slot. Starling never selects a cloud
key ID. The health probe also uses this public certificate.

The HSM integration is a deployment overlay. The driver runs in the web
process, which must be trusted with permission to request signatures for
both identities. It cannot export the HSM keys. The session authenticates
the VM, including any OS booted for recovery. The legacy boot image and
the Starling data store can still contain the prior identities. A change
of signing keys does not erase those backups or revoke past certificates.

## Testing

Use a private direct-boot lab prepared by the existing build scripts.
Set W and BASE to the lab and baseline paths. Use the same offline Cargo
cache, target, toolchain and fixture Python environment as vault-build.sh.

1. Prepare the private test CA with hsm-mock.py prepare.
2. Run bash hsm-starling.sh lab and bash hsm-build.sh lab.
3. Run python3 hsm-test.py, then repeat with deny-web and deny-voice.
   The mock verifies both OCI request signatures. The ordinary run
   requires both signing slots. The negative runs require an actual
   request to the denied slot and no successful fallback.
4. Run hsm-install-test.py against the previous public templates, the
   verified block driver and the candidate archive. Use dummy secrets only.

## Operational limits

A new full handshake requires a regional KMS round trip. Signing runs
synchronously and temporarily queues up to 256 other frames. The KMS
connection is kept for up to 50 seconds without use and 10 minutes in all,
so a handshake soon after another does not pay for a new one; one that has
died costs a second attempt, two seconds later at most. Each slot admits at
most 16 signing attempts per one-second window. A web handshake past that
waits for the next window, within its own 15 seconds; an HTTP/3 or voice
handshake past it is rejected. An outage can reject new connections. The service uses fixed Frankfurt
endpoint addresses and a pinned trust root. Check both when OCI changes
addresses or certificate chains. KMS signing does not renew certificates.
Keep the ACME account on the operator PC. Verify the new certificate's
SHA-256 fingerprint independently before updating Starling client pins.

The original firmware has a zero-second timeout. Serial Escape did not
reach setup during two direct boots. Avoid assuming that a console
connection provides offline disk access. Before any image replacement
record the original boot volume OCID, confirm preservation, and verify
the storage quota and a recovery path. Never activate stale recovery
Starling services. The live Starling partition must not be modified by
the installer.
