#!/bin/sh
# Start Starling, and again if it ends. Its first start makes the database, the
# server's certificate and the administrator, whose password is in `log` alone.
umask 077
export HOME=/var/lib/starling
mkdir -p "$HOME" && cd "$HOME" || exit 1
{
    while :; do
        # One old log is kept, so that a server that keeps ending cannot fill the disk.
        [ "$(wc -c 2>/dev/null <log || echo 0)" -gt 4000000 ] && mv log log.old
        /bin/starling --all-in-one >>log 2>&1
        sleep 5
    done
} </dev/null >/dev/null 2>&1 &
