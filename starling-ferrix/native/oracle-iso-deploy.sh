#!/bin/bash
set -Eeuo pipefail
umask 077
cd ~/fx-stage-v2
unit=ferrix-starling
drop=ferrix-starling.service.d/zzzz-iso-v1.conf
trial=/run/systemd/system/$drop
final=/etc/systemd/system/$drop
log=/run/ferrix-starling/serial
sudo test ! -e "$trial"
sudo test ! -e "$final"
sudo test -f /etc/systemd/system/ferrix-starling.service.d/zzz-demand-v1.conf
sudo systemctl show "$unit" -p ExecStart --value |grep -qF '/opt/ferrix-starling/demand-launch.sh'
for service in "$unit" ferrix-edge starling-edge;do sudo systemctl is-active --quiet "$service";done
sudo install -d -m755 /run/systemd/system/ferrix-starling.service.d
rollback(){
    trap - ERR
    set -e
    echo 'Rolling back to the untouched demand-v1 disk'
    sudo systemctl stop starling-edge ferrix-edge
    sudo cp -p "$edge.pre-iso" "$edge"
    sudo restorecon "$edge"
    sudo systemctl stop "$unit"
    for f in "$trial" "$final";do
        if sudo test -f "$f";then sudo mv "$f" "$f.failed";fi
    done
    sudo systemctl daemon-reload
    sudo systemctl show "$unit" -p ExecStart --value |grep -qF '/opt/ferrix-starling/demand-launch.sh'
    sudo systemctl start "$unit"
    sudo systemctl is-active --quiet "$unit"
    sudo grep -q STARLING-LOGIN "$log"
    sudo systemctl start ferrix-edge starling-edge
    exit 1
}
edge=/usr/local/libexec/oracle-edge.py
echo "7d05b2c0690acc6890c6e8b74655e81fbde3a631ec159af807e1ae9a921b7671  $edge"|sudo sha256sum -c -
echo '5cb6ad892abf0c597be96ece61d63f0fcfd0e27ca86b1625b67da5c74173fdc1  oracle-edge.py'|sha256sum -c -
python3 -I oracle-edge-test.py
sudo test ! -e "$edge.pre-iso"
sudo cp -p "$edge" "$edge.pre-iso"
sudo install -m644 oracle-audit.py /opt/ferrix-starling/oracle-audit.py
sudo restorecon /opt/ferrix-starling/oracle-audit.py
sudo -u ferrixdemo python3 -I /opt/ferrix-starling/oracle-audit.py
trap rollback ERR
sudo systemctl stop starling-edge ferrix-edge
sudo systemctl stop "$unit"
test "$(systemctl show "$unit" -p MainPID --value)" = 0
sudo -u ferrixdemo python3 -I - <oracle-iso-copy.py
sudo sed 's/-monitor none/-S -monitor stdio/;s@-serial file:/run/ferrix-starling/serial@-serial none@' /opt/ferrix-starling/iso-launch.sh >rom-check.sh
printf 'info mtree\nquit\n'|sudo -u ferrixdemo timeout 15 bash -c "$(cat rom-check.sh)" |grep -F '0000000100000000-0000000103ffffff (prio 0, nv-rom)'
printf '%s\n' '[Service]' 'ExecStart=' 'ExecStart=/bin/bash /opt/ferrix-starling/iso-launch.sh' 'ExecStopPost=-/usr/bin/python3 -I /opt/ferrix-starling/oracle-audit.py' |sudo install -m644 /dev/stdin "$trial"
sudo systemctl daemon-reload
sudo systemctl start "$unit"
pid=$(systemctl show "$unit" -p MainPID --value)
sudo cat "/proc/$pid/cmdline"|tr '\0' '\n' >actual.args
test "$(grep -c 'iommu_platform=on' actual.args)" = 2
grep -q 'readonly=on,rom=on' actual.args
grep -q 'unarmed=on,addr=0x100000000' actual.args
sudo grep -q 'DEMAND detached=11724' "$log"
sudo grep -q 'STARLING-LOGIN' "$log"
for marker in '0 of them untranslated, 0 bypassing, 0 unresolved' '03.0 behind the VtD unit' '06.0 behind the VtD unit' 'DMA net translated' 'DMA disk translated domain=.* distinct' 'lode-stats received=';do
    sudo grep "$marker" "$log"|tail -1
done
before=$(sudo awk -F= '/DEMAND reads=/{n=$2}END{print n+0}' "$log")
echo "Read count before voice $before"
sudo openssl x509 -in starling-public.pem -outform PEM | sudo -u ferrixdemo /opt/ferrix-demo/venv/bin/python -I -u -c "$(cat oracle-voice.py)"
python3 -I oracle-iso-web.py
after=$(sudo awk -F= '/DEMAND reads=/{n=$2}END{print n+0}' "$log")
echo "Read count after voice $after"
test "$after" -gt "$before"
test "$(sudo grep -Ec 'channel retired|restart cooldown|DEMAND refused|app stopped|disk +stopped|STARLING-PANIC|DEMAND-TEST' "$log" || true)" = 0
sudo systemctl is-active --quiet "$unit"
sudo install -m644 "$trial" "$final"
sudo mv "$trial" "$trial.passed"
sudo systemctl daemon-reload
sudo systemctl show "$unit" -p ExecStart --value |grep -qF '/opt/ferrix-starling/iso-launch.sh'
sudo install -m644 oracle-edge.py "$edge"
sudo restorecon "$edge"
trap - ERR
sudo systemctl start ferrix-edge starling-edge
sleep 3
sudo systemctl is-active --quiet starling-edge
sudo systemctl is-active --quiet ferrix-edge
echo 'PASS Oracle isolation and demand paging'

