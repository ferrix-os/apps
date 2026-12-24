"""Build-time overlay for the pinned native Ferrgate deployment."""
from pathlib import Path as P
import os,shutil
w,b,f=[P(os.environ[k]) for k in ('W','B','F')]
src=f/'deploy/bios'
exec((w/'vault-build.py').read_text().split('shutil.copy(w/')[0].replace('deploy/oci','deploy/hsm'))
p=b/'Cargo.toml'
p.write_text(p.read_text().replace('[dependencies]','[dependencies]\nspin={version="=0.10.1",default-features=false,features=["mutex","spin_mutex"]}'))
p=b/'src/main.rs'
s=p.read_text().replace('mod counters;', 'mod vault_net;\nmod counters;')
s=s.replace('run(&link)','run(alloc::boxed::Box::leak(alloc::boxed::Box::new(link)))').replace('fn run(link: &Wire)',"fn run(link: &'static Wire)")
s=s.replace('let keys: Arc<dyn KeyChannel>','let _legacy: Arc<dyn KeyChannel>')
a=s.index('    let raw = keys.call(')
c=s.index('    idle(link,',a)
d=s.index('    let mut plan = Plan',c)
s=s[:a]+s[c:d]+'''    let driver=vault_net::Driver::new(link,mac);
    let keys:Arc<dyn KeyChannel>=driver.clone();
    let active=true;
    let raw=[1u8];
    let fingerprint=hex(&ferrix_sha256::digest(include_bytes!(concat!(env!("OUT_DIR"),"/spki.der")))[..16]);
    let activation=metrics::Activation {keys,ready:core::cell::Cell::new(true),public:hex(&raw)};
    let mut config=None;
    let mut voice:Option<voice::Voice>=None;
    let mut quic:Option<h3::H3>=None;
'''+s[d:]
s=s.replace('voice::Voice::attach(Wire::from_owned(owned))','voice::Voice::attach(Wire::from_owned(owned),driver.clone())')
s=s.replace('        let mut received = 0;', '        driver.drain(&mut net,t);\n        let mut received = 0;')
s=s.replace('TLS-RESUMED demo.ferrix-os.org:443','TLS-READY demo.ferrix-os.org:443')
def once(old,new):
    global s
    assert s.count(old)==1,old
    s=s.replace(old,new)
# The kept KMS connection's frames go to its own stack.
once('                        net.frame_in(frame, t);','                        if !driver.takes(frame, t) {\n                            net.frame_in(frame, t);\n                        }')
once('            .min(live.deadline())','            .min(live.deadline())\n            .min(driver.deadline())\n            .min(held)')
# A hello past the signing budget waits for the next second, unread.
once('        clients.retain(|&id, c| {\n','        let mut held = u64::MAX;\n        clients.retain(|&id, c| {\n')
once('            let tls_failed = |c: &Client| {','            if negotiating && !c.signed && t < c.deadline && let Some(at) = driver.spent() {\n                held = at;\n                return true;\n            }\n            let tls_failed = |c: &Client| {')
once('            let keep = c.step(&mut net, id, &site, &public, t, &date);','            let asked = driver.asked();\n            let keep = c.step(&mut net, id, &site, &public, t, &date);\n            c.signed |= driver.asked() != asked;')
once('struct Client {\n','struct Client {\n    signed: bool,\n')
once('        Self {\n            h2: None,','        Self {\n            signed: false,\n            h2: None,')
assert 'driver.drain' in s and 'driver.clone())' in s
p.write_text(s)
p=b/'src/voice.rs'
s=p.read_text().replace('pub struct Voice {','pub struct Voice {\n    driver:Arc<super::vault_net::Driver>,')
s=s.replace('pub fn attach(link:Wire)','pub fn attach(link:Wire,driver:Arc<super::vault_net::Driver>)').replace('Some(Self {\n            link,','Some(Self {\n            driver,link,')
s=s.replace('            if buf[0]==7', '''            if buf[0]==9 {
                let tag=u32::from_le_bytes(buf[1..5].try_into().unwrap());
                let sig=self.driver.voice(&buf[5..m.bytes]).unwrap_or_default();
                post(&self.link,tag,9,&sig);
                continue;
            }
            if buf[0]==7''')
assert 'self.driver.voice' in s
p.write_text(s)
s=(w/'vault-net.rs').read_text().split('pub fn activate')[0]
s=s.replace('VAULT','KMS').replace('KMS,META,retrieve','META').replace('format,vec','vec')
s=s.replace('KMS=>Ok(endpoint([130,61,[2,0,4][attempt%3], if attempt%3==0{224}else{226}],443)),','KMS=>{let [a,b]=[[2,237],[4,163],[0,234]][attempt%3];Ok(endpoint([130,61,a,b],443))},')
s=s.replace('packets:Batch,attempt:usize','packets:Batch,attempt:usize,queued:&\'a mut VecDeque<Vec<u8>>')
s=s.replace('self.net.frame_in(f,t)','''if internal(f,self.attempt) || f.get(12..14)==Some(&[8,6]) {self.net.frame_in(f,t)}
 else if self.queued.len()<256 {self.queued.push_back(f.to_vec())}''')
assert '237' in s and 'self.queued.push' in s
(b/'src/vault_net.rs').write_text(s+'\n'+(w/'hsm-driver.rs').read_text())
