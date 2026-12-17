import os
case=os.environ['DENY']
src= open('iso-test.py').read().split('exec(compile')[0]
exec(src)
src=src.split('boots=int(')[0]
if case=='iommu':src=src.split("args.extend(['-device','intel-iommu")[0]
elif case=='armed':src=src.replace('unarmed=on','unarmed=off').replace('readonly=on,rom=on','readonly=off,rom=off')
elif case=='corrupt':src=src.replace("path.write_bytes((image.parent/'native/native-app').read_bytes())","path.write_bytes(bytes(64<<20))")
else:src=src.replace('virtio-'+case+'-pci,disable-legacy=on,iommu_platform=on','virtio-'+case+'-pci,disable-legacy=on,iommu_platform=off')
exec(src)
p=sp.Popen(args,stdin=sp.DEVNULL)
try:
    time.sleep(8)
    s=log.read_text(errors='replace')
    target={'net':'driver Some(5)','blk':'disk     stopped Some(105)','iommu':'FERRIX-POWER-OFF','armed':'FERRIX-POWER-OFF','corrupt':'DEMAND refused'}[case]
    assert target in s and 'STARLING-LOGIN' not in s,case
    print('PASS denial',case,target)
    (work/('deny-'+case+'.log')).write_text(s)
finally:
    p.terminate()
    p.wait()
