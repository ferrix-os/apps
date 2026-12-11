#!/usr/bin/env bash
# The app test `soak-net`'s host script (finding FG-F1): ferrgate under max on
# netd's ring, reached from the host through QEMU's user network (every
# connection from one NAT address, as through the N150's relay). It holds 20
# connections idle, then asks GET / over TLS 1.3 (X25519MLKEM768) on 1000
# connections one after another; every 100 it cuts two handshakes part-way and
# opens four clients that pipeline 1000 requests and read nothing. Every GET
# must be answered 200 with the demo page.
set -u
https=${APP_TEST_PORT_443:?no forward for 443}
host=${APP_TEST_HOST:-127.0.0.1}
name=ferrgate.test
ca=$(mktemp)
cp ../ferrgate/proc/tls/tests/data/ca.pem "$ca" 2>/dev/null || cp proc/tls/tests/data/ca.pem "$ca"
url="https://$name:$https/"
resolve="$name:$https:$host"
get() {
    curl -sS --max-time 10 --curves X25519MLKEM768 --cacert "$ca" --resolve "$resolve" -o "$1" -w '%{http_code}' "$url"
}
page=$(mktemp)
ok=
for _ in $(seq 1 90); do
    if [ "$(get "$page" 2>/dev/null)" = 200 ]; then ok=1; break; fi
    sleep 2
done
if [ -z "$ok" ]; then
    echo "soak-net: FAILED: curl never reached $url"
    exit 1
fi
pids=()
# Twenty idle connections, held open throughout.
for _ in $(seq 1 20); do
    sleep 600 | nc "$host" "$https" > /dev/null 2>&1 &
    pids+=($!)
done
requests=$(mktemp)
for _ in $(seq 1 1000); do printf 'GET / HTTP/1.1\r\nHost: %s\r\n\r\n' "$name"; done > "$requests"
served=0
failed=0
first=
for at in $(seq 1 1000); do
    if [ $((at % 100)) = 50 ]; then
        # Two handshakes cut part-way: bytes that start a ClientHello, then gone.
        for _ in 1 2; do
            printf '\x16\x03\x01\x02\x00\x01\x00\x01\xfc\x03\x03' | timeout 2 nc -q 1 "$host" "$https" > /dev/null 2>&1
        done
        # Four clients that pipeline and read nothing: s_client's output goes
        # to a reader that never reads, so its window fills and stays full.
        for _ in 1 2 3 4; do
            (openssl s_client -quiet -groups X25519MLKEM768 -CAfile "$ca" -servername "$name" \
                -connect "$host:$https" < "$requests" 2>/dev/null | sleep 5) &
        done
        sleep 1
    fi
    code=$(get "$page" 2>/dev/null)
    if [ "$code" = 200 ] && grep -q "A web server for Ferrix" "$page"; then
        served=$((served + 1))
    else
        failed=$((failed + 1))
        [ -z "$first" ] && first="connection $at answered '$code'"
    fi
    if [ $((at % 100)) = 0 ]; then
        echo "soak-net: $at connections asked, $served served, $failed failed"
    fi
done
wait $(jobs -p | grep -v -F -x -f <(printf '%s\n' "${pids[@]}")) 2>/dev/null
kill "${pids[@]}" 2>/dev/null
if [ "$failed" = 0 ]; then
    echo "soak-net: 1000 sequential HTTPS connections through netd all answered 200 with 20 idle held, 20 handshakes cut and 40 clients that read nothing"
    exit 0
fi
echo "soak-net: FAILED: $served served, $failed failed ($first)"
exit 1
