"""Loopback-only instance identity, federation and Vault fixtures. No production keys."""
from pathlib import Path
import base64,datetime,hashlib,hmac,json,os,re,secrets,ssl,sys,threading,time
from http.server import BaseHTTPRequestHandler,ThreadingHTTPServer
from cryptography import x509
from cryptography.hazmat.primitives import serialization as ser,hashes
from cryptography.hazmat.primitives.asymmetric import padding,rsa
from cryptography.hazmat.primitives.ciphers.aead import ChaCha20Poly1305
w=Path(os.environ['W'])
v=w/'oci-boot'
os.chdir(v)
os.umask(0o077)
auth='auth.eu-frankfurt-1.oraclecloud.com'
vault='secrets.vaults.eu-frankfurt-1.oci.oraclecloud.com'
sid=re.search('pub const ID:&str="([^"]+)',(w/'vault-client.rs').read_text())[1]
enc=lambda b:base64.b64encode(b).decode()
now=datetime.datetime.now(datetime.timezone.utc)
def key():return rsa.generate_private_key(public_exponent=65537,key_size=2048)
def cert(name,private,ca=None,signer=None):
    sub=x509.Name([x509.NameAttribute(x509.NameOID.SERIAL_NUMBER,name,_validate=False)])
    c=x509.CertificateBuilder().subject_name(sub).issuer_name(ca.subject if ca else sub).public_key(private.public_key()).serial_number(x509.random_serial_number()).not_valid_before(now-datetime.timedelta(days=1)).not_valid_after(now+datetime.timedelta(days=2)).add_extension(x509.BasicConstraints(ca=not ca,path_length=None),critical=True)
    if ca:c=c.add_extension(x509.SubjectAlternativeName([x509.DNSName(x) for x in [auth,vault]]),False)
    return c.sign(signer or private,hashes.SHA256())
def pem(k):return k.private_bytes(ser.Encoding.PEM,ser.PrivateFormat.PKCS8,ser.NoEncryption())
if sys.argv[1]=='prepare':
    ca=key()
    root=cert('test',ca)
    tls=key()
    server=cert('test-server',tls,root,ca)
    Path('test-ca.der').write_bytes(root.public_bytes(ser.Encoding.DER))
    Path('test.pem').write_bytes(server.public_bytes(ser.Encoding.PEM)+pem(tls))
    Path('dummy').write_bytes(secrets.token_hex(16).encode())
    sys.exit(0)
secret=Path('dummy').read_bytes()
assert len(secret)==32
if sys.argv[1]=='seal':
    k=ser.load_pem_private_key((w/'direct-web/private/key').read_bytes(),None)
    spki=(w/'direct-web/private/spki.der').read_bytes()
    derived=hashlib.sha256(b'ferrix-oci-envelope-v1\0'+sid.encode()+secret).digest()
    n=secrets.token_bytes(12)
    box=n+ChaCha20Poly1305(derived).encrypt(n,k.private_numbers().private_value.to_bytes(48,'big'),spki)
    marker=hashlib.shake_256(b'ferrix-envelope-v1-placeholder').digest(76)
    s=Path('lab/signer').read_bytes()
    assert s.count(marker)==1 and s.count(spki)==1
    Path('lab/signer-ready').write_bytes(s.replace(marker,box))
    sys.exit(0)
if sys.argv[1]=='invalid':secret=b'X'*32
identity=key()
tenant='ocid1.tenancy.oc1..'+'a'*60
leaf=cert(tenant,identity)
fixtures={'cert':leaf.public_bytes(ser.Encoding.PEM),'key':pem(identity),'intermediate':leaf.public_bytes(ser.Encoding.PEM)}
class Handler(BaseHTTPRequestHandler):
    def log_message(self,*args):pass
    def answer(self,data):
        self.send_response(200)
        self.send_header('Content-Length',str(len(data)))
        self.end_headers()
        self.wfile.write(data)
    def verify(self,k,kid):
        h=self.headers['Authorization']
        assert f'keyId="{kid}"' in h
        fields=re.search('headers="([^"]+)',h)[1].split()
        text='\n'.join(f'{name}: '+(self.command.lower()+' '+self.path if name=='(request-target)' else self.headers[name]) for name in fields)
        k.verify(base64.b64decode(re.search('signature="([^"]+)',h)[1]),text.encode(),padding.PKCS1v15(),hashes.SHA256())
    def do_GET(self):
        if self.server.server_port==36081:
            assert self.headers['Authorization']=='Bearer Oracle'
            self.answer(fixtures[re.fullmatch(r'/opc/v2/identity/(\w+)\.pem',self.path)[1]])
        else:
            assert self.server.server_port==36083 and self.path==f'/20190301/secretbundles/{sid}?stage=CURRENT'
            self.verify(session,'ST$dummy')
            self.answer(json.dumps({'secretBundleContent':{'content':enc(secret)}}).encode())
    def do_POST(self):
        global session
        assert self.server.server_port==36082 and self.path=='/v1/x509'
        body=self.rfile.read(int(self.headers['Content-Length']))
        assert enc(hashlib.sha256(body).digest())==self.headers['x-content-sha256']
        fp=leaf.fingerprint(hashes.SHA1()).hex(':').upper()
        self.verify(identity.public_key(),tenant+'/fed-x509/'+fp)
        session=ser.load_der_public_key(base64.b64decode(json.loads(body)['publicKey']))
        self.answer(b'{"token":"dummy"}')
for port in [36081,36082,36083]:
    server=ThreadingHTTPServer(('127.0.0.1',port),Handler)
    if port!=36081:
        ctx=ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        ctx.load_cert_chain('test.pem')
        server.socket=ctx.wrap_socket(server.socket,server_side=True)
    threading.Thread(target=server.serve_forever,daemon=True).start()
print('fixtures ready',flush=True)
threading.Event().wait()
