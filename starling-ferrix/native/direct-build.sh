#!/bin/bash
set -euo pipefail
umask 077
cd "$W"
export L="$W/direct-study" FX="$W/direct-study/fx" TMPDIR="$W/direct-study/tmp" FERRIX_STARLING_DISK=lab-06 FERRIX_STARLING_STORE=1
mkdir -p "$FX" "$L/deploy/rooms" "$L/deploy/ferrix/private" "$TMPDIR"
if [[ ! -f "$FX/Cargo.toml" ]];then
    cp -a "$W/server-volume/fx"/{Cargo.toml,Cargo.lock,src,tools,.cargo} "$FX/"
    cp "$W/server-volume/deploy/rooms/kernel.sh" "$L/deploy/rooms/"
fi
python3 split-kernel.py
python3 service-metrics.py
sed s/cache-study/direct-study/g install-cache.py > "$L/stage.py"
python3 "$L/stage.py"
export FERRIX_DIRECT=oracle-demo
if ! test -f "$L/volume.id";then openssl rand 32 >"$L/volume.id";fi
python3 direct-install.py
bash "$L/deploy/rooms/kernel.sh"
cd "$FX"
src=src/boot/common/bios
out=build/x86_64/direct-test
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
for bin in signer web;do objcopy --strip-all "$W/direct-web/target/x86_64-unknown-none/debug/$bin" "$out/native/$bin";done
objcopy --strip-all "$W/direct-web/target/x86_64-unknown-none/debug/native-app" "$out/native/starling-counter"
(cd "$out/native" && printf '%s\n' net web signer fg-lode native-app starling-counter starling-block-v1 starling-runtime starling-blk | cpio --quiet --reproducible -o -H newc > ../INITRD.IMG)
export FERRIX_ANCHORS=development-off FERRIX_BAD_FRAMES=choice FERRIX_SLOT_BUILD='profile=0 claimed=0 families='
cargo build --offline --locked --target x86_64-unknown-uefi -p ferrix-boot
lab="$L"
mkdir -p "$lab/esp/EFI/BOOT" "$lab/esp/FERRIX"
cp target/x86_64-unknown-uefi/debug/ferrix-boot.efi "$lab/esp/EFI/BOOT/BOOTX64.EFI"
cp build/x86_64/direct-test/{KERNEL.ELF,INITRD.IMG} "$lab/esp/FERRIX/"
cd "$lab"
echo 'ferrix.web ferrix.oracle ferrix.unisolated' >esp/FERRIX/CMDLINE.TXT
cp /usr/share/OVMF/OVMF_VARS_4M.fd vars.fd

