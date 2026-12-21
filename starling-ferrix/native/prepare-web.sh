#!/bin/bash
# Locate the BIOS web service in a disposable, already copied source tree.
# The relative link must stay inside that copy when relay and direct fork it.
set -euo pipefail
cd "${1:?private lab source tree}"
# Keep the original depth for Cargo dependencies relative to the workspace.
cd src/user/apps
shopt -s nullglob
sources=(*/deploy/bios/src/main.rs)
if (( ${#sources[@]} != 1 )); then
    echo "Expected one BIOS web service in the prepared lab tree" >&2
    exit 1
fi
root=${sources[0]%/deploy/bios/src/main.rs}
test "$(realpath "$root")" = "$(pwd -P)/$root"
test -f "$root/deploy/bios/Cargo.toml"
if [[ ! -L .web-source ]]; then
    ln -sT "$root" .web-source
fi
test "$(readlink .web-source)" = "$root"
