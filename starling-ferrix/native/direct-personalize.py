"""Install the boot authentication secret over pinned SSH on the new ESP only."""
from pathlib import Path
import runpy,subprocess
globals().update({k:v for k,v in runpy.run_path(str(Path(__file__).with_name('direct-cert.py'))).items() if not k.startswith('__')})
metrics=secret('metrics',lambda:secrets.token_bytes(32))
assert len(metrics)==32
remote="""set -eu
test "$(readlink -f /dev/disk/by-id/scsi-360eb939f133549fc908595adb53bf5a3-part1)" = /dev/sdb1
test "$(cat /sys/block/sdb/sdb1/start)" = 2048
sudo mkdir -m700 /mnt/ferrix-direct
sudo mount -t vfat -o umask=077,nodev,noexec,nosuid /dev/sdb1 /mnt/ferrix-direct
trap 'sudo umount /mnt/ferrix-direct' EXIT
sudo python3 -I -c '
import os,hashlib,sys
k=sys.stdin.buffer.read(33)
assert len(k)==32
marker=hashlib.sha256(b"ferrix-direct-metrics-placeholder").digest()
with open("/mnt/ferrix-direct/FERRIX/INITRD.IMG","r+b",buffering=0) as f:
    data=f.read()
    assert hashlib.sha256(data).hexdigest()=="ffc33b7ffe8e18588be599b140d2b7441f3396e2f83e18eccff2c01fe9507d53"
    assert data.count(marker)==1
    pos=data.index(marker)
    f.seek(pos)
    assert f.write(k)==32
    os.fsync(f.fileno())
    f.seek(pos)
    assert f.read(32)==k
    print("Verified boot authentication slot")
'
"""
subprocess.run(['ssh.exe','-o','BatchMode=yes','-o','IdentitiesOnly=yes','-o','StrictHostKeyChecking=yes','-o','UserKnownHostsFile='+str(home/'ferrix-oci-known-hosts'),'-i',str(home/'ferrix-oci'),'opc@92.6.24.78',remote],input=metrics,check=True)
