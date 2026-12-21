#!/bin/bash
set -euo pipefail
umask 077
cd "$W"
mkdir -p direct-web/private direct-web/tree
cd direct-web
if [[ ! -e tree/Cargo.toml ]]; then
    cp -a ../relay/tree/{Cargo.toml,Cargo.lock,src,tools,.cargo} tree/
fi
cp -a ../relay/site/. site/
python3 - <<'PY'
from pathlib import Path
src=Path('tree/src/user/apps/.web-source/deploy/bios/src')
def names(s):
    return s.replace('nginx.live.ferrix-os.org','container.demo.ferrix-os.org').replace('live.ferrix-os.org','demo.ferrix-os.org')
for file in ['main.rs','h3.rs','signer.rs']:
    s=names((Path('../relay')/src/file).read_text())
    if file=='main.rs':
        s=s.replace('extend([64738,64740])','extend([64738])')
        i=s.index('            Listener {\n                port: 64740')
        j=s.index('        ]);',i)
        s=s[:i]+s[j:]
        assert '64740' not in s
    (src/file).write_text(s)
p=src/'voice.rs'
s=(Path('../relay')/p).read_text().replace('    peers: BTreeMap', '    budgets: BTreeMap<[u8;4],Budget>,\n    peers: BTreeMap',1)
s=s.replace('            peers: BTreeMap::new(),','            budgets:BTreeMap::new(),\n            peers: BTreeMap::new(),')
s=s.replace('impl Voice {','''struct Budget{last:u64,connections:u64,packets:u64,bytes:u64}
impl Voice {
    fn allow(map:&mut BTreeMap<[u8;4],Budget>,ip:[u8;4],ms:u64,bytes:usize)->bool{
        if map.len()>=1024 && !map.contains_key(&ip){
            map.retain(|_,b|ms.saturating_sub(b.last)<90_000);
            if map.len()>=1024{return false;}
        }
        let b=map.entry(ip).or_insert(Budget{last:ms,connections:12000,packets:1600000,bytes:524288000});
        let dt=ms.saturating_sub(b.last).min(90000);
        b.last=ms;
        b.connections=(b.connections+dt*2).min(12000);
        b.packets=(b.packets+dt*800).min(1600000);
        b.bytes=(b.bytes+dt*262144).min(524288000);
        if bytes==0{
            if b.connections<1000{return false;}
            b.connections-=1000;
        }else{
            let cost=bytes as u64*1000;
            if b.packets<1000 || b.bytes<cost{return false;}
            b.packets-=1000;
            b.bytes-=cost;
        }
        true
    }''')
s=s.replace('if !self.ready || c.peer.v6','if cfg.is_none() || c.listener!=TCP || !self.ready || c.peer.v6')
s=s.replace('let mut addr=[0;6];','if !Self::allow(&mut self.budgets,[c.peer.address[0],c.peer.address[1],c.peer.address[2],c.peer.address[3]],t,0){return false;}\n        let mut addr=[0;6];')
s=s.replace('fn step(&mut self, net:', 'fn step(&mut self, unlocked:bool, net:').replace('&& body.len() <= 1472','&& unlocked && !body.is_empty() && body.len() <= 1472 && Self::allow(&mut self.budgets,address,t,body.len())')
p.write_text(s)
p=src/'main.rs'
p.write_text(p.read_text().replace('v.step(&mut net, t, &report)','v.step(config.is_some(),&mut net, t, &report)'))
Path('site/starling-fingerprint.txt').write_text('Starling demo.ferrix-os.org:64738 certificate SHA-256 46:F7:5A:C6:A6:33:17:D6:09:D9:62:B9:55:6C:28:F7:82:0A:90:53:A0:57:0F:83:A4:2E:C1:C9:09:14:73:95')
for file in ['status.js','status.html']:
    p=Path('site')/file
    p.write_text(names(p.read_text()).replace('FRA1','Oracle Cloud').replace('512 MiB','1 GiB'))
manifest=src.parent/'public.txt'
manifest.write_text((Path('../relay')/manifest).read_text().rstrip()+'\nstarling-fingerprint.txt\n')
Path('private/unlock.py').write_text(names(Path('../relay/private/unlock.py').read_text()))
Path('build.sh').write_text(names(Path('../relay/build-relay.sh').read_text()).replace('192.0.2.2/24','10.0.0.135/24').replace('192.0.2.1','10.0.0.1'))
PY
mkdir -p private/config/live/demo.ferrix-os.org
ln -sfn ../../../key private/config/live/demo.ferrix-os.org/privkey.pem
ln -sfn ../../../chain.pem private/config/live/demo.ferrix-os.org/cert.pem
ln -sfn metrics private/metrics.key
export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0
bash build.sh >web.log 2>&1 || { tail -14 web.log; exit 1; }
tail -2 web.log
