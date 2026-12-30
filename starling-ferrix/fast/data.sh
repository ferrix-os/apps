#!/bin/sh
# Run as root by starling-data.service, before Starling.
home=/var/lib/starling
umask 022
mkdir -p "$home" || exit 1
# Images that made them as root under umask 077 left these shut to its account.
chmod 755 /var /var/lib || exit 1
chown -hR starling:starling "$home" && chmod 700 "$home"
