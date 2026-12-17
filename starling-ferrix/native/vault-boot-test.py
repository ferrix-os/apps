"""Use the existing private Starling test and require automatic TLS activation."""
import os,subprocess,sys,shutil
from pathlib import Path
w=Path(os.environ['W'])
os.chdir(w)
v=w/'oci-boot'
lab=w/'direct-study'
fixture=Path.home()/'.local/share/ferrix/live-acme/venv/bin/python'
subprocess.run([fixture,'vault-mock.py','seal'],check=True)
root=v/'guest'
(root/'esp/FERRIX').mkdir(parents=True,exist_ok=True)
shutil.copytree(lab/'esp/EFI',root/'esp/EFI',dirs_exist_ok=True)
for f in ['KERNEL.ELF','CMDLINE.TXT']:
    shutil.copy(lab/'esp/FERRIX'/f,root/'esp/FERRIX')
shutil.copy(lab/'volume.id',root)
bins=root/'native'
shutil.copytree(lab/'fx/build/x86_64/direct-test/native',bins,dirs_exist_ok=True)
shutil.copy(v/'lab/signer-ready',bins/'signer')
shutil.copy(v/'lab/web',bins/'web')
with (root/'esp/FERRIX/INITRD.IMG').open('wb') as out:
    subprocess.run(['cpio','--quiet','--reproducible','-o','-H','newc'],cwd=bins,stdout=out,check=True,
        input=b'net\nweb\nsigner\nfg-lode\nnative-app\nstarling-counter\nstarling-block-v1\nstarling-runtime\nstarling-blk\n')
bad='invalid' in sys.argv
server=subprocess.Popen([fixture,'vault-mock.py','invalid' if bad else 'valid'],stdout=subprocess.PIPE)
try:
    assert server.stdout.readline().strip()==b'fixtures ready'
    exec(Path('direct-test.py').read_text().split('exec(compile')[0])
    src=src.replace("lab=work/'direct-study'","lab=work/'oci-boot/guest'")
    a=src.index("        fp=wait_for(")
    b=src.index("        check_web()",a)
    src=src[:a]+"""        wait_for('linux_abi=off')
        wait_for('OCI-VAULT-READY')
        wait_for('TLS-READY')
        wait_for('STARLING-RELAY')
        print('PASS unattended signer without /activate')
"""+src[b:]
    if bad:
        src=src[:a]+"""        wait_for('OCI failed boot=83')
        wait_for('TLS key fingerprint')
        assert 'TLS-READY' not in log.read_text(errors='replace')
        import socket
        with socket.socket(socket.AF_INET,socket.SOCK_DGRAM) as probe:
            probe.settimeout(1)
            probe.sendto(bytes([1,8,42]),('127.0.0.1',64738))
            try: probe.recv(128)
            except socket.timeout: pass
            else: raise AssertionError('voice unlocked')
        print('PASS wrong Vault key refused, no TLS or UDP voice')
    finally:
        vm.terminate()
        vm.wait()
"""
    exec(compile(src,'vault-test','exec'))
finally:
    server.terminate()
    server.wait()
