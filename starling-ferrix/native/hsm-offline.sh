#!/bin/bash
# Original ESP attached as a separate drive during single-instance maintenance.
set -euo pipefail
umask 077
ulimit -c 0
test "$(id -u)" = 0
cd /home/opc/fx-stage-v2
dev=/dev/disk/by-id/scsi-360eb939f133549fc908595adb53bf5a3-part1
test "$(blkid -s PARTUUID -o value "$dev")" = d0280c09-d4a2-4cdf-afae-1a35858a9e61
target=$(readlink -f "$2")
test -b "$target"
test "$(lsblk -no TYPE "$target")" = part
test "$(blkid -s UUID -o value "$target")" = 349D-B205
test "$(blkid -s PARTUUID -o value "$target")" = 31299ab3-a07a-4f4e-a32f-98864683d426
test "$(lsblk -no PKNAME "$target")" != "$(lsblk -no PKNAME "$(findmnt -no SOURCE /boot/efi)")"
test -z "$(lsblk -no MOUNTPOINT "$target" |tr -d '[:space:]')"
dir=$(mktemp -d /run/fx-hsm.XXXXXXXX)
mkdir "$dir/old" "$dir/dest"
trap 'cd /; for p in "$dir/dest" "$dir/old";do if mountpoint -q "$p";then umount "$p";fi;rmdir "$p";done;rmdir "$dir"' EXIT
mount -t vfat -o ro,umask=077,nodev,noexec,nosuid "$dev" "$dir/old"
mount -t vfat -o ro,umask=077,nodev,noexec,nosuid "$target" "$dir/dest"
(cd "$dir/old" && sha256sum -c - <<'HASH'
ed2918988979674fa35a7d1d270fba0f700bfd0d903d7edfc3d1fba3ae739799  EFI/Ferrix/Ferrix.efi
d2ca97b2c44cdca5dacf2c0b77d0605d5d84ca24ba6e99d51952884fad911b73  FERRIX/KERNEL.ELF
dd05b97e07abbbae4c424df2417ccb057083c1432476245849edcf0c48860133  FERRIX/CMDLINE.TXT
HASH
)
cmp "$dir/old/EFI/Ferrix/Ferrix.efi" "$dir/dest/EFI/BOOT/BOOTX64.EFI"
for f in EFI/Ferrix/Ferrix.efi FERRIX/CMDLINE.TXT FERRIX/KERNEL.ELF;do cmp "$dir/old/$f" "$dir/dest/$f";done
if [[ "$1" == restore ]];then
    mount -o remount,rw "$dir/dest"
    cp "$dir/old/FERRIX/INITRD.IMG" "$dir/dest/FERRIX/INITRD.IMG"
    sync -f "$dir/dest"
fi
cmp "$dir/old/FERRIX/INITRD.IMG" "$dir/dest/FERRIX/INITRD.IMG"
if [[ "$1" == install ]];then
    mount -o remount,rw "$dir/dest"
    python3 -I hsm-install.py "$dir/old" "$dir/dest"
    sync -f "$dir/dest"
    mount -o remount,ro "$dir/dest"
fi
sha256sum "$dir/dest/FERRIX/INITRD.IMG"
