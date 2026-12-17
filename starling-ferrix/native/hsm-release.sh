#!/bin/bash
set -euo pipefail
umask 077
cd "$W"
out=$W/oci-boot/live
openssl x509 -in "$out/chain.pem" -pubkey -noout |openssl pkey -pubin -outform DER >"$out/spki.der"
openssl x509 -in "$out/chain.pem" -noout -checkend 604800
fp=$(openssl x509 -in "$out/voice.pem" -noout -fingerprint -sha256|cut -d= -f2)
test "${#fp}" = 95
mkdir -p "$out/hsm-site"
cp -a direct-web/site/. "$out/hsm-site/"
echo "Starling demo.ferrix-os.org:64738 certificate SHA-256 $fp" >"$out/hsm-site/starling-fingerprint.txt"
bash hsm-starling.sh live
cp netport/hsm/voice.der "$out/voice.der"
bash hsm-build.sh live
cd "$out"
python3 - <<'PY'
from pathlib import Path as P
from hashlib import sha256
import ssl
w=P('web').read_bytes()
a=P('native-app').read_bytes()
assert P('chain.pem').read_bytes() in w
assert P('spki.der').read_bytes() in w
assert P('../root.der').read_bytes() in w
assert P('../hsm-ca.der').read_bytes() not in w
assert P('voice.pem').read_bytes() in a
assert P('voice.der').read_bytes() in a
assert b'envsiizraagpe-crypto' not in a
assert b'-----BEGIN PRIVATE KEY-----' not in a+w
assert b'vaultsecret.oc1.' not in w
assert w.count(sha256(b'ferrix-direct-metrics-placeholder').digest())==1
assert P('hsm-site/starling-fingerprint.txt').read_bytes().strip() in w
assert b'.lab-login' not in a and b'FX_TEST_ADMIN' not in a
PY
tar czf hsm-release.tgz web signer native-app
sha256sum hsm-release.tgz web signer native-app
