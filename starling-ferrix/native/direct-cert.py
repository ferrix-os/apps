"""Run locally with python -I. All signing material is DPAPI protected at rest."""
import base64,ctypes,hashlib,hmac,http.client,json,os,re,secrets,sys,time,urllib.request
from pathlib import Path
if not __debug__:raise SystemExit("debug checks required")
home=Path.home()/'.ssh'
sys.path.insert(0,str(home/'ferrix-direct-tools'))
from acme import client,messages,challenges
import josepy
from cryptography import x509
from cryptography.hazmat.primitives import hashes,serialization as ser,hpke
from cryptography.hazmat.primitives.asymmetric import ec
root=home/'ferrix-direct-v1'
root.mkdir(exist_ok=True)
host='demo.ferrix-os.org'
names=[host,'container.'+host]
directory='https://acme-v02.api.letsencrypt.org/directory'
tos='https://letsencrypt.org/documents/LE-SA-v1.8-July-06-2026.pdf'
class Blob(ctypes.Structure):
    _fields_=[('size',ctypes.c_uint32),('data',ctypes.c_void_p)]
def protect(data,seal):
    buf=ctypes.create_string_buffer(data)
    src=Blob(len(data),ctypes.addressof(buf))
    dst=Blob()
    fn=ctypes.windll.crypt32.CryptProtectData if seal else ctypes.windll.crypt32.CryptUnprotectData
    if not fn(ctypes.byref(src),None,None,None,None,1,ctypes.byref(dst)):
        raise ctypes.WinError()
    try:return ctypes.string_at(dst.data,dst.size)
    finally:ctypes.windll.kernel32.LocalFree(ctypes.c_void_p(dst.data))
def secret(name,factory=None):
    f=root/(name+'.dpapi')
    if not f.exists() and factory:
        with f.open('xb') as out:out.write(protect(factory(),True))
    return protect(f.read_bytes(),False)
def key(name,curve):
    return ser.load_der_private_key(secret(name,lambda:ec.generate_private_key(curve).private_bytes(ser.Encoding.DER,ser.PrivateFormat.PKCS8,ser.NoEncryption())),None)
def issue():
    account=josepy.JWKEC(key=key('account',ec.SECP256R1()))
    net=client.ClientNetwork(account,alg=josepy.ES256,user_agent='Ferrix direct demo')
    d=client.ClientV2.get_directory(directory,net)
    assert d.meta.terms_of_service==tos
    ac=client.ClientV2(d,net=net)
    reg=root/'registration.json'
    if reg.exists():net.account=messages.RegistrationResource.json_loads(reg.read_text())
    else:
        r=ac.new_account(messages.NewRegistration.from_data(terms_of_service_agreed=True))
        reg.write_text(r.json_dumps())
    tls=key('signer',ec.SECP384R1())
    csr=x509.CertificateSigningRequestBuilder().subject_name(x509.Name([])).add_extension(x509.SubjectAlternativeName([x509.DNSName(n) for n in names]),critical=True).sign(tls,hashes.SHA384())
    f=root/'pending.json'
    if sys.argv[1]=='prepare':
        order=ac.new_order(csr.public_bytes(ser.Encoding.PEM))
        f.write_text(order.json_dumps())
    else:
        order=messages.OrderResource.json_loads(f.read_text())
    tasks=[]
    for a in order.authorizations:
        if a.body.status==messages.STATUS_VALID:continue
        name=a.body.identifier.value
        assert name in names
        ch=next(c for c in a.body.challenges if isinstance(c.chall,challenges.HTTP01))
        response,val=ch.response_and_validation(account)
        assert re.fullmatch('[a-zA-Z0-9_-]+[.][a-zA-Z0-9_-]+',val)
        tasks.append((name,ch,response,val))
    if sys.argv[1]=='prepare':
        Path('direct-tokens.txt').write_text(''.join(v+'\n' for _,_,_,v in tasks),encoding='ascii')
        print('Prepared',len(tasks),'challenges')
        return
    for name,ch,response,val in tasks:
        with urllib.request.urlopen('http://'+name+ch.chall.path,timeout=10) as r:
            assert r.read(256).decode().strip()==val,name
    for name,ch,response,val in tasks: ac.answer_challenge(ch,response)
    result=ac.poll_and_finalize(order)
    chain=result.fullchain_pem.encode()
    cert=x509.load_pem_x509_certificate(chain)
    assert cert.public_key()==tls.public_key()
    assert set(cert.extensions.get_extension_for_class(x509.SubjectAlternativeName).value.get_values_for_type(x509.DNSName))==set(names)
    assert b'PRIVATE' not in chain
    (root/'chain.pem').write_bytes(chain)
    Path('direct-public.pem').write_bytes(chain)
    print('Issued',names,cert.not_valid_after_utc)
if __name__=='__main__':issue()
