#!/bin/bash
set -euo pipefail
umask 077
# Private compatibility test only. Use the isolated lab tree, never live data.
test "$W" = /dev/shm/fx-native-cohost-1215
cd "$W/iso-study/fx"
echo 'ebb2fb0acc762b1499e2efb02f1a13ac487911f5696d09edeb3d7a86a54cc7de  build/x86_64/iso-test/KERNEL.ELF' | sha256sum -c -
lab="$W/direct-check"
mkdir -p "$lab/esp/EFI/BOOT" "$lab/esp/FERRIX"
export FERRIX_ANCHORS=development-off FERRIX_BAD_FRAMES=choice FERRIX_SLOT_BUILD='profile=0 claimed=0 families='
cargo build --offline --locked --target x86_64-unknown-uefi -p ferrix-boot
cp target/x86_64-unknown-uefi/debug/ferrix-boot.efi "$lab/esp/EFI/BOOT/BOOTX64.EFI"
cp build/x86_64/iso-test/{KERNEL.ELF,INITRD.IMG} "$lab/esp/FERRIX/"
cd "$lab"
echo 'ferrix.web ferrix.translated' >esp/FERRIX/CMDLINE.TXT
cp /usr/share/OVMF/OVMF_VARS_4M.fd vars.fd
timeout 35 /usr/bin/qemu-system-x86_64 -machine pc -accel kvm -cpu host -smp 1 -m 1024 -no-reboot -display none -monitor none -serial file:boot.log \
 -drive if=pflash,format=raw,unit=0,readonly=on,file=/usr/share/OVMF/OVMF_CODE_4M.fd -drive if=pflash,format=raw,unit=1,file=vars.fd \
 -netdev user,id=e0,restrict=on,ipv6=off,net=10.0.0.0/24,host=10.0.0.1 -device virtio-net-pci,netdev=e0,addr=03.0 \
 -device virtio-scsi-pci,id=scsi,addr=04.0 -drive if=none,file=fat:ro:esp,format=raw,readonly=on,id=os -device scsi-hd,bus=scsi.0,drive=os,bootindex=1
# A passing test reproduces the deployment blocker. It does not certify readiness.
grep -F 'Scsi(0x0,0x0)' boot.log | grep 'starting Boot'
grep -F 'cmdline  ferrix.web ferrix.translated' boot.log
grep -F 'pci      no ECAM host described' boot.log
grep -F '0 VT-d units and 0 SMMUv3s translating' boot.log
grep -F 'FERRIX-BOOT-UNCHECKED stages 1-12' boot.log |grep -F 'linux_abi=off'
grep -F 'FERRIX-POWER-OFF' boot.log
if grep -Eq 'FERRGATE-READY|STARLING-LOGIN|DMA disk translated|DMA net translated' boot.log;then
    echo 'Unexpected appliance activation' >&2
    exit 1
fi
echo 'Reproduced UEFI kernel boot without service admission'
