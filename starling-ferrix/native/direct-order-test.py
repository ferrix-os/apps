"""Exercise firmware ordering against simulated EFI and systemd state only."""
from pathlib import Path
import subprocess, tempfile

source = Path(__file__).with_name('direct-boot-order.sh').read_text()
assert source.count('test -b "$dev"') == 1
source = source.replace('test -b "$dev"', 'test "$dev" = "$expected"')
mock = r'''
expected=/dev/disk/by-id/scsi-360eb939f133549fc908595adb53bf5a3-part1
id(){ echo 0; }
uname(){ echo x86_64; }
readlink(){ echo "$expected"; }
blockdev(){ echo 133169152; }
systemctl(){ if [[ $1 == show ]]; then echo 0; else echo disabled; fi; }
lsblk(){ :; }
mktemp(){ echo "$PWD/esp"; }
mount(){ :; }
umount(){ :; }
rmdir(){ :; }
sha256sum(){ [[ $scenario != damaged ]]; }
efibootmgr(){
    if [[ "${1:-}" == -o ]]; then
        echo "$2" >> calls
        if [[ $scenario == mismatch && $2 == 0003,* ]]; then echo bad > order; else echo "$2" > order; fi
    fi
    echo "BootOrder: $(cat order)"
    echo "BootCurrent: 0005"
    echo "Boot0005* Oracle Linux"
    echo "Boot0003* FerrixDirect HD(1,GPT,d0280c09-d4a2-4cdf-afae-1a35858a9e61) File(Ferrix.efi)"
    if [[ $scenario == pending ]]; then echo "BootNext: 0002"; fi
}
'''
original = '0005,0002,0000,0001,0004'
native = '0003,' + original
for scenario, before, action, changes, success in [
    ('normal', original, 'inspect', [], True),
    ('normal', original, 'native', [native], True),
    ('normal', native, 'native', [], True),
    ('normal', native, 'recovery', [original], True),
    ('normal', '0001', 'native', [], False),
    ('damaged', original, 'native', [], False),
    ('pending', original, 'native', [], False),
    ('mismatch', original, 'native', [native, original], False),
]:
    with tempfile.TemporaryDirectory() as d:
        root = Path(d)
        (root/'esp').mkdir()
        (root/'order').write_text(before)
        (root/'calls').touch()
        p = subprocess.run(['bash','-s','--', action], input='scenario='+scenario+'\n'+mock+source,
                           cwd=d, text=True, capture_output=True)
        assert (p.returncode == 0) == success, (scenario, p.stderr)
        assert (root/'calls').read_text().splitlines() == changes, scenario
        assert (root/'order').read_text().strip() == (changes[-1] if changes else before)
print('PASS 8 simulated boot order cases')
