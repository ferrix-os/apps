#!/usr/bin/env python3
"""Turn this checkout's ferrgate into the Oracle deployment, for one image.

    overlay.py PROGRAM SITE CHAIN SETTINGS [--test]

PROGRAM is build.sh's fg-keys-oci, SITE a folder of pages, CHAIN the public
certificate chain and SETTINGS the vault's (oracle.conf, or mock.py's). It
writes them under deploy/oci/out/ and rewrites app.toml: its [service] becomes
service.toml, its deployment files these. --test adds the app test `oci`. Undo
it with `git checkout app.toml`; never commit it.
"""

import pathlib
import re
import shutil
import sys
import time

from site_bundle import bundle

HERE = pathlib.Path(__file__).resolve().parent
APP = HERE.parent.parent
OUT = HERE / "out"

program, site, chain, settings = map(pathlib.Path, sys.argv[1:5])
OUT.mkdir(exist_ok=True)
shutil.copy(program, OUT / "fg-keys-oci")
shutil.copy(chain, OUT / "chain.pem")
shutil.copy(settings, OUT / "oracle.conf")
if "PRIVATE KEY" in (OUT / "chain.pem").read_text():
    sys.exit("the chain holds a private key")
# A site published later than now is a newer one than the image's.
if re.search(r"^store *=", (OUT / "oracle.conf").read_text(), re.M):
    with open(OUT / "oracle.conf", "a") as file:
        file.write(f"since = {int(time.time())}\n")
digest = bundle(site, OUT / "site.fgb")
config = (HERE / "ferrgate.fgconf.toml").read_text().replace("@SITE@", digest)
(OUT / "ferrgate.toml").write_text(config)

manifest = (APP / "app.toml").read_text()
start = manifest.index("[service]\n")
end = manifest.index("[[test]]", start)
manifest = manifest[:start] + (HERE / "service.toml").read_text() + "\n" + manifest[end:]
for was, now in (
    ("deploy/ferrgate.fgconf.toml", "deploy/oci/out/ferrgate.toml"),
    ("deploy/site.fgb", "deploy/oci/out/site.fgb"),
    ("deploy/chain.pem", "deploy/oci/out/chain.pem"),
):
    if manifest.count(f'from = "{was}"') != 1:
        sys.exit(f"app.toml does not install {was} once: was the overlay applied already?")
    manifest = manifest.replace(f'from = "{was}"', f'from = "{now}"')
added = ""
for name, to, mode in (
    ("fg-keys-oci", "usr/lib/ferrgate/fg-keys-oci", "755"),
    ("oracle.conf", "etc/ferrgate/oracle.conf", "644"),
):
    added += f'[[package.files]]\nfrom = "deploy/oci/out/{name}"\nsource = "folder"\nto = "{to}"\nmode = "{mode}"\n\n'
manifest = manifest.replace("[build]\n", added + "[build]\n", 1)
if "--test" in sys.argv:
    manifest += """
[[test]]
name = "oci"
guest = "sleep 20"
expect = ["fg-keys-oci: first signature by the vault"]
profiles = ["max", "fast"]
memory = "1024"
timeout = "900"
host = "deploy/oci/test.sh"
forward = ["443", "80"]
service = "deploy/oci/service.toml"
"""
(APP / "app.toml").write_text(manifest)
print(f"overlaid; the site's digest is {digest}")
