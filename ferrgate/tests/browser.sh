#!/usr/bin/env bash
# The app test `browser`'s host script: ferrgate under max, reached from the
# host through QEMU's user network (test-app's `forward`), as a browser
# reaches it. curl fetches the page over HTTPS (TLS 1.3, the test CA
# trusted, the name resolved to the forward) and checks it; headless
# Chromium (Playwright) loads it and saves a screenshot. With FERRGATE_HOLD
# set to a number of seconds, the guest stays up that long after the checks,
# the forward open, for a person's own browser, whatever their verdict: the
# verdict is judged after the hold.
set -u
verdict=0
fail() {
    echo "browser: FAILED: $*"
    verdict=1
}
https=${APP_TEST_PORT_443:?no forward for 443}
http=${APP_TEST_PORT_80:-}
host=${APP_TEST_HOST:-127.0.0.1}
name=ferrgate.test
ca=$(mktemp)
cp ../ferrgate/proc/tls/tests/data/ca.pem "$ca" 2>/dev/null || cp proc/tls/tests/data/ca.pem "$ca"
url="https://$name:$https/"
resolve="$name:$https:$host"
page=$(mktemp)

# netd's lease and fg-net's listeners come up after the shell; try a while.
ok=
for _ in $(seq 1 60); do
    if curl -sS --max-time 5 --cacert "$ca" --resolve "$resolve" -o "$page" -D "$page.head" "$url"; then
        ok=1
        break
    fi
    sleep 2
done
if [ -z "$ok" ]; then
    fail "curl never reached $url"
fi
status=$(head -1 "$page.head" | tr -d '\r')
tls=$(curl -sS --max-time 5 --cacert "$ca" --resolve "$resolve" -o /dev/null -w '%{ssl_version} %{scheme}' -v "$url" 2>&1 | grep -iE "SSL connection using|^TLSv" | head -1 | tr -d '\r')
echo "browser: curl GET $url: $status, $(wc -c < "$page") bytes; $tls"
if ! grep -q "A web server for Ferrix" "$page"; then
    fail "the page is not the demo site's"
fi
css=$(curl -sS --max-time 5 --cacert "$ca" --resolve "$resolve" -o /dev/null -w '%{http_code} %{content_type}' "https://$name:$https/style.css")
svg=$(curl -sS --max-time 5 --cacert "$ca" --resolve "$resolve" -o /dev/null -w '%{http_code} %{content_type}' "https://$name:$https/ferrgate.svg")
echo "browser: curl /style.css: $css; /ferrgate.svg: $svg"
if [ -n "$http" ]; then
    redirect=$(curl -sS --max-time 5 --resolve "$name:$http:$host" -o /dev/null -w '%{http_code} %{redirect_url}' "http://$name:$http/")
    echo "browser: curl http://$name:$http/: $redirect"
fi

# Playwright: where node finds it, else the first node_modules holding it.
if ! node -e "require('playwright')" 2>/dev/null; then
    found=$(find "$HOME" /usr/lib /usr/local/lib -maxdepth 6 -type d -name playwright -path '*node_modules/playwright' 2>/dev/null | head -1)
    [ -n "$found" ] && export NODE_PATH="$(dirname "$found")${NODE_PATH:+:$NODE_PATH}"
fi
shot=/tmp/ferrgate-browser-$(date -u +%Y%m%dT%H%M%SZ).png
if node - "$url" "$host" "$shot" <<'JS'
const { chromium } = require('playwright');
const [url, host, shot] = process.argv.slice(2);
(async () => {
  const args = [`--host-resolver-rules=MAP ferrgate.test ${host}`];
  // Playwright's own Chromium, else the host's Google Chrome.
  const browser = await chromium.launch({ args }).catch(() => chromium.launch({ args, channel: 'chrome' }));
  const context = await browser.newContext({ ignoreHTTPSErrors: true, viewport: { width: 1100, height: 900 } });
  const page = await context.newPage();
  const response = await page.goto(url, { waitUntil: 'load' });
  const title = await page.title();
  const image = await page.evaluate(() => { const i = document.querySelector('img'); return i ? `${i.complete} ${i.naturalWidth}x${i.naturalHeight}` : 'none'; });
  const color = await page.evaluate(() => getComputedStyle(document.body).backgroundColor);
  // A screenshot under load can fail with a protocol error: once more.
  await page.screenshot({ path: shot, fullPage: true }).catch(async (error) => {
    console.log(`browser: Chromium's screenshot failed once (${String(error).split('\n')[0]}); again`);
    await page.waitForTimeout(1000);
    await page.screenshot({ path: shot, fullPage: true });
  });
  console.log(`browser: Chromium: ${response.status()} "${title}", image ${image}, body background ${color}, screenshot ${shot}`);
  await browser.close();
})().catch((error) => { console.log(`browser: Chromium FAILED: ${error}`); process.exit(1); });
JS
then
    :
else
    fail "Chromium did not load the page"
fi

if [ -n "${FERRGATE_HOLD:-}" ]; then
    echo "browser: holding the guest up ${FERRGATE_HOLD}s: open https://$name:$https/ with $name resolved to $host (the test CA: proc/tls/tests/data/ca.pem)"
    sleep "$FERRGATE_HOLD"
fi
if [ "$verdict" = 0 ]; then
    echo "browser: PASSED"
fi
exit "$verdict"
