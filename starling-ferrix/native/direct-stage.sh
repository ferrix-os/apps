#!/bin/bash
# New blank Oracle volume only. Leave sda, its ESP and BootOrder alone.
set -euo pipefail
umask 077
cd /home/opc/fx-stage-v2
dev=/dev/disk/by-id/scsi-360eb939f133549fc908595adb53bf5a3
test "$(readlink -f "$dev")" = /dev/sdb
test "$(readlink -f /dev/disk/by-path/pci-0000:00:04.0-scsi-0:0:1:1)" = /dev/sdb
test "$(blockdev --getsize64 "$dev")" = 53687091200
test "$(blockdev --getss "$dev")" = 512
test -z "$(lsblk -nr -o MOUNTPOINT "$dev"|tr -d '[:space:]')"
test "$(lsblk -nr -o NAME "$dev")" = sdb
test -z "$(wipefs --no-act --noheadings "$dev")"
test -z "$(ls /sys/block/sdb/holders)"
test "$(efibootmgr|awk '/BootOrder:/{print $2}')" = 0005,0002,0000,0001,0004
if efibootmgr|grep -Eq 'BootNext:|Ferrix';then exit 1;fi
echo '2a32f0a44496c618f447f4344a49951e4a053d6807a57f2ad4c8fb59d146efca  direct-release.tgz' |sha256sum -c -
tmp=$(mktemp -d /var/tmp/ferrix-uefi.XXXXXXXX)
tar --no-same-owner -xzf direct-release.tgz -C "$tmp"
cd "$tmp"
sha256sum -c SHA256SUMS
test "$(stat -c%s volume.id)" = 32
python3 -I - <<'PY'
import os
with open('/dev/sdb','rb',buffering=0) as f:
    for at in (0,128<<20,(50<<30)-(1<<20)):
        f.seek(at)
        assert f.read(1<<20)==bytes(1<<20)
PY
sgdisk -o -n 1:2048:262143 -t 1:ef00 -c 1:FerrixEFI -n 2:262144:1310719 -t 2:8300 -c 2:FerrixData "$dev"
udevadm settle
sgdisk -v "$dev"
test "$(cat /sys/block/sdb/sdb1/start)" = 2048
test "$(cat /sys/block/sdb/sdb2/start)" = 262144
test "$(cat /sys/block/sdb/sdb2/size)" = 1048576
mkfs.fat -F 32 -n FERRIXEFI /dev/sdb1
mkdir mnt
mount -t vfat -o umask=077,nodev,noexec,nosuid /dev/sdb1 mnt
trap 'umount "$tmp/mnt"' EXIT
cp -r esp/. mnt/
sync -f mnt
(cd mnt;sed -n 's@  esp/@  @p' ../SHA256SUMS |sha256sum -c -)
umount mnt
trap - EXIT
install -m600 volume.id /opt/ferrix-starling/direct-volume.id
efibootmgr --create-only -d "$dev" -p 1 -L FerrixDirect -l '\EFI\Ferrix\Ferrix.efi'
test "$(efibootmgr|awk '/BootOrder:/{print $2}')" = 0005,0002,0000,0001,0004
efibootmgr|grep -E 'Ferrix|BootOrder|BootCurrent'
