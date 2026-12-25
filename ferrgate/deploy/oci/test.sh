#!/usr/bin/env bash
# The app test `oci`'s host script (overlay.py --test): ferrgate with its web
# key in mock.py's vault, reached through QEMU's user network. OCI_LAB is the
# folder `mock.py prepare` filled, whose settings and chain are in the image.
# OCI_HOLD keeps the guest up that many seconds after the checks.
set -u
here=$(cd "$(dirname "$0")" && pwd)
lab=${OCI_LAB:?the folder mock.py prepared}
https=${APP_TEST_PORT_443:?no forward for 443}
http=${APP_TEST_PORT_80:?no forward for 80}
host=${APP_TEST_HOST:-127.0.0.1}
name=demo.ferrix-os.org
verdict=0
check() {
    if [ "$2" = "$3" ]; then echo "oci: ok: $1"; else echo "oci: FAILED: $1: $2, not $3"; verdict=1; fi
}
get() {
    curl -sS --max-time 12 --cacert "$lab/root.pem" --resolve "$name:$https:$host" -o /dev/null -w '%{http_code}' "https://$name:$https${1:-/}" 2>/dev/null
}
# How many of $1 fetches, each a connection of its own, were answered 200.
answered() {
    local good=0
    for _ in $(seq "$1"); do [ "$(get)" = 200 ] && good=$((good + 1)); sleep "${2:-0}"; done
    echo "$good"
}
said() { grep -c "$1" "$lab/mock.log"; }

echo ok > "$lab/mode"
python3 "$here/mock.py" "$lab" serve > "$lab/mock.log" 2>&1 &
mock=$!
trap 'kill $mock' EXIT
for _ in $(seq 90); do [ "$(get)" = 200 ] && break; sleep 2; done
check "the page over TLS, signed by the vault" "$(get)" 200
check "cleartext goes to https" "$(curl -sS --max-time 5 --resolve "$name:$http:$host" -o /dev/null -w '%{http_code} %{redirect_url}' "http://$name:$http/")" "308 https://$name/"
shown=$(openssl s_client -connect "$host:$https" -servername "$name" -tls1_3 </dev/null 2>/dev/null | openssl x509 -noout -fingerprint -sha256)
check "the certificate is the chain's" "$shown" "$(openssl x509 -in "$lab/chain.pem" -noout -fingerprint -sha256)"

before=$(said "vault: a connection")
check "ten visitors" "$(answered 10)" 10
check "on one connection to the vault" "$(($(said "vault: a connection") - before))" 0
echo drop > "$lab/mode"
check "five while the vault drops its connection each time" "$(answered 5 0.3)" 5
sleep 6
echo expire > "$lab/mode"
check "three while the vault stops taking the token" "$(answered 3)" 3
check "with a second login" "$(said "identity: logged in")" 2
echo deny > "$lab/mode"
check "none while the vault refuses to sign" "$(answered 3)" 0
echo ok > "$lab/mode"
check "again once it signs" "$(answered 3)" 3
kill $mock; wait $mock 2>/dev/null
check "none without the vault" "$(get)" 000
python3 "$here/mock.py" "$lab" serve >> "$lab/mock.log" 2>&1 &
mock=$!
sleep 12
# A stand-in started again knows no token of the one before.
check "and again after it came back" "$(answered 3)" 3
figures=$(curl -sS --max-time 12 --cacert "$lab/root.pem" --resolve "$name:$https:$host" "https://$name:$https/metrics/now.json")
echo "oci: figures: $figures"
check "every unit's figures are live" "$(python3 -c 'import json,sys; u=json.loads(sys.argv[1])["units"]; print(*sorted(n for n in u if u[n]["live"] and u[n]["memory"]))' "$figures")" "files http keys net quic status tls"
check "the figures can only be read" "$(curl -sS --max-time 12 --cacert "$lab/root.pem" --resolve "$name:$https:$host" -o /dev/null -w '%{http_code}' -d x "https://$name:$https/metrics/now.json")" 405
check "no figures by another name" "$(get /metrics/else.json)" 404
check "the history has rows" "$(curl -sS --max-time 12 --cacert "$lab/root.pem" --resolve "$name:$https:$host" "https://$name:$https/metrics/history.json" | python3 -c 'import json,sys; h=json.load(sys.stdin); print(len(h["rows"]) > 3 and all(len(r) == len(h["columns"]) for r in h["rows"]))')" True
check "HTTP/2 to a client that offers it" "$(curl -sS --http2 --max-time 12 --cacert "$lab/root.pem" --resolve "$name:$https:$host" -o /dev/null -w '%{http_version}' "https://$name:$https/")" 2
check "and HTTP/3 named in the answer" "$(curl -sSI --max-time 12 --cacert "$lab/root.pem" --resolve "$name:$https:$host" "https://$name:$https/" | grep -ci '^alt-svc: h3=":443"')" 1
grep -E "Error|assert" "$lab/mock.log" | sort | uniq -c
sleep "${OCI_HOLD:-0}"
exit $verdict
