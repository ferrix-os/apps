#!/bin/bash
set -euo pipefail
umask 077
cd ~/fx-stage-v2
pin='46:F7:5A:C6:A6:33:17:D6:09:D9:62:B9:55:6C:28:F7:82:0A:90:53:A0:57:0F:83:A4:2E:C1:C9:09:14:73:95'
test "$(openssl x509 -in starling-public.pem -noout -fingerprint -sha256|cut -d= -f2)" = "$pin"
file=/etc/ferrix-edge/Caddyfile
sudo test ! -e "$file.pre-pin"
sudo cp -p "$file" "$file.pre-pin"
python3 -I - "$file" "$pin" <<'PY'
from pathlib import Path
import sys
s=Path(sys.argv[1]).read_text()
m='        handle /status.js {'
assert s.count(m)==1 and '/starling-fingerprint.txt' not in s
with open('Caddyfile.pin','x') as out:
    out.write(s.replace(m,'''        handle /starling-fingerprint.txt {
            header Cache-Control "no-store"
            header Content-Type "text/plain; charset=utf-8"
            respond "Starling demo.ferrix-os.org:64738 certificate SHA-256 '''+sys.argv[2]+'''"
        }
'''+m))
PY
sudo /usr/local/bin/ferrix-caddy adapt --config Caddyfile.pin --adapter caddyfile >/dev/null
restore(){
    trap - ERR
    sudo cp -p "$file.pre-pin" "$file"
    sudo systemctl restart ferrix-edge
    exit 1
}
trap restore ERR
sudo install -m644 Caddyfile.pin "$file"
sudo restorecon "$file"
sudo systemctl restart ferrix-edge
sleep 2
curl -q --noproxy '*' -fsS --max-time 10 --resolve demo.ferrix-os.org:443:10.0.0.135 https://demo.ferrix-os.org/starling-fingerprint.txt|grep -F "$pin"
trap - ERR
