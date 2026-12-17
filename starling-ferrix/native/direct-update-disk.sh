#!/bin/bash
# Only replace the last newc member on the verified direct-boot ESP.
set -euo pipefail
umask 077
test "$(id -u)" = 0
dev=/dev/disk/by-id/scsi-360eb939f133549fc908595adb53bf5a3-part1
test "$(readlink -f "$dev")" = "$(readlink -f /dev/disk/by-partuuid/d0280c09-d4a2-4cdf-afae-1a35858a9e61)"
test "$(readlink -f "$dev")" = "$(readlink -f /dev/disk/by-path/pci-0000:00:04.0-scsi-0:0:1:1-part1)"
test "$(blockdev --getsize64 "$dev")" = 133169152
test -z "$(lsblk -nr -o MOUNTPOINT "$dev"|tr -d '[:space:]')"
efibootmgr -v |grep 'Boot0003.*FerrixDirect.*d0280c09-d4a2-4cdf-afae-1a35858a9e61'
test "$(efibootmgr|awk '/BootOrder:/{print $2}')" = 0005,0002,0000,0001,0004
test -z "$(efibootmgr|grep BootNext || :)"
test "$(systemctl show ferrix-starling -p MainPID --value)" = 0
mp=$(mktemp -d /run/fx-esp.XXXXXXXX)
mount -t vfat -o umask=077,nodev,noexec,nosuid "$dev" "$mp"
trap 'umount "$mp"; rmdir "$mp"' EXIT
python3 -I - "$mp" "$1" "$2" <<'PY'
from pathlib import Path
import hashlib,sys,os
assert __debug__
p=Path(sys.argv[1])/'FERRIX/INITRD.IMG'
backup=p.with_suffix('.OLD')
tmp=p.with_suffix('.NEW')
assert not backup.exists() and not tmp.exists()
driver=Path(sys.argv[2]).read_bytes()
assert driver.startswith(b'\x7fELF') and 32768<len(driver)<131072
assert hashlib.sha256(driver).hexdigest()==sys.argv[3]
assert driver.count(Path('/opt/ferrix-starling/direct-volume.id').read_bytes())==1
with p.open('rb') as f,tmp.open('xb') as out:
    orig=hashlib.sha256()
    new=hashlib.sha256()
    def put(data):
        new.update(data)
        assert out.write(data)==len(data)
    while f.tell()<50804284:
        start=f.tell()
        chunk=f.read(min(1048576,50804284-start))
        assert chunk
        put(chunk)
        if start<=1696120<start+len(chunk):
            i=1696120-start
            marker=hashlib.sha256(b'ferrix-direct-metrics-placeholder').digest()
            assert chunk[i:i+32]!=marker
            chunk=chunk[:i]+marker+chunk[i+32:]
        orig.update(chunk)
    tail=f.read()
    orig.update(tail)
    assert orig.hexdigest()=='ffc33b7ffe8e18588be599b140d2b7441f3396e2f83e18eccff2c01fe9507d53'
    assert tail[110:123]==b'starling-blk\0' and tail[:6]==b'070701'
    assert int(tail[54:62],16)==41536
    trailer=tail[124+41536:124+41536+124]
    assert trailer[110:121]==b'TRAILER!!!\0'
    put(tail[:54]+('%08X'%len(driver)).encode()+tail[62:124])
    put(driver)
    put(bytes(-out.tell()%4))
    put(trailer)
    put(bytes(-out.tell()%512))
    out.flush()
    os.fsync(out.fileno())
def verify(file):
    h=hashlib.sha256()
    with file.open('rb') as f:
        for b in iter(lambda:f.read(1048576),b''): h.update(b)
    assert h.digest()==new.digest()
verify(tmp)
p.rename(backup)
try:
    tmp.rename(p)
    verify(p)
except BaseException:
    backup.replace(p)
    raise
print('Verified original and updated initrd. Previous file retained on ESP.')
PY
sync -f "$mp"
