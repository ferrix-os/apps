#!/bin/bash
# Build fg-keys-oci: `build.sh test` runs its host tests
# (`build.sh test -- --ignored` one against a real authority), `build.sh OUT` writes
# the native program to OUT. Cargo reads its configuration from where it runs,
# and ferrgate's allows no crate from outside third_party/, where this
# workspace's RSA crates are not; so it runs from /, and says here what that
# file and the Ferrix tree's say for the target.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
out=$(realpath -m "${1:?test, or a file to write}")
# The tree's toolchain (rust-toolchain.toml), which / does not name.
RUSTUP_TOOLCHAIN=$(cd "$here" && rustup show active-toolchain | cut -d' ' -f1)
export RUSTUP_TOOLCHAIN
export LIBCRUX_DISABLE_SIMD128=1 LIBCRUX_DISABLE_SIMD256=1
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$here/target}
manifest=(--locked --manifest-path "$here/Cargo.toml")
cd /
if [ "$1" = test ]; then
    shift
    exec cargo test "${manifest[@]}" --lib "$@"
fi
cargo build "${manifest[@]}" --release --bin fg-keys-oci --target x86_64-unknown-none --config 'target.x86_64-unknown-none.rustflags=["-Clink-arg=-zmax-page-size=4096","-Crelocation-model=pie","-Clink-arg=-no-pie","-Cforce-frame-pointers=yes","--cfg","aes_backend=\"soft\"","--cfg","polyval_backend=\"soft\"","--cfg","sha2_backend=\"soft\""]'
install -m 755 "$CARGO_TARGET_DIR/x86_64-unknown-none/release/fg-keys-oci" "$out"
