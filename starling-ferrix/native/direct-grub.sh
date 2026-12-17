#!/bin/bash
# Keep the distribution's saved Linux entry and one-time recovery selection.
set -euo pipefail
umask 077
test "$(id -u)" = 0
test "$(findmnt -no UUID /boot)" = 6e1cdd7b-46bd-4bc5-81d1-d73be57b0041
dev=/dev/disk/by-partuuid/d0280c09-d4a2-4cdf-afae-1a35858a9e61
test "$(readlink -f "$dev")" = "$(readlink -f /dev/disk/by-id/scsi-360eb939f133549fc908595adb53bf5a3-part1)"
test "$(blkid -s UUID -o value "$dev")" = F0E5-70A5
test "$(blkid -t UUID=F0E5-70A5 -o device |wc -l)" = 1
test "$(systemctl show ferrix-starling -p MainPID --value)" = 0
for unit in ferrix-starling starling-edge; do
    test "$(systemctl is-enabled "$unit" || true)" = disabled
done
mp=$(mktemp -d /run/fx-verify.XXXXXXXX)
trap 'mountpoint -q "$mp" && umount "$mp"; rmdir "$mp"' EXIT
mount -t vfat -o ro,umask=077,nodev,noexec,nosuid "$dev" "$mp"
(cd "$mp" && sha256sum -c /opt/ferrix-starling/verified-boot.sha256)
umount "$mp"
cd /boot/grub2
test ! -e custom.cfg
test ! -L custom.cfg
grep -Fq 'source ${config_directory}/custom.cfg' grub.cfg
saved=$(grub2-editenv list | sed -n 's/^saved_entry=//p')
test -n "$saved"
test -f "/boot/loader/entries/$saved.conf"
if grub2-editenv list | grep -Eq '^(next_entry|prev_saved_entry)=.'; then exit 2; fi
tmp=$(mktemp /boot/grub2/ferrix.XXXXXXXX)
cat > "$tmp" <<'CFG'
# Ferrix direct boot. Keep the saved Oracle Linux entry as fallback.
if [ "$grub_platform" = "efi" ]; then
    insmod fat
    insmod chain
    if search --no-floppy --fs-uuid --set=fxesp F0E5-70A5; then
        if [ -f ($fxesp)/EFI/Ferrix/Ferrix.efi ]; then
            export fxesp
            menuentry 'Ferrix direct' --id ferrix-direct {
                chainloader ($fxesp)/EFI/Ferrix/Ferrix.efi
            }
            if [ -z "$boot_once" ]; then
                set fallback="$saved_entry"
                set default=ferrix-direct
                set timeout_style=menu
                set timeout=5
            fi
        fi
    fi
fi
CFG
grub2-script-check "$tmp"
mv -n "$tmp" custom.cfg
test ! -e "$tmp"
restorecon custom.cfg
grub2-script-check custom.cfg
sync -f custom.cfg
sha256sum custom.cfg
echo "Recovery entry retained: $saved"
