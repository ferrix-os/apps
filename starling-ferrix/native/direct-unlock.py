"""Attest a fresh boot over HTTP before releasing the website key via HPKE."""
from pathlib import Path
import runpy
globals().update({k:v for k,v in runpy.run_path(str(Path(__file__).with_name('direct-cert.py'))).items() if not k.startswith('__')})
from cryptography.hazmat.primitives.asymmetric import x25519
def get(path):
    c=http.client.HTTPConnection(host,80,timeout=6)
    try:
        c.request('GET',path,headers={'Host':host,'Connection':'close'})
        r=c.getresponse()
        if r.status!=200:raise RuntimeError('boot HTTP '+str(r.status))
        return r.read(256).decode('ascii')
    finally:c.close()
def unlock():
    auth=secret('metrics')
    assert len(auth)==32
    def mac(data):return hmac.new(auth,data.encode('ascii'),hashlib.sha256).hexdigest()
    n=secrets.token_hex(16)
    proof,pk=get('/boot/'+n).split('\n')
    assert re.fullmatch('[a-f0-9]{64}',pk) and hmac.compare_digest(proof,mac('ferrix-boot-v1\n'+n+'\n'+pk))
    public=bytes.fromhex(pk)
    print('Authenticated boot',hashlib.sha256(public).hexdigest()[:32],flush=True)
    if sys.argv[1]!='activate':return
    signer=ser.load_der_private_key(secret('signer'),None)
    assert signer.public_key()==x509.load_pem_x509_certificate((root/'chain.pem').read_bytes()).public_key()
    suite=hpke.Suite(hpke.KEM.X25519,hpke.KDF.HKDF_SHA256,hpke.AEAD.CHACHA20_POLY1305)
    packet=suite.encrypt(signer.private_numbers().private_value.to_bytes(48,'big'),x25519.X25519PublicKey.from_public_bytes(public),b'demo.ferrix-os.org/tls/v1').hex()
    proof=mac('ferrix-activate-v1\n'+pk+'\n'+packet)
    if get('/activate/'+packet+'/'+proof)!='accepted':raise RuntimeError('key refused')
    print('Encrypted transfer accepted')
if __name__=='__main__':unlock()
