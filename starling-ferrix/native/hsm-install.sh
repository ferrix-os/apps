#!/bin/bash
set -euo pipefail
umask 077
ulimit -c 0
test "$(id -u)" = 0
test "$(findmnt -no UUID /boot/efi)" = 349D-B205
test "$(readlink -f "$(findmnt -no SOURCE /boot/efi)")" = "$(readlink -f /dev/disk/by-partuuid/31299ab3-a07a-4f4e-a32f-98864683d426)"
test "$(systemctl show ferrix-starling -p MainPID --value)" = 0
for unit in ferrix-starling starling-edge;do test "$(systemctl is-enabled "$unit" || true)" = disabled;done
dev=/dev/disk/by-partuuid/d0280c09-d4a2-4cdf-afae-1a35858a9e61
test "$(readlink -f "$dev")" = "$(readlink -f /dev/disk/by-id/scsi-360eb939f133549fc908595adb53bf5a3-part1)"
mp=$(mktemp -d /run/fx-rollback.XXXXXXXX)
trap 'umount "$mp"; rmdir "$mp"' EXIT
mount -t vfat -o ro,umask=077,nodev,noexec,nosuid "$dev" "$mp"
manifest=/opt/ferrix-starling/verified-boot.sha256
(cd "$mp" && sha256sum -c "$manifest")
cd /boot/efi
cmp EFI/BOOT/BOOTX64.EFI EFI/Ferrix/Ferrix.efi
if [[ $1 == restore ]];then
    cp "$mp/FERRIX/INITRD.IMG" FERRIX/INITRD.IMG
    sync -f .
    sha256sum -c "$manifest"
    exit
fi
test "$1" = install
sha256sum -c "$manifest"
cd /home/opc/fx-stage-v2
python3 -I hsm-install.py "$mp"
cd /boot/efi
sha256sum EFI/Ferrix/Ferrix.efi FERRIX/KERNEL.ELF FERRIX/CMDLINE.TXT FERRIX/INITRD.IMG > /opt/ferrix-starling/hsm-boot.sha256
sync
sha256sum -c /opt/ferrix-starling/hsm-boot.sha256
efibootmgr
