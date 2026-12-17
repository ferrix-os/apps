"""Rehearse the two upgrades on disposable archives. No mounted disks."""
from pathlib import Path
import tempfile,sys,runpy,os,shutil,tarfile,hashlib
base=Path(__file__).resolve().parent
templates=Path(sys.argv[1])
driver=Path(sys.argv[2]).read_bytes()
archive=Path(sys.argv[3])
with tarfile.open(base/'direct-release.tgz') as t:
    data=bytearray(t.extractfile('esp/FERRIX/INITRD.IMG').read())
assert data[1696120:1696152]==hashlib.sha256(b'ferrix-direct-metrics-placeholder').digest()
auth=os.urandom(32)
data[1696120:1696152]=auth
data[50804284+124:50804284+124+41536]=driver
with tempfile.TemporaryDirectory() as d:
    before=Path.cwd()
    try:
        os.chdir(d)
        for f in ('web','signer'):shutil.copy(templates/f,f)
        shutil.copy(base/'vault-install.py','vault-install.py')
        shutil.copy(archive,'hsm-release.tgz')
        Path('vault-sealed.bin').write_bytes(os.urandom(76))
        Path('old/FERRIX').mkdir(parents=True)
        old=Path('old/FERRIX/INITRD.IMG')
        old.write_bytes(data)
        runpy.run_path('vault-install.py')['install'](old.parent)
        shutil.copytree('old','dest')
        previous=old.read_bytes()
        src=(base/'hsm-install.py').read_text().replace("dir='/run'","dir='.'")
        sys.argv=['hsm-install.py','old','dest']
        env={}
        exec(compile(src,'hsm-install.py','exec'),env)
        updated=Path('dest/FERRIX/INITRD.IMG').read_bytes()
        assert old.read_bytes()==previous and updated!=previous and updated.count(auth)==1
        print('PASS preserved boot authentication and standby archive')
        with tarfile.open('hsm-release.tgz','w:gz') as t:t.add('web')
        try:exec(compile(src,'hsm-install.py','exec'),{})
        except AssertionError:pass
        else:raise AssertionError('malformed package accepted')
        assert updated==Path('dest/FERRIX/INITRD.IMG').read_bytes()
        print('PASS refused malformed package before write')
    finally:
        os.chdir(before)
