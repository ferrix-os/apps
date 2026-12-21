#!/bin/bash
set -euo pipefail
umask 077
cd "$W"
export TMPDIR="$W/direct-study/tmp" CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0
l="$W/direct-study"
out="$l/release"
mkdir -p "$out/native" "$out/esp/FERRIX" "$out/esp/EFI/Ferrix"
openssl x509 -in direct-public.pem -checkend 604800 -noout
openssl x509 -in direct-public.pem -noout -checkhost demo.ferrix-os.org
openssl x509 -in direct-public.pem -noout -checkhost container.demo.ferrix-os.org
openssl x509 -in direct-public.pem -pubkey -noout|openssl pkey -pubin -outform DER >"$out/spki.der"
printf ferrix-direct-metrics-placeholder |openssl dgst -sha256 -binary >"$out/metrics"
cd direct-web
export CARGO_TARGET_DIR="$PWD/target" FERRGATE_SITE="$PWD/site" FERRGATE_CIDR=10.0.0.135/24 FERRGATE_GATEWAY=10.0.0.1
export FERRGATE_CHAIN="$W/direct-public.pem" FERRGATE_SPKI="$out/spki.der" FERRGATE_METRICS_KEY="$out/metrics"
export FERRGATE_DIAGNOSTICS=on FERRGATE_NET_DIAGNOSTICS=on FERRGATE_NATIVE_VHOST=on
cd tree/src/user/apps/.web-source
cargo build --locked --offline --features native-starling --manifest-path deploy/bios/Cargo.toml --target x86_64-unknown-none --config 'target.x86_64-unknown-none.rustflags=["-C","relocation-model=static"]' --bin web --bin signer
cp "$l/fx/build/x86_64/direct-test/native/"* "$out/native/"
for b in web signer;do objcopy --strip-all "$CARGO_TARGET_DIR/x86_64-unknown-none/debug/$b" "$out/native/$b";done
cd "$out"
cp "$l/esp/EFI/BOOT/BOOTX64.EFI" esp/EFI/Ferrix/Ferrix.efi
cp "$l/esp/FERRIX/"{CMDLINE.TXT,KERNEL.ELF} esp/FERRIX/
cp "$l/volume.id" .
(cd native && printf '%s\n' net web signer fg-lode native-app starling-counter starling-block-v1 starling-runtime starling-blk | cpio --quiet --reproducible -o -H newc > ../esp/FERRIX/INITRD.IMG)
python3 - <<'PY'
from pathlib import Path
import os
w=Path(os.environ['W'])
p=Path('esp/FERRIX/INITRD.IMG').read_bytes()
for f in [Path('volume.id'),Path('metrics'),Path('spki.der'),w/'direct-public.pem']:
    assert p.count(f.read_bytes())==1,f
assert (w/'direct-web/private/metrics').read_bytes() not in p
assert (w/'direct-web/private/key').read_bytes() not in p
assert b'-----BEGIN PRIVATE KEY' not in p
assert len(p)<72<<20
PY
sha256sum esp/FERRIX/* esp/EFI/Ferrix/* volume.id >SHA256SUMS
tar czf "$W/direct-release.tgz" SHA256SUMS esp volume.id
cat SHA256SUMS
sha256sum "$W/direct-release.tgz"
