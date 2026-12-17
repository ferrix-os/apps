"""Private UEFI boot. Disposable disks and credentials, only local port forwards."""
from pathlib import Path
import os
os.environ.update(FX_IMAGE='release',FX_FRESH_SEED='1',FX_SINGLE_NIC='1')
src=Path('server-combined.py').read_text()
a=src.index("sp.run(['qemu-img'")
b=src.index('first=262144',a)
src=src[:a]+"""lab=work/'direct-study'
with disk.open('xb') as f:f.truncate(128<<20)
"""+src[b:]
src=src.replace("    provision(disk,seed)", """    provision(disk,seed)
    with disk.open('r+b') as f:
        f.seek(first*512+24)
        f.write((lab/'volume.id').read_bytes())
        f.truncate(53687091200)
""")
a=src.index("args=('")
b=src.index("print('Private guest",a)
src=src.replace('app stopped|STARLING','disk +stopped|app stopped|STARLING')
src=src[:a]+"""accel='kvm'
nvram=Path(scratch.name)/'vars.fd'
nvram.write_bytes(Path('/usr/share/OVMF/OVMF_VARS_4M.fd').read_bytes())
args=('/usr/bin/qemu-system-x86_64 -machine pc -accel kvm -cpu host,host-phys-bits=off,phys-bits=40 -smp 1 -m 1024 -no-reboot -display none -monitor none -serial file:cohost.log').split()
args.extend(['-drive','if=pflash,format=raw,unit=0,readonly=on,file=/usr/share/OVMF/OVMF_CODE_4M.fd','-drive',f'if=pflash,format=raw,unit=1,file={nvram}',
'-netdev',nic,'-device','virtio-net-pci,netdev=e0,addr=03.0',
'-device','virtio-scsi-pci,id=scsi,addr=04.0','-drive',f'if=none,file=fat:ro:{lab}/esp,format=raw,readonly=on,id=os',
'-device','scsi-hd,bus=scsi.0,drive=os,bootindex=1,scsi-id=0,lun=1',
'-drive',f'if=none,file={disk},format=raw,id=data','-device','scsi-hd,bus=scsi.0,drive=data,scsi-id=1,lun=1'])
"""+src[b:]
src=src.replace("root=work/'relay'","root=work/'direct-web'").replace('192.0.2.2','10.0.0.135').replace('192.0.2.1','10.0.0.1').replace('192.0.2.0','10.0.0.0')
src=src.replace("site='live.ferrix-os.org'","site='demo.ferrix-os.org'").replace("alt='nginx.'","alt='container.'")
src=src.replace("work/'h3/target/debug/cohost-h3'","work/'h3/target/debug/direct-h3'").replace('native cohost 512','UEFI cohost 1024')
if os.getenv('FX_TEST_WRITETHROUGH')=='1':
    assert src.count('format=raw,id=data')==1
    src=src.replace('format=raw,id=data','format=raw,cache=writethrough,id=data')
# Live Doc is deliberately unreachable on the direct VNIC.
replacement="""import socket
try:
    with socket.create_connection(('127.0.0.1',64740),timeout=3) as raw:
        with ctx.wrap_socket(raw,server_hostname='localhost') as live:
            raise AssertionError('Live Doc reachable')
except (ConnectionResetError, ConnectionRefusedError, EOFError, __import__('ssl').SSLEOFError):
    print('PASS Live Doc handshake refused')"""
src=src.replace("(work/'server-admin.py').read_text()", "(work/'server-admin.py').read_text().replace('live_doc.verify(invite)',"+repr(replacement)+")")
src=src.replace("        wait_for('STARLING-RELAY')", """        wait_for('STARLING-RELAY')
        import socket
        with socket.socket(socket.AF_INET,socket.SOCK_DGRAM) as probe:
            probe.settimeout(1)
            probe.sendto(bytes([1,8,42]),('127.0.0.1',64738))
            try: probe.recv(128)
            except socket.timeout: pass
            else: raise AssertionError('Voice available before authenticated unlock')
        print('PASS Starling closed before authentication')""")
src=src.replace("    health=web(site,'/health.txt')","    assert b'SHA-256' in web(site,'/starling-fingerprint.txt')\n    health=web(site,'/health.txt')")
exec(compile(src,'server-combined.py','exec'))
