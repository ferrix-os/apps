#!/bin/bash
# STARLING_ELF is the static musl executable README.md builds.
set -euo pipefail
test "$1" = x86_64
: "${STARLING_ELF:?set STARLING_ELF to the static musl executable}"
if LC_ALL=C readelf -l "$STARLING_ELF" | grep -q INTERP; then
    echo "Expected a static executable: $STARLING_ELF" >&2
    exit 1
fi
install -m 755 "$STARLING_ELF" "$2/starling"
# The image starts it: the link `svc enable` would make.
ln -sfn /etc/ferrix/units/starling.service "$2/wanted"
