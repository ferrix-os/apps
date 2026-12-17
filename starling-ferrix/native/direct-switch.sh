#!/bin/bash
set -eEuo pipefail
umask 077
cd /opt/ferrix-starling
dev=/dev/disk/by-id/scsi-360eb939f133549fc908595adb53bf5a3-part2
test "$(readlink -f "$dev")" = /dev/sdb2
test "$(readlink -f /dev/disk/by-partuuid/80224c57-8379-4267-ae4d-3905818ec476)" = /dev/sdb2
test "$(blockdev --getsize64 "$dev")" = 536870912
test "$(cat /sys/block/sdb/sdb2/start)" = 262144
efibootmgr -v |grep 'Boot0003.*FerrixDirect.*d0280c09-d4a2-4cdf-afae-1a35858a9e61'
test "$(efibootmgr|awk '/BootOrder:/{print $2}')" = 0005,0002,0000,0001,0004
test -z "$(efibootmgr|grep BootNext || :)"
systemctl is-active --quiet ferrix-starling
systemctl show ferrix-starling -p ExecStart --value|grep -Fq iso-launch.sh
test "$(ss -Htn state established '( sport = :64738 )'|wc -l)" = 0
restore(){
 trap - ERR
 efibootmgr -N || :
 systemctl start ferrix-starling
 systemctl start starling-edge ferrix-edge
 exit 1
}
trap restore ERR
systemctl stop starling-edge ferrix-edge
systemctl stop ferrix-starling
test "$(systemctl show ferrix-starling -p MainPID --value)" = 0
python3 -I - <<'PY'
import os,hashlib,struct,sqlite3,ssl
from pathlib import Path
assert __debug__
source=Path('/var/lib/ferrix-starling/iso-v1.raw')
assert source.stat().st_size==640<<20
identity=Path('direct-volume.id').read_bytes()
assert hashlib.sha256(identity).hexdigest()=='3ad6866b4f8a9516c49d87137ce834886fa8b3236df3cf0017ab1cf4790ae940'
with source.open('rb') as src,open(os.open('/dev/sdb2',os.O_RDWR|os.O_EXCL),'r+b',buffering=0) as dst:
    src.seek(128<<20)
    prefix=src.read(512)
    assert prefix==b'FERRIX-STAR-0001'+struct.pack('<II',262144,1048576)+bytes(488)
    src.seek((128<<20)+4096)
    headers=[src.read(512) for _ in range(96)]
    files={h[12:].split(b'\0')[0]:i for i,h in enumerate(headers) if h[:8]==b'FXSQL001'}
    assert b'fx-catalog.db-journal' not in files
    i=files[b'fx-catalog.db']
    src.seek((128<<20)+4096+512*(96+i*10920))
    n=int.from_bytes(headers[i][8:12],'little')
    assert 0<n<=10920*512
    data=src.read(n)
    import tempfile
    with tempfile.TemporaryDirectory(dir='/run') as temp:
        path=Path(temp)/'catalog'
        path.write_bytes(data)
        db=sqlite3.connect(path.as_uri()+'?mode=ro&immutable=1',uri=True)
        assert db.execute('pragma integrity_check').fetchall()==[('ok',)]
        pem=db.execute("select data from files where name='/starling-data/cert.pem'").fetchone()[0]
        assert hashlib.sha256(ssl.PEM_cert_to_DER_cert(pem.decode())).hexdigest()=='46f75ac6a63317d609d962b9556c28f7820a9053a0570f83a42ec1c909147395'
        db.close()
    assert dst.read(4096)==bytes(4096)
    dst.seek(0)
    src.seek(128<<20)
    def digest(f):
        h=hashlib.sha256()
        for _ in range(512):
            chunk=f.read(1<<20)
            assert len(chunk)==1<<20
            h.update(chunk)
        return h.digest()
    for _ in range(512):
        assert dst.write(src.read(1<<20))==1<<20
    os.fsync(dst.fileno())
    src.seek(128<<20)
    dst.seek(0)
    assert digest(src)==digest(dst)
    dst.seek(24)
    assert dst.write(identity)==32
    os.fsync(dst.fileno())
    dst.seek(0)
    assert dst.read(512)==prefix[:24]+identity+bytes(456)
    print('PASS disk hash, integrity, public pin, volume marker')
PY
sync
efibootmgr -n 0003|grep 'BootNext: 0003'
echo 'BootNext verified'
systemctl reboot
