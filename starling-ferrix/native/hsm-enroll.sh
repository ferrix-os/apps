#!/bin/bash
set -euo pipefail
cd "$W"
mkdir -p enrollment
cp vault-client.toml enrollment/Cargo.toml
cp hsm-oci.rs enrollment/
cat vault-client.rs hsm-metadata.rs >enrollment/vault-client.rs
sed '/^fn main()/,$d' vault-check.rs >enrollment/vault-check.rs
cat hsm-enroll.rs >>enrollment/vault-check.rs
cd enrollment
openssl x509 -in /usr/share/ca-certificates/mozilla/DigiCert_Global_Root_G2.crt -outform DER -out root.der
echo 'cb3ccbb76031e5e0138f8dd39a23f9de47ffc35e43c1144cea27d46a5ab1cb5f  root.der'|sha256sum -c -
export LIBCRUX_DISABLE_SIMD128=1 LIBCRUX_DISABLE_SIMD256=1 CARGO_TARGET_DIR="$W/oci-boot/target"
cargo build --offline --release --target x86_64-unknown-linux-musl
cp "$CARGO_TARGET_DIR/x86_64-unknown-linux-musl/release/vault-check" hsm-enroll
./hsm-enroll
sha256sum hsm-enroll
