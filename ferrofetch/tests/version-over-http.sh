#!/usr/bin/env bash
# test-app's host script for ferrofetch's row version-over-http
# (docs/APPS.md section 3.3): fetch the page busybox's httpd serves in the
# guest, through the port the row forwards, and print it.
set -u
port=${APP_TEST_PORT_8080:?the row forwards 8080}
for _ in $(seq 1 30); do
    if body=$(curl -s --max-time 5 "http://${APP_TEST_HOST}:${port}/"); then
        echo "host: ${body}"
        exit 0
    fi
    sleep 1
done
echo "host: nothing answered on ${APP_TEST_HOST}:${port}"
exit 1
