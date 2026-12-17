//! Dedicated polling VirtIO SCSI data LUN for the Oracle demo.
//! One command at a time, fixed 512-byte I/O, no client-provided CDBs.
#![no_std]
#![no_main]
use ferrix_driver::{dma::Dma,virtio};
use ferrix_virtio_blk as _;
use ferrix_blkserve as _;
use ferrix_rt::native::handle::OwnedHandle;
use ferrix_rt::{Bootstrap,Kernel};
use ferrix_virtio::{DeviceConfig,pci::{self,CommonConfig}};
use core::sync::atomic::{fence,Ordering};
ferrix_rt::entry!(main);
type Device=virtio::Device<virtio::Block>;
enum Op {Read,Write,Flush,Capacity,CachePage}
struct Scsi {
    dev:Device,
    mem:Dma,
    seq:u16,
    notify:u16,
    tag:u64,
    force_unit_access:bool,
}
const RESP:usize=512;
const PAYLOAD:usize=1024;
const Q:u16=2;
const N:u16=8;
// The only allowed address is the dedicated data target. The OS is target zero.
const TARGET:u8=1;
const LUN:u8=1;
fn put(m:&mut Dma,at:usize,data:&[u8]){
    for (i,b) in data.iter().enumerate(){m.write_u8(at+i,*b);}
}
fn word(m:&Dma,at:usize)->u32{
    u32::from(m.read_u16(at))|(u32::from(m.read_u16(at+2))<<16)
}
fn desc(m:&mut Dma,i:usize,offset:u64,len:u32,flags:u16){
    let base=m.device_pages()[0]+offset;
    put(m,16*i,&base.to_le_bytes());
    put(m,16*i+8,&len.to_le_bytes());
    m.write_u16(16*i+12,flags);
    m.write_u16(16*i+14,(i+1) as u16);
}
impl Scsi {
    fn start(&mut self)->Result<(),i32>{
        let d=&mut self.dev;
        let _=pci::negotiate(d,pci::FEATURE_VERSION_1,pci::FEATURE_VERSION_1,100000).map_err(|_|70)?;
        if d.config_len()<36 || d.config_read32(0)==0 || d.config_read32(20)!=96 || d.config_read32(24)!=32 {return Err(71)}
        let base=self.mem.device_pages()[0];
        put(&mut self.mem,0,&[0;1536]);
        self.mem.write_u16(128,1);
        let addresses=pci::QueueAddresses{descriptors:base,driver:base+128,device:base+192};
        self.notify=pci::activate_queue(d,Q,N,addresses,pci::NO_VECTOR).map_err(|_|72)?.notify_off;
        pci::driver_ok(d).map_err(|_|73)?;
        Ok(())
    }
    fn issue(&mut self,op:Op,sector:u64,b:&mut [u8;512])->Result<(),i32>{
        // Only a verified write-through LUN with FUA can omit SYNCHRONIZE
        // CACHE. Commands are serialized and every write then waits for FUA.
        if self.force_unit_access && matches!(op,Op::Flush){return Ok(())}
        let read=matches!(op,Op::Read|Op::Capacity|Op::CachePage);
        let write=matches!(op,Op::Write);
        let len=match op{Op::Capacity=>8,Op::CachePage=>24,Op::Flush=>0,_=>512};
        let m=&mut self.mem;
        let mut req=[0u8;51];
        req[..4].copy_from_slice(&[1,TARGET,0x40,LUN]);
        self.tag=self.tag.checked_add(1).ok_or(74)?;
        req[8..16].copy_from_slice(&self.tag.to_le_bytes());
        req[19]=match op{Op::Capacity=>0x25,Op::Read=>0x28,Op::Write=>0x2a,Op::Flush=>0x35,Op::CachePage=>0x1a};
        if matches!(op,Op::CachePage){
            // MODE SENSE(6), disable block descriptors, current caching page.
            req[20]=8;
            req[21]=8;
            req[23]=24;
        }
        if write && self.force_unit_access {req[20]=8;}
        if write||matches!(op,Op::Read){
            if !(FIRST..FIRST+LENGTH).contains(&sector) || (write && sector<FIRST+8){return Err(75)}
            req[21..25].copy_from_slice(&u32::try_from(sector).map_err(|_|75)?.to_be_bytes());
            req[27]=1;
        }
        put(m,320,&req);
        put(m,RESP,&[0xff;108]);
        desc(m,0,320,51,1);
        if write {
            put(m,PAYLOAD,b);
            desc(m,1,1024,512,1);
            desc(m,2,512,108,2);
        }else{
            desc(m,1,512,108,if read{3}else{2});
            if read{desc(m,2,1024,len,2);}
        }
        let slot=usize::from(self.seq%N);
        m.write_u16(132+slot*2,0);
        self.seq=self.seq.wrapping_add(1);
        fence(Ordering::Release);
        m.write_u16(130,self.seq);
        fence(Ordering::SeqCst);
        self.dev.notify(Q,self.notify);
        let end=lift_calls::clock_read(Kernel,0).map_err(|_|76)?.saturating_add(5_000_000_000);
        while m.read_u16(194)!=self.seq{
            if lift_calls::clock_read(Kernel,0).map_err(|_|76)? >= end{return Err(77)}
            let _=lift_calls::thread_yield(Kernel);
        }
        fence(Ordering::Acquire);
        if word(m,196+slot*8)!=0 || self.dev.read8(pci::DEVICE_STATUS)&0xc0!=0 {return Err(78)}
        let used=word(m,200+slot*8);
        if used<108 || m.read_u8(RESP+11)!=0{return Err(79)}
        if m.read_u8(RESP+10)!=0{
            // Fixed-format current CHECK CONDITION, ILLEGAL REQUEST,
            // INVALID COMMAND OPERATION CODE (05/20/00) only.
            if matches!(op,Op::Flush) && m.read_u8(RESP+10)==2
                && (14..=96).contains(&word(m,RESP)) && m.read_u8(RESP+12)&0x7f==0x70
                && m.read_u8(RESP+19)>=6 && m.read_u8(RESP+14)&15==5
                && m.read_u8(RESP+24)==0x20 && m.read_u8(RESP+25)==0 {return Err(85)}
            if matches!(op,Op::Capacity) && m.read_u8(RESP+10)==2 && (14..=96).contains(&word(m,RESP)) && m.read_u8(RESP+14)&15==6{return Err(80)}
            return Err(81)
        }
        if word(m,RESP)!=0 || word(m,RESP+4)!=0 || (used!=108+len && !(write && used==108)){return Err(82)}
        if read{for (i,v) in b.iter_mut().take(len as usize).enumerate(){*v=m.read_u8(PAYLOAD+i);}}
        Ok(())
    }
}
use ferrix_rt::native::{
    Handle, Object, Signals, Deadline, channel::Channel, device::Device as Peripheral,
    port, lift_calls,
};
use ferrix_driver::Bind;
use ferrix_blkring::control::{Start, Block};

const FIRST: u64 = 262144;
const LENGTH: u64 = 1048576;
const SECTORS: u64 = LENGTH - 8;
type Link = Channel<Kernel>;

fn take(link:&Link, tag:&[u8]) -> Result<OwnedHandle<Kernel>,i32> {
    let _=link.wait_one(Signals::READABLE | Signals::PEER_CLOSED,Deadline::Never).map_err(|_|40)?;
    let mut b=[0u8;8];
    let mut h=[Handle::INVALID];
    let m=link.read(&mut b,&mut h).map_err(|_|41)?;
    if m.handles!=1 || b.get(..m.bytes)!=Some(tag){return Err(42)}
    Ok(OwnedHandle::from_raw(Kernel,h[0]))
}
fn main(bootstrap: Bootstrap) -> i32 {
    serve(bootstrap).err().unwrap_or(0)
}
fn serve(bootstrap:Bootstrap)->Result<(),i32>{
    let boot=bootstrap.ok_or(43)?;
    let dev=Peripheral::from_owned(take(&boot,b"FX-BLK01")?);
    let i=dev.info().map_err(|_|44)?;
    if i.location!=0x20 || i.vendor_id!=0x1af4 || !matches!(i.device_id,0x1004|0x1048)
        || i.virtio!=1 || i.vectors!=0 {return Err(45)}
    macro_rules! field {
        ($f:ident)=>{ Block{phys:i.$f.phys,offset:i.$f.offset,length:i.$f.length} }
    }
    let start=Start{
        common:field!(common),notify:field!(notify),isr:field!(isr),device:field!(device),
        notify_off_multiplier:i.notify_off_multiplier,msix_table_size:0,
        pci_device_id:i.device_id,location:i.location,name:*b"fxstore\0",
        pci_subsystem_vendor_id:i.subsystem_vendor_id,pci_subsystem_id:i.subsystem_id,
    };
    let p=port::create(Kernel).map_err(|_|46)?;
    let device=Device::bind(dev,&start,&p,1).map_err(|_|47)?;
    let mem=device.dma(1).map_err(|_|48)?;
    let mut disk=Scsi{dev:device,mem,seq:0,tag:0,notify:0,force_unit_access:false};
    let result=disk.start().and_then(|()|run_disk(&mut disk,&boot));
    if pci::reset(&mut disk.dev,100000).is_ok() && let Some(stop)=disk.dev.stopped(){
        disk.mem.free(&stop);
    }else{
        core::mem::forget(disk);
        return Err(89)
    }
    result
}
fn run_disk(disk:&mut Scsi,boot:&Link)->Result<(),i32>{
    let mut b=[0u8;512];
    let mut capacity=disk.issue(Op::Capacity,0,&mut b);
    for _ in 0..3{
        if capacity!=Err(80){break}
        capacity=disk.issue(Op::Capacity,0,&mut b);
    }
    capacity?;
    let last=u32::from_be_bytes(b[0..4].try_into().map_err(|_|83)?);
    if u64::from(last)+1!=104857600 || b[4..8]!=512u32.to_be_bytes(){return Err(83)}
    disk.issue(Op::Read,FIRST,&mut b)?;
    if &b[..16]!=b"FERRIX-STAR-0001" || b[16..20]!=(FIRST as u32).to_le_bytes() || b[20..24]!=(LENGTH as u32).to_le_bytes() || &b[24..56]!=include_bytes!("direct-volume.id") || b[56..].iter().any(|&v|v!=0){return Err(84)}
    match disk.issue(Op::Flush,0,&mut b){
        Err(85)=>{
            disk.issue(Op::CachePage,0,&mut b)?;
            // Exactly one 20-byte caching page, writable, DPOFUA, WCE clear.
            if b[0]!=23 || b[1]!=0 || b[2]&0x90!=0x10 || b[3]!=0
                || b[4]&0x7f!=8 || b[5]!=18 || b[6]&4!=0 {return Err(86)}
            disk.force_unit_access=true;
        }
        other=>other?,
    }
    loop{
        let link=Channel::from_owned(take(boot,b"FX-DB002")?);
        session(disk,&link)?;
        disk.issue(Op::Flush,0,&mut b)?;
    }
}
fn extent(b:&[u8],offset:usize)->u64{u64::from(u32::from_le_bytes([b[offset],b[offset+1],b[offset+2],b[offset+3]]))}
fn session(disk:&mut Scsi,link:&Link)->Result<(),i32>{
    let mut sector_data=[0u8;512];
    let mut b=[0u8;517];
    while let Ok(signals)=link.wait_one(Signals::READABLE|Signals::PEER_CLOSED,Deadline::Never) {
        if !signals.intersects(Signals::READABLE){break}
        let Ok(m)=link.read(&mut b,&mut []) else {break};
        let sector=extent(&b,1);
        let response=match (b[0],m.bytes) {
            (1,5) if sector<SECTORS=>{
                disk.issue(Op::Read,FIRST+8+sector,&mut sector_data)?;
                b[1..513].copy_from_slice(&sector_data);
                b[0]=0;
                513
            }
            (2,517) if sector<SECTORS=>{
                sector_data.copy_from_slice(&b[5..]);
                disk.issue(Op::Write,FIRST+8+sector,&mut sector_data)?;
                b[0]=0;
                1
            }
            (3,5) if sector==0=>{
                disk.issue(Op::Flush,0,&mut sector_data)?;
                b[0]=0;
                1
            }
            _=>{b[0]=1;1}
        };
        if link.write(&b[..response]).is_err(){break}
    }
    Ok(())
}
