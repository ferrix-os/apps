#!/bin/bash
# Rebuild only the disk process in the existing private direct-boot lab.
set -euo pipefail
umask 077
cd "$W"
lab="$W/direct-study"
fx="$lab/fx"
out="$fx/build/x86_64/direct-test"
src="$fx/src/user/system/native/drivers/block/virtio-blk/src/main.rs"
export TMPDIR="$lab/tmp" FERRIX_STARLING_DISK=lab-06 FERRIX_STARLING_STORE=1 FERRIX_DIRECT=oracle-demo
case "$1" in
    test-invalid)
        # Substitute an invalid CDB in the lab only to elicit 05/20/00.
        sed 's/Op::Flush=>0x35/Op::Flush=>0xff/' direct-scsi.rs > "$src"
        grep -q 'Op::Flush=>0xff' "$src"
        ;;
    normal) cp direct-scsi.rs "$src" ;;
    *) exit 2 ;;
esac
cd "$fx"
RUSTFLAGS='-C relocation-model=static' cargo build --locked --offline --target x86_64-unknown-none -p ferrix-blk
objcopy --strip-all target/x86_64-unknown-none/debug/blk "$out/native/starling-blk"
cd "$out/native"
printf '%s\n' net web signer fg-lode native-app starling-counter starling-block-v1 starling-runtime starling-blk |
    cpio --quiet --reproducible -o -H newc > "$lab/esp/FERRIX/INITRD.IMG"
sha256sum starling-blk
