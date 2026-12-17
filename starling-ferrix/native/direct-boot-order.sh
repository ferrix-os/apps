#!/bin/bash
# Frankfurt ferrix-demo only. Never change the existing recovery entry.
set -euo pipefail
export LC_ALL=C
test "$(id -u)" = 0
test "$(uname -m)" = x86_64
dev=/dev/disk/by-id/scsi-360eb939f133549fc908595adb53bf5a3-part1
test -b "$dev"
test "$(readlink -f "$dev")" = "$(readlink -f /dev/disk/by-partuuid/d0280c09-d4a2-4cdf-afae-1a35858a9e61)"
test "$(readlink -f "$dev")" = "$(readlink -f /dev/disk/by-path/pci-0000:00:04.0-scsi-0:0:1:1-part1)"
test "$(blockdev --getsize64 "$dev")" = 133169152
state=$(efibootmgr -v)
grep -q '^Boot0003\* FerrixDirect.*d0280c09-d4a2-4cdf-afae-1a35858a9e61.*Ferrix.efi' <<<"$state"
grep -q '^Boot0005\* Oracle Linux' <<<"$state"
grep -q '^BootCurrent: 0005' <<<"$state"
if grep -q '^BootNext:' <<<"$state"; then exit 1; fi
original=0005,0002,0000,0001,0004
native=0003,$original
current=$(awk '/^BootOrder:/{print $2}' <<<"$state")
case "$current" in "$original"|"$native") ;; *) exit 2 ;; esac
case "${1:-}" in
    inspect) printf 'Verified EFI entries, BootOrder=%s\n' "$current"; exit 0 ;;
    recovery) target=$original ;;
    native)
        target=$native
        test "$(systemctl show ferrix-starling -p MainPID --value)" = 0
        for svc in starling-edge ferrix-starling; do
            test "$(systemctl is-enabled "$svc" || true)" = disabled
        done
        test -z "$(lsblk -nr -o MOUNTPOINT "$dev"|tr -d '[:space:]')"
        mp=$(mktemp -d /run/fx-verify.XXXXXXXX)
        mount -t vfat -o ro,umask=077,nodev,noexec,nosuid "$dev" "$mp"
        trap 'umount "$mp"; rmdir "$mp"' EXIT
        (cd "$mp" && sha256sum --status -c /opt/ferrix-starling/verified-boot.sha256)
        umount "$mp"
        rmdir "$mp"
        trap - EXIT
        ;;
    *) exit 2 ;;
esac
if [[ "$current" != "$target" ]]; then
    efibootmgr -o "$target"
    if [[ "$(efibootmgr|awk '/^BootOrder:/{print $2}')" != "$target" ]]; then
        efibootmgr -o "$current"
        exit 3
    fi
fi
efibootmgr | head -10
