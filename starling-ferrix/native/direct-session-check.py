"""Verify the deployment's pinned Mumble endpoint is idle before a reboot."""
from pathlib import Path
import hashlib
import runpy
import ssl
import sys

if not __debug__:
    raise SystemExit('Run with assertions enabled')

cert = Path.home()/'.ssh/ferrix-direct-v1/hsm/voice.pem'
pin = 'fa9b454649087a919c27fd127039dca614b45b36eee831fe0418bb097e140efe'
assert hashlib.sha256(ssl.PEM_cert_to_DER_cert(cert.read_text())).hexdigest() == pin
sys.argv[1:] = [str(cert), '64738']
client = runpy.run_path(str(Path(__file__).with_name('oracle-login.py')))
users = set()
with client['ctx'].wrap_socket(
    client['socket'].create_connection(('demo.ferrix-os.org',64738), timeout=10),
    server_hostname='localhost',
) as sock:
    assert hashlib.sha256(sock.getpeercert(binary_form=True)).hexdigest() == pin
    peer = client['Peer'].__new__(client['Peer'])
    peer.sock = sock
    with sock.makefile('rb') as reader:
        peer.reader = reader
        peer.send(0, b'\x08'+client['num'](0x10400))
        peer.send(2, client['field'](1,b'BootCheck')+b'\x28\x01')
        for _ in range(96):
            kind, size = client['struct'].unpack('!HI',reader.read(6))
            assert size <= 1024*1024
            data = reader.read(size)
            assert len(data) == size
            if kind == 9:
                users.add(client['parse'](data)[1])
            if kind == 5:
                me = client['parse'](data)[1]
                assert me in users
                print('Other Starling sessions:',len(users)-1)
                if users != {me}:
                    raise SystemExit('Reboot deferred')
                break
        else:
            raise SystemExit('Unable to verify session count')
