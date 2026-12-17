import os
os.environ['FX_SINGLE_NIC']='1'
from pathlib import Path
src=Path('server-combined.py').read_text().replace('volume/fx/build/x86_64/combined-test','iso-study/fx/build/x86_64/iso-test')
src=src.replace('pc-i440fx-6.1 -accel','q35,nvdimm=on,kernel-irqchip=split -accel')
for kind in ['net','blk']:
    dev='virtio-'+kind+'-pci,'
    flags='disable-legacy=on,iommu_platform=on,'
    flags+='vectors=0,'
    src=src.replace(dev,dev+flags)
src=src.replace('boots=int(','''path=Path(scratch.name)/'pages'
path.write_bytes((image.parent/'native/native-app').read_bytes())
with path.open('ab') as f:f.truncate(64<<20)
args[args.index('512')]='512M,slots=1,maxmem=576M'
args.extend(['-object',f'memory-backend-file,id=pmem,mem-path={path},size=64M,share=on,readonly=on,rom=on','-device','nvdimm,id=image,memdev=pmem,unarmed=on,addr=0x100000000'])
args.extend(['-device','intel-iommu,intremap=off,caching-mode=on,aw-bits=48'])
boots=int(''')
exec(compile(src,'server-combined.py','exec'))
s=log.read_text(errors='replace')
for marker in ['0 of them untranslated, 0 bypassing, 0 unresolved','DMA net translated','DMA disk translated domain=', ' distinct','DEMAND detached=11724','DEMAND reads=', 'STARLING-LOGIN','lode-stats received=']:
    assert marker in s,marker
for marker in ['channel retired','DEMAND refused','restart cooldown','app stopped','disk     stopped']:
    assert marker not in s,marker
