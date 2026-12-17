"""Preserve original data driver, authentication bytes and verified rollback ESP."""
from pathlib import Path
import runpy,sys,hashlib,os,tarfile,shutil,tempfile
if not __debug__:raise SystemExit('checks required')
entries=runpy.run_path('vault-install.py')['entries']
sha=hashlib.sha256
marker=sha(b'ferrix-direct-metrics-placeholder').digest()
rollback=Path(sys.argv[1])/'FERRIX/INITRD.IMG'
live=Path(sys.argv[2] if len(sys.argv)>2 else '/boot/efi')/'FERRIX/INITRD.IMG'
old=list(entries(rollback.read_bytes()))
assert [x[0] for x in old]==b'net web signer fg-lode native-app starling-counter starling-block-v1 starling-runtime starling-blk TRAILER!!!'.split()
assert sha(old[-2][2]).hexdigest()=='5f80e597edc52f6094a8a05224e76d05bff9070456fa247fca5c413db50d89e6'
web=old[1][2]
auth=bytes(web[2194184:2194216])
assert auth not in (bytes(32),marker)
assert sha(bytes(web[:2194184])+marker+bytes(web[2194216:])).hexdigest()=='601e4539f0048790c7ae7a9565b748f877a4fbc7965dd40127b6d3dead6682e9'
with tarfile.open('hsm-release.tgz') as t:
    assert t.getnames()==['web','signer','native-app']
    updates={i.name.encode():t.extractfile(i).read() for i in t if i.isfile()}
assert len(updates)==3 and all(b.startswith(b'\x7fELF') for b in updates.values())
assert updates[b'web'].count(marker)==1
updates[b'web']=updates[b'web'].replace(marker,auth)
def copy(src):
    with live.open('r+b') as dst:
        shutil.copyfileobj(src,dst)
        dst.truncate()
        dst.flush()
        os.fsync(dst.fileno())
with tempfile.TemporaryFile(dir='/run') as f:
    expected=[]
    for name,head,original in old:
        payload=updates.get(name,original)
        expected.append((name,sha(payload).digest()))
        f.write(head[:54]+('%08X'%len(payload)).encode()+head[62:])
        f.write(payload)
        f.write(bytes(-f.tell()%4))
    f.write(bytes(-f.tell()%512))
    assert f.tell()<live.stat().st_size+shutil.disk_usage(live.parent).free-1048576
    f.seek(0)
    def verify(data):
        assert [(name,sha(payload).digest()) for name,_,payload in entries(data)]==expected
    verify(f.read())
    f.seek(0)
    try:
        copy(f)
        verify(live.read_bytes())
    except BaseException:
        with rollback.open('rb') as previous:copy(previous)
        raise
print('Verified all active entries. Original rollback ESP unchanged.')
