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
| `overlay.py PROGRAM SITE CHAIN SETTINGS` | put all of it into this checkout's `app.toml` for one image build; never commit that |
| `mock.py`, `test.sh` | the vault, login, metadata and resolver as a stand-in, and the app test `oci` that `overlay.py --test` adds |

The settings file has six lines: `metadata`, `resolver`, `identity`, `vault`
(each `host:port`, the first two as addresses), `key` (the key's OCID) and
`root` (base64 DER of the one root both services' certificates must come
from). None is a secret, and the private key exists nowhere outside the vault.

Without a login or the vault, a handshake fails and the visitor gets no page;
the signer logs in again by itself. It signs at most 16 times a second and
keeps one connection to the vault. It sends from ports 61100 to 61199, on which
nothing listens.

The figures at `/metrics/now.json` are counts each unit made itself, so a unit
that restarts starts again at zero. `/metrics/history.json` has the whole
uptime in at most 240 moments: when they are full, every second one goes.

HTTP/2 and HTTP/3 are previews here (docs/CONFIG.md). HTTP/3 needs UDP 443 open
in the cloud's network rules too.
