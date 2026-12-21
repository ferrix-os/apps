#!/bin/bash
set -euo pipefail
umask 077
export V="$W/oci-boot" WEB="$W/direct-web" LIBCRUX_DISABLE_SIMD128=1 LIBCRUX_DISABLE_SIMD256=1
export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_TARGET_DIR="$V/native"
export FERRGATE_SITE="$WEB/site" FERRGATE_CIDR=10.0.0.135/24 FERRGATE_GATEWAY=10.0.0.1
export FERRGATE_DIAGNOSTICS=on FERRGATE_NET_DIAGNOSTICS=on FERRGATE_NATIVE_VHOST=on
cd "$W"
mkdir -p "$V"
cp vault-client.toml "$V/Cargo.toml"
cp vault-client.rs vault-check.rs hsm-oci.rs "$V/"
export F="$WEB/tree/src/user/apps/.web-source"
export B="$F/deploy/oci"
cd "$V"
openssl x509 -in /usr/share/ca-certificates/mozilla/DigiCert_Global_Root_G2.crt -outform DER -out root.der
echo 'cb3ccbb76031e5e0138f8dd39a23f9de47ffc35e43c1144cea27d46a5ab1cb5f  root.der'|sha256sum -c -
case "$1" in
 lab)
    export FERRGATE_CHAIN="$WEB/private/chain.pem" FERRGATE_SPKI="$WEB/private/spki.der" FERRGATE_METRICS_KEY="$WEB/private/metrics"
    cp test-ca.der root.der
    features=native-starling,mock-vault
    ;;
 live)
    export FERRGATE_CHAIN="$W/direct-public.pem" FERRGATE_SPKI="$W/direct-study/release/spki.der" FERRGATE_METRICS_KEY="$W/direct-study/release/metrics"
    features=native-starling
    ;;
 *) exit 2 ;;
esac
export MODE="$1"
python3 "$W/vault-build.py"
cargo build --offline --manifest-path "$B/Cargo.toml" --features "$features" --target x86_64-unknown-none --config 'target.x86_64-unknown-none.rustflags=["-C","relocation-model=static","--cfg","aes_backend=\"soft\"","--cfg","polyval_backend=\"soft\"","--cfg","sha2_backend=\"soft\""]' --bin web --bin signer
mkdir -p "$V/$1"
for bin in signer web;do objcopy --strip-all "$CARGO_TARGET_DIR/x86_64-unknown-none/debug/$bin" "$V/$1/$bin";done
cd "$V/$1"
sha256sum web signer
