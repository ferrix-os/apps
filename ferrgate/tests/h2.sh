#!/usr/bin/env bash
# Host check for an HTTP/2 candidate in the browser app-test fixture.
# Uses only the guest forward and the test CA. See docs/VERIFICATION.md.
set -eu
https=${APP_TEST_PORT_443:?no host forward}
host=${APP_TEST_HOST:-127.0.0.1}
name=ferrgate.test
ca=proc/tls/tests/data/ca.pem
dir=$(mktemp -d)
trap 'rm -f "$dir/get" "$dir/page" "$dir/head" "$dir/reuse" "$dir/css" "$dir/h1" "$dir/h1-page"; rmdir "$dir"' EXIT
url="https://$name:$https"
opts=(--disable --silent --show-error --noproxy '*' --max-time 8 --cacert "$ca" --resolve "$name:$https:$host" --tlsv1.3)
for i in $(seq 1 32); do
  if curl "${opts[@]}" --http2 -D "$dir/get" -o "$dir/page" "$url/"; then break; fi
  sleep 1
done
head -1 "$dir/get"
grep -q '^HTTP/2 200' "$dir/get"
grep -qi '^date:' "$dir/get"
grep -q 'A web server for Ferrix' "$dir/page"
curl "${opts[@]}" --http2 -I -o "$dir/head" "$url/" --next "${opts[@]:1}" --http2 -o "$dir/css" -w '%{http_version} %{http_code} %{num_connects}\n' "$url/style.css" > "$dir/reuse"
head -1 "$dir/head"
grep -qi "^content-length: $(wc -c < "$dir/page")" "$dir/head"
grep -q '^HTTP/2 200' "$dir/head"
cat "$dir/reuse"
grep -qx '2 200 0' "$dir/reuse"
test -s "$dir/css"
curl "${opts[@]}" --http1.1 -D "$dir/h1" -o "$dir/h1-page" "$url/"
grep -q '^HTTP/1.1 200' "$dir/h1"
cmp "$dir/page" "$dir/h1-page"
echo 'ferrgate h2: TLS 1.3 verified GET, HEAD, connection reuse, Date and HTTP/1.1 fallback passed'
