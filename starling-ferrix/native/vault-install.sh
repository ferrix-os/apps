#!/bin/bash
set -euo pipefail
umask 077
ulimit -c 0
bash direct-boot-order.sh inspect
test "$(systemctl show ferrix-starling -p MainPID --value)" = 0
dev=/dev/disk/by-id/scsi-360eb939f133549fc908595adb53bf5a3-part1
test -z "$(lsblk -nr -o MOUNTPOINT "$dev"|tr -d '[:space:]')"
mp=$(mktemp -d /run/fx-esp.XXXXXXXX)
mount -t vfat -o umask=077,nodev,noexec,nosuid "$dev" "$mp"
trap 'umount "$mp"; rmdir "$mp"' EXIT
(
cd "$mp"
sha256sum -c - <<'HASH'
ed2918988979674fa35a7d1d270fba0f700bfd0d903d7edfc3d1fba3ae739799  EFI/Ferrix/Ferrix.efi
d2ca97b2c44cdca5dacf2c0b77d0605d5d84ca24ba6e99d51952884fad911b73  FERRIX/KERNEL.ELF
dd05b97e07abbbae4c424df2417ccb057083c1432476245849edcf0c48860133  FERRIX/CMDLINE.TXT
HASH
)
python3 -I vault-install.py "$mp"
sync -f "$mp"
mount -o remount,ro "$mp"
cd "$mp"
manifest=/opt/ferrix-starling/verified-boot.sha256
sha256sum EFI/Ferrix/Ferrix.efi FERRIX/KERNEL.ELF FERRIX/CMDLINE.TXT FERRIX/INITRD.IMG > "$manifest.new"
sha256sum -c "$manifest.new"
mv "$manifest.new" "$manifest"
cd /
