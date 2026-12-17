"""Replace only web and signer in the verified Frankfurt newc image."""
import gzip, hashlib, os, shutil, sys
from pathlib import Path
if not __debug__:
    raise SystemExit("checks required")
sha = hashlib.sha256
marker = sha(b'ferrix-direct-metrics-placeholder').digest()
slot = hashlib.shake_256(b'ferrix-envelope-v1-placeholder').digest(76)

def entries(data):
    pos = 0
    while True:
        assert data[pos:pos+6]==b'070701'
        size = int(data[pos+54:pos+62],16)
        n = int(data[pos+94:pos+102],16)
        name = data[pos+110:pos+109+n]
        start = (pos+110+n+3)&~3
        yield name, data[pos:start], memoryview(data)[start:start+size]
        pos = (start+size+3)&~3
        if name==b'TRAILER!!!':
            assert not any(data[pos:])
            return

def digest(f):
    h = sha()
    for chunk in iter(lambda:f.read(1048576), b''):
        h.update(chunk)
    return h.digest()

def install(folder):
    img = folder/'INITRD.IMG'
    backup = folder/'MANUAL.IMG'
    tmp = folder/'VAULT.NEW'
    assert not backup.exists() and not tmp.exists()
    data = img.read_bytes()
    auth = data[1696120:1696152]
    assert auth not in (marker,bytes(32))
    h = sha(data[:1696120])
    h.update(marker)
    h.update(memoryview(data)[1696152:50804284])
    assert h.hexdigest()=='39777e3de7b3c8b93f9cac4fced8f92f7687f35163020ebbcb710071135c6a7f'
    items = list(entries(data))
    assert [i[0] for i in items]==b'net web signer fg-lode native-app starling-counter starling-block-v1 starling-runtime starling-blk TRAILER!!!'.split()
    assert sha(items[-2][2]).hexdigest()=='5f80e597edc52f6094a8a05224e76d05bff9070456fa247fca5c413db50d89e6'
    web = Path('web').read_bytes()
    signer = Path('signer').read_bytes()
    box = Path('vault-sealed.bin').read_bytes()
    assert len(box)==76 and web.count(marker)==signer.count(slot)==1
    changes = {b'web':web.replace(marker,auth), b'signer':signer.replace(slot,box)}
    needed = len(data)+sum(len(changes[k])-len(v) for k,_,v in items if k in changes)+65536
    old = folder/'INITRD.OLD'
    if shutil.disk_usage(folder).free < needed:
        packed = folder/'INITIAL.GZ'
        with old.open('rb') as src, gzip.open(str(packed),'xb',compresslevel=5) as out:
            shutil.copyfileobj(src,out)
        with packed.open('r+b') as f:
            os.fsync(f.fileno())
        with old.open('rb') as src, gzip.open(str(packed),'rb') as z:
            assert digest(src)==digest(z)
        assert shutil.disk_usage(folder).free+old.stat().st_size>=needed
        old.unlink()
    assert shutil.disk_usage(folder).free>=needed
    h = sha()
    with tmp.open('xb') as f:
        def write(b):
            h.update(b)
            assert f.write(b)==len(b)
        for k,head,v in items:
            payload = changes.get(k,v)
            write(head[:54]+('%08X'%len(payload)).encode()+head[62:])
            write(payload)
            write(bytes(-f.tell()%4))
        write(bytes(-f.tell()%512))
        f.flush()
        os.fsync(f.fileno())
    check = tmp.read_bytes()
    assert sha(check).digest()==h.digest()
    assert [(k,sha(v).digest()) for k,_,v in entries(check)]==[(k,sha(changes.get(k,v)).digest()) for k,_,v in items]
    img.rename(backup)
    try:
        tmp.rename(img)
        with img.open('rb') as f:
            assert digest(f)==h.digest()
    except BaseException:
        backup.replace(img)
        raise
    print('Verified all entries and retained MANUAL.IMG')
if __name__=='__main__':
    install(Path(sys.argv[1])/'FERRIX')
