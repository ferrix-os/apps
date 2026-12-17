from pathlib import Path
import os
w=Path(os.environ['W'])
d=Path(os.environ['FX'])
assert d.resolve()==w/'direct-study/fx'
src=w/'server-volume/fx'
def patch(file,*changes):
    p=d/file
    s=(p if file.endswith('appliance.rs') else src/file).read_text()
    for a,b in changes:
        assert a in s,(a,file)
        s=s.replace(a,b)
    p.write_text(s)
k='src/kernel/src/'
patch(k+'arch/bios.rs',('&& view.raw().uefi_system_table == 0\n        && view.flag("ferrix.web")','''&& view.raw().uefi_system_table != 0
        && option_env!("FERRIX_DIRECT")==Some("oracle-demo")
        && view.flag("ferrix.oracle") && !view.flag("ferrix.translated")
        && view.flag("ferrix.web")'''),('confirmed_no_mcfg()','confirmed_no_mcfg() && fw.acpi().find(*b"DMAR").is_err() && fw.acpi().find(*b"IVRS").is_err()'))
patch(k+'arch/x86_64/diagnostic/web.rs', ('0, 0, 6, 0','0, 0, 4, 0'),('0x1001 | 0x1042','0x1004 | 0x1048'),('0x1001_1af4 | 0x1042_1af4','0x1004_1af4 | 0x1048_1af4'),('Some(virtio::TYPE_BLOCK)','Some(8)'),('for slot in [3,4]','for slot in [3]'))
patch(k+'discovery/appliance.rs',('0x1001|0x1042','0x1004|0x1048'),('requester_id()==0x30','requester_id()==0x20'),('    next_interest: u64,','    next_lode_stats: u64,\n    next_interest: u64,'),('                Ok(msg) if msg.bytes.as_slice() == b"FX-WARN1"', '''                Ok(msg) if msg.bytes.len()==88 && msg.bytes.starts_with(b"FX-STAT1") => {
                    if now>=self.next_lode_stats{
                        self.next_lode_stats=now.saturating_add(900_000_000);
                        let n=|i:usize|u64::from_le_bytes(msg.bytes[i..i+8].try_into().unwrap_or_default());
                        crate::println!("  lode-stats received={} dropped={} clipped={}",n(8),n(40),n(80));
                    }
                }
                Ok(msg) if msg.bytes.as_slice() == b"FX-WARN1"'''))
patch('src/user/system/native/driver/src/virtio.rs',('0x1042','0x1048'),('0x1001','0x1004'),('start.location==0x30','start.location==0x20'))
b='src/user/system/native/drivers/block/virtio-blk/'
patch(b+'Cargo.toml',('[dependencies]','[dependencies]\nferrix-virtio.workspace = true'))
patch('Cargo.lock',('name = "ferrix-blk"','name = "ferrix-blk"'))
lock=d/'Cargo.lock'
s=lock.read_text()
a=s.index(' "ferrix-virtio-blk",',s.index('name = "ferrix-blk"'))
lock.write_text(s[:a]+' "ferrix-virtio",\n'+s[a:])
(d/b/'src/main.rs').write_text(Path('direct-scsi.rs').read_text())
(d/b/'src/direct-volume.id').write_bytes((w/'direct-study/volume.id').read_bytes())

p=d/k/'arch/x86_64/diagnostic/web.rs'
s=p.read_text()
s=s.replace('let transport = nic_transport(a)?;', 'crate::println!("  DIRECT pci id {:x}",id.device);let transport = nic_transport(a)?;')
s=s.replace('let off = COMMAND_INTERRUPT_DISABLE;', 'crate::println!("  DIRECT bars {:x?}",bars);let off = COMMAND_INTERRUPT_DISABLE;')
s=s.replace('if address < 0x4000_0000', 'crate::println!("  DIRECT addr={:x} size={:x} reserved={}",address,region.size,reserved.overlaps(address,region.size));if address < 0x4000_0000')
p.write_text(s.replace("VirtIO block, polling","VirtIO SCSI, polling"))
p=d/k/'discovery/pci.rs'
p.write_text((src/k/'discovery/pci.rs').read_text().replace('VirtIO block, polling','VirtIO SCSI, polling'))

p=d/k/'discovery/appliance.rs'
s=p.read_text()
s=s.replace('fn report(now:', '''static DIRECT_ACTIVE:core::sync::atomic::AtomicBool=core::sync::atomic::AtomicBool::new(false);
fn report(now:''')
s=s.replace('            crate::println!(\n                "  web      {}",','''            if msg.bytes.starts_with(b"TLS-READY demo.ferrix-os.org:443"){
                DIRECT_ACTIVE.store(true,core::sync::atomic::Ordering::Release);
            }
            crate::println!(
                "  web      {}",''')
s=s.replace('    let mut report_at = 0u64;', '''    let deadline=crate::timer::now_nanos().saturating_add(600_000_000_000);
    let mut report_at = 0u64;''')
s=s.replace('        let maintenance = now >= check_at;', '''        if now>=deadline && !DIRECT_ACTIVE.load(core::sync::atomic::Ordering::Acquire){
            crate::println!("  DIRECT activation timed out");
            crate::arch::reset();
        }
        let maintenance = now >= check_at;''')
s=s.replace('        crate::println!("FERRIX-WEB-STOPPED {reason}");','''        crate::println!("FERRIX-WEB-STOPPED {reason}");
        if !DIRECT_ACTIVE.load(core::sync::atomic::Ordering::Acquire){crate::arch::reset();}''')
assert 'DIRECT_ACTIVE.store' in s
p.write_text(s)

