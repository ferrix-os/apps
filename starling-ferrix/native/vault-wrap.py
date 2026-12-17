"""Seal the P-384 scalar locally. Only ciphertext is written to disk."""
from pathlib import Path
import runpy, subprocess
globals().update({k:v for k,v in runpy.run_path(str(Path(__file__).with_name('direct-cert.py'))).items() if not k.startswith('__')})
from cryptography.hazmat.primitives.ciphers.aead import ChaCha20Poly1305

digest, = sys.argv[1:]
assert re.fullmatch('[a-f0-9]{64}', digest)
signer = ser.load_der_private_key(secret('signer'), None)
assert isinstance(signer.curve, ec.SECP384R1)
assert signer.public_key() == x509.load_pem_x509_certificate((root/'chain.pem').read_bytes()).public_key()
spki = signer.public_key().public_bytes(ser.Encoding.DER, ser.PublicFormat.SubjectPublicKeyInfo)
args = ['ssh.exe','-T','-o','BatchMode=yes','-o','IdentitiesOnly=yes','-o','StrictHostKeyChecking=yes',
        '-o','UserKnownHostsFile='+str(home/'ferrix-oci-known-hosts'),'-i',str(home/'ferrix-oci'),
        'opc@92.6.24.78', f"ulimit -c 0; cd /home/opc/fx-stage-v2 && echo '{digest}  vault-check' | sha256sum --status -c - && ./vault-check wrap-pipe"]
key = subprocess.run(args, input=secrets.token_bytes(32), stdout=subprocess.PIPE, check=True, timeout=70).stdout
assert len(key)==32
cipher = ChaCha20Poly1305(key)
scalar = signer.private_numbers().private_value.to_bytes(48,'big')
nonce = secrets.token_bytes(12)
box = nonce + cipher.encrypt(nonce, scalar, spki)
assert len(box)==76 and hmac.compare_digest(cipher.decrypt(nonce, box[12:], spki), scalar)
with (root/'vault-sealed.bin').open('xb') as f:
    f.write(box)
print("Verified sealed envelope", hashlib.sha256(box).hexdigest())
