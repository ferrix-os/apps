"""Run a negative boot on a private scratch image and verify the data remains unchanged."""
import os
case=os.environ['DENY']
exec(open('direct-test.py').read().split('exec(compile')[0])
src=src.split('boots=int(')[0]
if case=='identity':src=src.replace("(lab/'volume.id').read_bytes()", "bytes(32)")
if case=='capacity':src=src.replace("53687091200","50000000000")
if case=='target':src=src.replace("scsi-id=1,lun=1","scsi-id=1,lun=2")
if case=='readonly':src=src.replace('format=raw,id=data','format=raw,readonly=on,id=data')
if case=='writeback':src=src.replace('format=raw,id=data','format=raw,cache=writeback,id=data')
exec(src)
import hashlib
def signature():
    h=hashlib.sha256()
    with disk.open('rb') as f:
        f.seek(first*512)
        for _ in range(512):h.update(f.read(1<<20))
    return h.digest()
prior=signature()
p=sp.Popen(args,stdin=sp.DEVNULL)
try:
    for _ in range(160):
        s=log.read_text(errors='replace')
        if 'disk     stopped' in s or p.poll()!=None:break
        time.sleep(.1)
    assert 'STARLING-LOGIN' not in s
    found=re.search(r'disk +stopped Some\((\d+)\)',s)
    assert found and int(found[1]) in {'identity':[84],'capacity':[83],'target':[79,81],'readonly':[81,79],'writeback':[86]}[case],case
    assert prior==signature()
    print('PASS',case,found[1],'data unchanged')
finally:
    p.terminate()
    p.wait()
