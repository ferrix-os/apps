#!/bin/sh
# Run by starling.service, as starling. What it says goes to the machine's log, but for
# its administrator's first password, which stays here.
umask 077
/bin/starling --all-in-one 2>&1 | while read -r line; do
    case $line in
    *[Pp]assword*) printf '%s\n' "$line" >>first-password ;;
    *) printf '%s\n' "$line" ;;
    esac
done
