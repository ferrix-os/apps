#!/bin/bash
set -euo pipefail
cd "$W"
# Keep the boot-envelope build separate from the HSM-only web binary.
sed -e 's,vault-build.py,hsm-build.py,' -e 's,deploy/oci,deploy/hsm,' -e 's,\$V/native,\$V/native,' -e 's,\$W/direct-public.pem,\$V/live/chain.pem,' -e 's,\$W/direct-study/release/spki.der,\$V/live/spki.der,' vault-build.sh >oci-boot/build-hsm.sh
sed -i 's/cp test-ca.der/cp hsm-ca.der/' oci-boot/build-hsm.sh
if [[ "$1" == live ]];then
    sed -i 's,\$WEB/site,\$V/live/hsm-site,' oci-boot/build-hsm.sh
fi
bash oci-boot/build-hsm.sh "$1"
