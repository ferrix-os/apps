#!/bin/bash
# Mirror only the four verified active boot files. Preserve recovery and both data partitions.
set -euo pipefail
umask 077
ulimit -c 0
test "$(id -u)" = 0
test "$(findmnt -no UUID /boot)" = 6e1cdd7b-46bd-4bc5-81d1-d73be57b0041
dst=/boot/efi
test "$(findmnt -no UUID "$dst")" = 349D-B205
test "$(readlink -f "$(findmnt -no SOURCE "$dst")")" = "$(readlink -f /dev/disk/by-partuuid/31299ab3-a07a-4f4e-a32f-98864683d426)"
test ! -e "$dst/EFI/Ferrix"
test ! -e "$dst/FERRIX"
test "$(df -B1 --output=avail "$dst"|tail -1)" -gt 64000000
test "$(systemctl show ferrix-starling -p MainPID --value)" = 0
for unit in ferrix-starling starling-edge; do
    test "$(systemctl is-enabled "$unit" || true)" = disabled
done
cfg=/boot/grub2/custom.cfg
echo "60e0fa148333d2dd8d76d60d6b9ad75acc2480f0d41751352b3e78acf39bdc4c  $cfg"|sha256sum -c -
test ! -e "$cfg.off"
test ! -e "$dst/RECOVERY"
test -f "$dst/EFI/BOOT/BOOTX64.EFI"
test -f "$dst/EFI/redhat/shimx64.efi"
test "$(efibootmgr|awk '/^BootOrder:/{print $2}')" = 0005,0002,0000,0001,0004
if efibootmgr | grep -q '^BootNext:'; then exit 2; fi
dev=/dev/disk/by-partuuid/d0280c09-d4a2-4cdf-afae-1a35858a9e61
test "$(readlink -f "$dev")" = "$(readlink -f /dev/disk/by-id/scsi-360eb939f133549fc908595adb53bf5a3-part1)"
mp=$(mktemp -d /run/fx-source.XXXXXXXX)
trap 'mountpoint -q "$mp" && umount "$mp"; rmdir "$mp"' EXIT
mount -t vfat -o ro,umask=077,nodev,noexec,nosuid "$dev" "$mp"
manifest=/opt/ferrix-starling/verified-boot.sha256
(cd "$mp" && sha256sum -c "$manifest")
mkdir "$dst/EFI/Ferrix" "$dst/FERRIX"
for f in EFI/Ferrix/Ferrix.efi FERRIX/KERNEL.ELF FERRIX/CMDLINE.TXT FERRIX/INITRD.IMG; do
    cp --no-clobber "$mp/$f" "$dst/$f"
    cmp "$mp/$f" "$dst/$f"
done
sync -f "$dst"
(cd "$dst" && sha256sum -c "$manifest")
umount "$mp"
mv "$cfg" "$cfg.off"
sync -f "$cfg.off"
cd "$dst"
mkdir RECOVERY
cp EFI/BOOT/BOOTX64.EFI RECOVERY/BOOTX64.EFI
cmp EFI/BOOT/BOOTX64.EFI RECOVERY/BOOTX64.EFI
cp EFI/Ferrix/Ferrix.efi EFI/BOOT/FERRIX.NEW
cmp EFI/Ferrix/Ferrix.efi EFI/BOOT/FERRIX.NEW
sync -f .
mv -f EFI/BOOT/FERRIX.NEW EFI/BOOT/BOOTX64.EFI
cmp EFI/Ferrix/Ferrix.efi EFI/BOOT/BOOTX64.EFI
mv EFI/BOOT/fbx64.efi RECOVERY/
mv EFI/redhat RECOVERY/
sync -f .
sha256sum EFI/BOOT/BOOTX64.EFI
sha256sum -c "$manifest"
# Boot0002 is the firmware's persistent primary SCSI disk entry.
efibootmgr -o 0002,0000,0001,0004
efibootmgr -v |grep -E '^Boot(Order|0002)'
test "$(efibootmgr|awk '/^BootOrder:/{print $2}')" = 0002,0000,0001,0004
