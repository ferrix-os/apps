#!/bin/bash
# Keep the server, private lab data and BusyBox out of the desktop package.
set -euo pipefail
test "$1" = x86_64
out="$2/starling-ferrix"
install -d "$out/max"
install -m 644 README.md rooms.patch "$out/"
install -m 755 build-max.sh desktop-max.sh smoke-max.py udp-max.py "$out/"
install -m 644 max/app.toml "$out/max/"
install -m 755 max/build.sh max/init.sh "$out/max/"
