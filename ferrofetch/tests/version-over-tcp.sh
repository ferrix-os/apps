#!/usr/bin/env bash
# test-app's host script for ferrofetch's row version-over-tcp (docs/APPS.md
# section 3.3 in the Ferrix tree): read what busybox's nc serves in the guest,
# through the port the row forwards, and print it.
set -u
port=${APP_TEST_PORT_8080:?the row forwards 8080}
for _ in $(seq 1 30); do
    body=$(timeout 5 bash -c 'exec 3<>"/dev/tcp/$0/$1" && cat <&3' "${APP_TEST_HOST}" "${port}" 2>/dev/null)
    if [ -n "${body}" ]; then
        echo "host: ${body}"
        exit 0
    fi
    sleep 1
done
echo "host: nothing answered on ${APP_TEST_HOST}:${port}"
exit 1
