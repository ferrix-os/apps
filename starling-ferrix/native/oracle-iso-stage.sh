#!/bin/bash
set -euo pipefail
umask 077
cd ~/fx-stage-v2
bin=/opt/ferrix-starling
dest=/var/lib/ferrix-starling/iso-v1.raw
sudo test ! -e "$dest"
sudo test ! -e "$bin/iso-pages-v1.raw"
echo '00758d7ea3b7c44482d1a6ae0445cf3bdaf1e6f91c3b1f6c26993c069b1dd03a  oracle-iso-v1.qcow2'|sha256sum -c -
qemu-img check -f qcow2 oracle-iso-v1.qcow2
qemu-img convert -f qcow2 -O raw oracle-iso-v1.qcow2 boot-iso-v1.raw
echo '052269aad574e26804d98da7dc1e55d589a6c0e85931b141fb5d2209e2f941d0  boot-iso-v1.raw' | sha256sum -c -
python3 -I - <<'PY'
from pathlib import Path
import hashlib,shutil
with open('boot-iso-v1.raw','rb') as src, open('iso-store-v1.raw','xb') as out:
    src.seek(19340492)
    h=hashlib.sha256()
    left=48088528
    while left:
        b=src.read(min(left,1048576))
        assert b
        h.update(b)
        out.write(b)
        left-=len(b)
    assert h.hexdigest()=='6e7c62f4df9af2676b7703990e369cf96195366e7e4b64f2c4e30849247b7124'
    out.truncate(67108864)
PY
sudo install -m440 -o root -g ferrixdemo iso-store-v1.raw "$bin/iso-pages-v1.raw"
echo "cee109536a699f33e4ad6a043d4a2448b68ecdce373619c86217008cd275ac17  $bin/iso-pages-v1.raw"|sudo sha256sum -c -
sudo install -m600 -o ferrixdemo -g ferrixdemo boot-iso-v1.raw "$dest"
sudo sed 's@/cache-v2.raw@/iso-v1.raw@;s/-machine pc,/-machine q35,nvdimm=on,/;s/-m 512 /-m 512M,slots=1,maxmem=576M /;s/-device virtio-\(blk\|net\)-pci,/-device virtio-\1-pci,disable-legacy=on,iommu_platform=on,vectors=0,/g;s@ -netdev @ -object memory-backend-file,id=pmem,mem-path=/opt/ferrix-starling/iso-pages-v1.raw,size=64M,share=on,readonly=on,rom=on -device nvdimm,id=image,memdev=pmem,unarmed=on,addr=0x100000000 -device intel-iommu,intremap=off,caching-mode=on,aw-bits=48 -netdev @' "$bin/cache2-launch.sh" | sudo install -m640 -o root -g ferrixdemo /dev/stdin "$bin/iso-launch.sh"
sudo grep -qF "$dest" "$bin/iso-launch.sh"
sudo grep -qF 'intel-iommu' "$bin/iso-launch.sh"
sudo restorecon "$dest" "$bin/iso-launch.sh" "$bin/iso-pages-v1.raw"
sudo -u ferrixdemo bash -n "$bin/iso-launch.sh"
sudo cat "$bin/iso-launch.sh"
printf 'info mtree\nquit\n'|sudo timeout 8 /usr/libexec/qemu-kvm -S -machine q35,nvdimm=on,kernel-irqchip=split -accel kvm -cpu host -smp 1 -m 32M,slots=1,maxmem=96M -display none -nic none -monitor stdio -object memory-backend-file,id=pmem,mem-path=/opt/ferrix-starling/iso-pages-v1.raw,size=64M,share=on,readonly=on,rom=on -device nvdimm,id=image,memdev=pmem,unarmed=on,addr=0x100000000 -device intel-iommu,intremap=off,caching-mode=on,aw-bits=48|grep -E '103ffffff.*nv-rom'

