"""Rehearse with dummy keys and local production templates only."""
import os, sys, runpy, tarfile, tempfile, shutil
from pathlib import Path
src = Path(__file__).resolve().parent
installer = runpy.run_path(str(src/'vault-install.py'))
with tarfile.open(src/'direct-release.tgz') as t:
    data = bytearray(t.extractfile('esp/FERRIX/INITRD.IMG').read())
assert data[1696120:1696152]==installer['marker']
data[1696120:1696152]=os.urandom(32)
driver = Path(sys.argv[1]).read_bytes()
with tempfile.TemporaryDirectory() as d:
    p=Path(d)
    for name in ['web','signer']:
        shutil.copy(name,p/name)
    before=Path.cwd()
    try:
        os.chdir(d)
        Path('vault-sealed.bin').write_bytes(os.urandom(76))
        Path('INITRD.OLD').write_bytes(data)
        data[50804284+124:50804284+124+41536]=driver
        Path('INITRD.IMG').write_bytes(data)
        real=shutil.disk_usage
        shutil.disk_usage=lambda path: type('Disk',(),{'free':27*1024**2 if Path('INITRD.OLD').exists() else 60*1024**2})
        installer['install'](p)
        print('compressed bytes',Path('INITIAL.GZ').stat().st_size,'new bytes',Path('INITRD.IMG').stat().st_size)
        assert Path('MANUAL.IMG').read_bytes()==data
    finally:
        shutil.disk_usage=real
        os.chdir(before)
