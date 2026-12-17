from pathlib import Path
import os,shutil,hashlib
w,v,f,b=[Path(os.environ[i]) for i in ('W','V','F','B')]
assert b==f/'deploy/oci'
src=f/'deploy/bios'
shutil.copytree(src/'src',b/'src',dirs_exist_ok=True)
shutil.copy(src/'build.rs',b)
shutil.copy(src/'public.txt',b)
s=(src/'Cargo.toml').read_text().replace('[dependencies]',f'''[dependencies]
ferrix-oci-boot = {{path="{v}"}}
''').replace('[features]','[features]\nmock-vault=[]')
s+='\nlibcrux-chacha20poly1305={path="../../third_party/libcrux-chacha20poly1305-0.0.12"}\n'
for crate in ['rustls','rustls-pki-types','rustls-webpki','once_cell']:
    vendor,=list((f/'third_party').glob(crate+'-[0-9]*'))
    s+=f'{crate}={{path="../../third_party/{vendor.name}"}}\n'
(b/'Cargo.toml').write_text(s)
shutil.copy(w/'vault-net.rs',b/'src/vault_net.rs')
p=b/'src/main.rs'
s=p.read_text().replace('mod counters;', 'mod vault_net;\nmod counters;')
a=s.index('    let fingerprint = hex(')
c=s.index('    idle(link,',a)
d=s.index('    let mut plan = Plan',c)
s=s[:a]+s[c:d]+'''    if !active {
        if let Err(code)=vault_net::activate(link,&report,mac,keys.as_ref()){
            let _=report.write(format!("OCI failed boot={code}").as_bytes());
        }
    }
    let raw = keys.call(&[0]).map_err(|_|26)?;
    let active = raw.as_slice()==[1];
    if !active && raw.len()!=32{return Err(27)}
'''+s[a:c]+s[d:]
s=s.replace('TLS-RESUMED demo.ferrix-os.org:443','TLS-READY demo.ferrix-os.org:443')
p.write_text(s)
p=b/'src/signer.rs'
s=p.read_text().replace('//! Single-boot TLS key holder. The disk contains only the public SPKI.','//! Oracle boot signer. The disk stores an authenticated ciphertext and public SPKI.')
s=s.replace('        if n == 96','''        if n==32 {
            let envelope=core::hint::black_box(include_bytes!("sealed.bin"));
            let mut plain=Z::new([0u8;64]);
            plain.copy_from_slice(&envelope[12..]);
            let opened=P.chacha20_poly1305.open(
                (&packet[..32]).try_into().unwrap(), (&envelope[..12]).try_into().unwrap(),
                include_bytes!(concat!(env!("OUT_DIR"),"/spki.der")), &mut *plain);
            packet.fill(0);
            if let Ok(48)=opened
                && let Ok(signer)=SoftwareP384::from_scalar((&plain[..48]).try_into().unwrap())
                && signer.spki()==include_bytes!(concat!(env!("OUT_DIR"),"/spki.der")) {
                break signer;
            }
            let _=link.write(&[0]);
            continue;
        }
        if n == 96''')
assert s.count('include_bytes!("sealed.bin")')==1
p.write_text(s)
(b/'src/sealed.bin').write_bytes(hashlib.shake_256(b'ferrix-envelope-v1-placeholder').digest(76))
