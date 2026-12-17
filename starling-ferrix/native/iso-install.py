"""Specialize the disposable appliance for translated PCIe devices only."""
import os
from pathlib import Path
w=Path(os.environ['W'])
d=Path(os.environ['FX'])
assert d.resolve()==w/'iso-study/fx'
src=w/'server-volume/fx'
def patch(file,*changes):
    p=d/file
    s=(p if file.endswith('appliance.rs') else src/file).read_text()
    for a,b in changes:
        assert a in s,(a,file)
        s=s.replace(a,b)
    p.write_text(s)
k='src/kernel/src/'
for name in ['main.rs','multiboot.rs']:
    patch('src/boot/common/bios/'+name,('ferrix.web ferrix.unisolated','ferrix.web ferrix.translated'))
patch(k+'arch/bios.rs',('&& view.flag("ferrix.unisolated")','&& view.flag("ferrix.translated") && !view.flag("ferrix.unisolated") && option_env!("FERRIX_STARLING_STORE")==Some("1")'),('fw.acpi().confirmed_no_mcfg()','fw.acpi().mcfg().is_ok() && fw.acpi().dmar().is_ok()'))
patch(k+'main.rs',('arch::bios::web_requested(view) && devmgr::unisolated_allowed()', 'arch::bios::web_requested(view) && !devmgr::unisolated_allowed()'))
patch(k+'discovery/appliance.rs',('p.config_phys.is_none()', 'p.config_phys.is_some()'),('0x1000 | 0x1041','0x1041'),('0x1001|0x1042','0x1042'),('bind_domain(super::devmgr::unisolated_allowed())','bind_domain(false)'),('let start = || {','''if !node.domain_made().is_some_and(|d|d.translated()){return Err("disk untranslated");}
        let disk_id=node.domain_made().ok_or("disk domain")?.id();
        let net_id=device::devices().iter().find(|n|matches!(n.location(), Location::Pci(a) if a.requester_id()==0x18 && a.segment()==0)).and_then(|n|n.domain_made()).ok_or("net domain")?.id();
        if net_id==disk_id{return Err("shared DMA domain");}
        crate::println!("  DMA disk translated domain={} net={} distinct",disk_id,net_id);
        let start = || {'''),('    if !crate::random::ready_for_signing()', '''    if !nic.domain_made().is_some_and(|d|d.translated()){return Err("net untranslated");}
    crate::println!("  DMA net translated");
    if !crate::random::ready_for_signing()'''))

patch('src/lib/drivers/virtio/src/pci.rs',('let required = required | FEATURE_VERSION_1;', 'let required = required | FEATURE_VERSION_1 | FEATURE_ACCESS_PLATFORM;'))
patch(k+'discovery/appliance.rs',('    next_interest: u64,','    next_lode_stats: u64,\n    next_interest: u64,'),('                Ok(msg) if msg.bytes.as_slice() == b"FX-WARN1"', '''                Ok(msg) if msg.bytes.len() == 88 && msg.bytes.starts_with(b"FX-STAT1") => {
                    if now >= self.next_lode_stats {
                        self.next_lode_stats = now.saturating_add(900_000_000);
                        let n=|i:usize|u64::from_le_bytes(msg.bytes[i..i+8].try_into().unwrap_or_default());
                        crate::println!("  lode-stats received={} dropped={} clipped={}",n(8),n(40),n(80));
                    }
                }
                Ok(msg) if msg.bytes.as_slice() == b"FX-WARN1"'''))
# Reuse the existing sealed-image fault and quota paths, replacing only PIO.
script=Path('demand-install.py').read_text().replace('demand-study','iso-study').split("for name in ['arch/x86_64/mod.rs'")[0]
exec(script, {})
v=d/k/'user/vmo.rs'
v.write_text(v.read_text().split('    // Private QEMU i440fx')[0]+Path('iso-pages.rs').read_text())
patch('src/lib/platform/acpi/src/lib.rs', ('    /// The first table with this signature.', '''    /// Fixed Q35 appliance. Refuse ambiguous or corrupt firmware tables.
    pub fn appliance_image(&self)->bool {
        let Ok(root)=self.root() else{return false};
        if !root.table().checksum_valid() || !root.table().body().len().is_multiple_of(root.kind().entry_width()){return false;}
        let mut counts=[0usize;3];
        for addr in root.entries(){
            let Ok(t)=read_table(self.tables,addr) else{return false};
            if !t.checksum_valid(){return false;}
            match &t.signature(){
                b"NFIT"=>counts[0]+=1,
                b"MCFG"=>counts[1]+=1,
                b"DMAR"=>counts[2]+=1,
                _=>{}
            }
        }
        // Pin the entire NFIT body including PMEM GUID, SPA at 4 GiB,
        // length 64 MiB, one unarmed region, zero offsets and no label.
        const IMAGE:&[u8]=&[0x00,0x00,0x00,0x00,0x00,0x00,0x38,0x00,0x02,0x00,0x03,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x79,0xd3,0xf0,0x66,0xf3,0xb4,0x74,0x40,0xac,0x43,0x0d,0x33,0x18,0xb7,0x8c,0xdb,0x00,0x00,0x00,0x00,0x01,0x00,0x00,0x00,0x00,0x00,0x00,0x04,0x00,0x00,0x00,0x00,0x08,0x80,0x00,0x00,0x00,0x00,0x00,0x00,0x01,0x00,0x30,0x00,0x01,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x02,0x00,0x03,0x00,0x00,0x00,0x00,0x04,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x01,0x00,0x08,0x00,0x00,0x00,0x04,0x00,0x50,0x00,0x03,0x00,0x86,0x80,0x01,0x00,0x01,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x56,0x34,0x12,0x00,0x01,0x03,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00,0x00];
        counts==[1,1,1] && self.find(*b"NFIT").is_ok_and(|t|t.body()==IMAGE)
        && self.mcfg().is_ok_and(|m|m.table().body().len()==24 && m.entries().all(|e|e.base_address<=0xf0000000))
        && self.dmar().is_ok_and(|d|d.table().body().get(12..16).is_some_and(|h|h[0..2]==[0,0] && usize::from(u16::from_le_bytes([h[2],h[3]]))+12==d.table().body().len()) && d.structures().count()==1 && d.structures().all(|s|matches!(s,dmar::Structure::Drhd(u) if u.segment==0 && u.register_base==0xfed90000)))
    }
    /// The first table with this signature.'''))
p=d/k/'arch/bios.rs'
p.write_text(p.read_text().replace('fw.acpi().mcfg().is_ok() && fw.acpi().dmar().is_ok()', 'fw.acpi().appliance_image() && view.regions().iter().all(|r| r.base>=0x104000000 || r.base.checked_add(r.len).is_some_and(|end|end<=0x100000000))'))
p=d/k/'vmap.rs'
p.write_text((src/k/'vmap.rs').read_text()+'''
pub(crate) fn image_window()->Result<u64,VmapError>{
    let base=0x100000000u64;
    let span=64u64<<20;
    if mm::overlaps_image(base,span) || crate::device::devices().iter().any(|d| d.apertures().iter().any(|a| a.phys()<base+span && a.phys().saturating_add(a.len())>base)) ||
       (base..base+span).step_by(4096).any(|p|mm::translate(mm::direct_map(p)).is_some()){
        return Err(VmapError::KernelImage(base));
    }
    let flags=MapFlags::KERNEL_RODATA;
    let m=reserve(span,vma_flags(flags),Kind::Device{phys:base})?;
    if let Err(e)=mm::map_kernel(m.base,base,span,flags){
        unmap_installed(m.base,base,span);
        let _=release(m.base);
        return Err(VmapError::MapFailed(e));
    }
    Ok(m.base)
}
''')
