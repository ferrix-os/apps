#!/bin/bash
set -euo pipefail
umask 077
cd ~/fx-stage-v2
file=/etc/ferrix-edge/Caddyfile
backup=$file.pre-direct-acme
restore(){
    trap - ERR
    sudo cp -p "$backup" "$file"
    sudo restorecon "$file"
    sudo systemctl restart ferrix-edge
    sudo systemctl is-active --quiet ferrix-edge
    sudo mv "$backup" "$backup.restored"
}
if [[ "$1" == restore ]]; then restore;exit;fi
sudo test ! -e "$backup"
python3 -I - "$file" <<'PY'
from pathlib import Path
import sys,re
s=Path(sys.argv[1]).read_text()
m='    redir https://{host}{uri} permanent'
assert s.count(m)==1
lines=Path('direct-tokens.txt').read_text().splitlines()
assert 1<=len(lines)<=2
route='    route {\n'
for line in lines:
    assert re.fullmatch('[a-zA-Z0-9_-]+[.][a-zA-Z0-9_-]+',line)
    route+='        respond /.well-known/acme-challenge/'+line.split('.')[0]+' "'+line+'"\n'
Path('Caddyfile.direct').write_text(s.replace(m,route+'    '+m+'\n    }'))
PY
sudo /usr/local/bin/ferrix-caddy adapt --config Caddyfile.direct --adapter caddyfile >/dev/null
sudo cp -p "$file" "$backup"
trap restore ERR
sudo install -m644 Caddyfile.direct "$file"
sudo restorecon "$file"
sudo systemctl restart ferrix-edge
sleep 2
sudo systemctl is-active --quiet ferrix-edge
