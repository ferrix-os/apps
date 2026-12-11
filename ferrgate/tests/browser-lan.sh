#!/usr/bin/env bash
# The app test `browser-lan`'s host script: `browser`'s, for the name
# ferrgate.10.8.0.8.sslip.io (which public DNS resolves to nazuna's WireGuard
# address; here resolved to the forward) and the chain's CA.
FERRGATE_NAME=ferrgate.10.8.0.8.sslip.io FERRGATE_CA=deploy/ferrix-test-ca.pem exec bash tests/browser.sh
