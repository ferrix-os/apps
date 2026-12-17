"""Run the ESP update against the original archive with a dummy authentication slot."""
import sys, tarfile, tempfile
from pathlib import Path

src = Path('direct-update-disk.sh').read_text().split("<<'PY'\n")[1].split('\nPY\n')[0]
with tempfile.TemporaryDirectory() as td:
    t = Path(td)
    (t / 'FERRIX').mkdir()
    with tarfile.open('direct-release.tgz') as f:
        (t / 'id').write_bytes(f.extractfile('volume.id').read())
        d = bytearray(f.extractfile('esp/FERRIX/INITRD.IMG').read())
    d[1696120:1696152] = bytes(32)
    (t / 'FERRIX/INITRD.IMG').write_bytes(d)
    sys.argv.insert(1, td)
    exec(src.replace("Path('/opt/ferrix-starling/direct-volume.id')", "(t/'id')"))
    data = p.read_bytes()
    off = 0
    names = []
    while True:
        assert data[off:off+6] == b'070701'
        n = int(data[off+94:off+102], 16)
        sz = int(data[off+54:off+62], 16)
        name = data[off+110:off+110+n-1]
        a = (off+110+n+3) & ~3
        if name == b'TRAILER!!!':
            break
        names.append(name)
        if name == b'starling-blk':
            assert data[a:a+sz] == driver
        off = (a+sz+3) & ~3
    assert names[-1] == b'starling-blk' and len(names) == 9
    assert backup.read_bytes() == d and data[:50804284] == d[:50804284]
    print('PASS archive and backup')
