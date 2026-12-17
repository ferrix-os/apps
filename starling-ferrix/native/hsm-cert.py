"""Enroll external P-384 identities without importing their private keys."""
from pathlib import Path
import runpy,subprocess,datetime
base=Path(__file__).with_name('direct-cert.py')
globals().update({k:v for k,v in runpy.run_path(str(base)).items() if not k.startswith('__')})
out=root/'hsm'
out.mkdir(exist_ok=True)
def der(tag,b):
    n=len(b)
    length=bytes([n]) if n<128 else (bytes([129,n]) if n<256 else b'\x82'+n.to_bytes(2,'big'))
    return bytes([tag])+length+b
def public(k):
    return k.public_bytes(ser.Encoding.DER,ser.PublicFormat.SubjectPublicKeyInfo)
def ssh(slot,digest=''):
    assert slot in ('web','voice') and re.fullmatch('(?:[0-9a-f]{96})?',digest)
    checksum=sys.argv[2]
    assert re.fullmatch('[0-9a-f]{64}',checksum)
    cmd=f"ulimit -c 0; cd /home/opc/fx-stage-v2 && echo '{checksum}  hsm-enroll'|sha256sum --status -c - && ./hsm-enroll {slot} {digest}"
    return subprocess.check_output(['ssh.exe','-T','-o','BatchMode=yes','-o','IdentitiesOnly=yes','-o','StrictHostKeyChecking=yes',
        '-o','UserKnownHostsFile='+str(out/'maintenance-hosts'),'-i',str(home/'ferrix-oci'),'opc@92.6.24.78',cmd],timeout=55)
def enroll(slot,test=False):
    dummy=ec.generate_private_key(ec.SECP384R1())
    if test:
        isolated=ec.generate_private_key(ec.SECP384R1())
        k=isolated.public_key()
    else:k=ser.load_pem_public_key(ssh(slot))
    assert isinstance(k.curve,ec.SECP384R1)
    if slot=='web':
        req=x509.CertificateSigningRequestBuilder().subject_name(x509.Name([])).add_extension(x509.SubjectAlternativeName([x509.DNSName(n) for n in names]),critical=True).sign(dummy,hashes.SHA384())
        tbs=req.tbs_certrequest_bytes
    else:
        now=datetime.datetime.now(datetime.timezone.utc)
        dn=x509.Name([x509.NameAttribute(x509.NameOID.COMMON_NAME,host)])
        tbs=x509.CertificateBuilder().subject_name(dn).issuer_name(dn).public_key(k).serial_number(x509.random_serial_number()).not_valid_before(now-datetime.timedelta(minutes=5)).not_valid_after(now+datetime.timedelta(days=365)).add_extension(x509.BasicConstraints(ca=False,path_length=None),critical=True).add_extension(x509.SubjectAlternativeName([x509.DNSName(host),x509.DNSName("localhost")]),critical=False).add_extension(x509.ExtendedKeyUsage([x509.ExtendedKeyUsageOID.SERVER_AUTH]),critical=False).sign(dummy,hashes.SHA384()).tbs_certificate_bytes
    if slot=='web':
        assert tbs.count(public(dummy.public_key()))==1
        tbs=tbs.replace(public(dummy.public_key()),public(k))
    assert tbs.count(public(k))==1
    sig=isolated.sign(tbs,ec.ECDSA(hashes.SHA384())) if test else bytes.fromhex(ssh(slot,hashlib.sha384(tbs).hexdigest()).decode())
    k.verify(sig,tbs,ec.ECDSA(hashes.SHA384()))
    blob=der(48,tbs+bytes.fromhex('300a06082a8648ce3d040303')+der(3,b'\0'+sig))
    if slot=='web':
        item=x509.load_der_x509_csr(blob)
        assert item.is_signature_valid
    else:
        item=x509.load_der_x509_certificate(blob)
        item.verify_directly_issued_by(item)
    assert item.public_key()==k
    if not test:
        (out/(slot+'.pem')).write_bytes(item.public_bytes(ser.Encoding.PEM))
        if slot=='web':(out/'spki.der').write_bytes(public(k))
    print(slot,'verified',hashlib.sha256(blob).hexdigest())
if __name__=='__main__':
    if sys.argv[1] in ('test','enroll'):
        for slot in ('web','voice'):enroll(slot,sys.argv[1]=='test')
    else:
        assert sys.argv[1] in ('prepare','finish')
        assert (root/'registration.json').exists()
        csr=x509.load_pem_x509_csr((out/'web.pem').read_bytes())
        assert csr.is_signature_valid
        src=base.read_text()
        body=src[src.index('def issue():'):src.index('    tls=key(')]+'    tls=csr\n'+src[src.index("    f=root/'pending.json'"):src.index("if __name__")]
        body=body.replace("root/'pending.json'","out/'pending.json'").replace("root/'chain.pem'","out/'chain.pem'").replace("Path('direct-public.pem')","(out/'chain.pem')").replace("Path('direct-tokens.txt')","(out/'direct-tokens.txt')")
        exec(body)
        issue()
