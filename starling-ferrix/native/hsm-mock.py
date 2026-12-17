"""Use disposable signing identities only, never contact real OCI during KVM."""
from pathlib import Path
import os,re
from cryptography.hazmat.primitives.asymmetric import ec,utils
w=Path(os.environ['W'])
conf=(w/'hsm-oci.rs').read_text()
kms=re.search('KMS:&str="([^"]+)',conf)[1]
web,voice=re.findall('"([^"]*ocid1.key[^"]*)"',conf)
s=(w/'vault-mock.py').read_text().replace('[auth,vault]','[auth,kms]').replace("'test.pem'","'hsm-test.pem'").replace("'test-ca.der'","'hsm-ca.der'").replace("Path('dummy').write_bytes(secrets.token_hex(16).encode())","pass")
a=s.index('        assert self.server.server_port==36082')
s=s[:a]+'''        if self.server.server_port==36083:
            assert self.path=='/20180608/sign' and self.headers['Host']==kms
            self.verify(session,'ST$dummy')
            body=self.rfile.read(int(self.headers['Content-Length']))
            assert enc(hashlib.sha256(body).digest())==self.headers['x-content-sha256']
            d=json.loads(body)
            assert d['messageType']=='DIGEST' and d['signingAlgorithm']=='ECDSA_SHA_384'
            slot=d['keyId']
            assert slot in [web,voice]
            name='web' if slot==web else 'voice'
            print('requested',name,flush=True)
            if sys.argv[1]=='deny-'+name:
                self.send_error(403)
                return
            keyfile=w/'direct-web/private/key' if slot==web else Path('voice.key')
            k=ser.load_pem_private_key(keyfile.read_bytes(),None)
            sig=k.sign(base64.b64decode(d['message']),ec.ECDSA(utils.Prehashed(hashes.SHA384())))
            self.answer(json.dumps({'keyId':slot,'signature':enc(sig)}).encode())
            return
'''+s[a:]
exec(compile(s,'fixtures','exec'))
