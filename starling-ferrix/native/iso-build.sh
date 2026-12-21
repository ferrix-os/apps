#!/bin/bash
set -euo pipefail
umask 077
cd "$W"
export L="$W/iso-study" FX="$W/iso-study/fx" TMPDIR="$W/iso-study/tmp" FERRIX_STARLING_DISK=lab-06 FERRIX_STARLING_STORE=1
mkdir -p "$FX" "$L/deploy/rooms" "$L/deploy/ferrix/private" "$TMPDIR"
if [[ ! -f "$FX/Cargo.toml" ]];then
    cp -a "$W/server-volume/fx"/{Cargo.toml,Cargo.lock,src,tools,.cargo} "$FX/"
    cp "$W/server-volume/deploy/rooms/kernel.sh" "$L/deploy/rooms/"
fi
python3 split-kernel.py
python3 service-metrics.py
sed s/cache-study/iso-study/g install-cache.py > "$L/stage.py"
python3 "$L/stage.py"
python3 iso-install.py
bash "$L/deploy/rooms/kernel.sh"
cd "$FX"
src=src/boot/common/bios
out=build/x86_64/iso-test
export GRUB_PC_DIR=/tmp/ferrix-native-6293/grub/usr/lib/grub/i386-pc
mkdir -p "$out/iso/boot/grub"
cp "$L/deploy/ferrix/private/KERNEL.ELF" "$out/"
RUSTFLAGS='-C relocation-model=static' cargo build --locked --offline --target x86_64-unknown-none -p ferrix-blk -p ferrix-net-driver
mkdir -p "$out/native"
cp "$W/volume/fx/build/x86_64/cached-test/native/"* "$out/native/"
RUSTFLAGS='-C relocation-model=static' cargo build --locked --offline --target x86_64-unknown-none --manifest-path "$W/relay/tree/src/user/apps/.web-source/deploy/lode/Cargo.toml" --target-dir "$FX/target" --bin fg-lode
objcopy --strip-all target/x86_64-unknown-none/debug/fg-lode "$out/native/fg-lode"
objcopy --strip-all target/x86_64-unknown-none/debug/blk "$out/native/starling-blk"
objcopy --strip-all target/x86_64-unknown-none/debug/net "$out/native/net"
(cd "$out/native" && printf '%s\n' net web signer fg-lode native-app starling-counter starling-block-v1 starling-runtime starling-blk | cpio --quiet --reproducible -o -H newc > ../INITRD.IMG)
sed 's/ferrix.web ferrix.unisolated/ferrix.web ferrix.translated/g' "$W/volume/fx/build/x86_64/cached-test/package.sh" > "$out/package.sh"
(source "$out/package.sh" --linuxless-web)

