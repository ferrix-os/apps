//! Network adapter for boot only. No listener or HTTP dispatcher runs here.
use super::{Wire,Net,Plan,Read,now,idle,ReadError,Error,RANDOM,Kernel,lift_calls};
use ferrix_oci_boot::{Client,Network,Stream,Res,AUTH,VAULT,META,retrieve};
use ferrgate_proto::Endpoint;
use ferrgate_keyproto::KeyChannel;
use alloc::{format,vec};
use super::Lease;
use ferrix_netring::batch::Batch;

fn endpoint(ip:[u8;4],port:u16)->Endpoint{
 let mut address=[0;16];
 address[..4].copy_from_slice(&ip);
 Endpoint{address,v6:false,port}
}
fn dest(host:&str,attempt:usize)->Res<Endpoint>{
 #[cfg(feature="mock-vault")]
 {let _=attempt;return Ok(endpoint([10,0,0,1],match host{META=>36081,AUTH=>36082,VAULT=>36083,_=>return Err(70)}))}
 #[cfg(not(feature="mock-vault"))]
 match host {
 META=>Ok(endpoint([169,254,169,254],80)),
 AUTH=>{let [a,b]=[[0,145],[4,185],[2,225],[4,201],[0,213],[2,144]][attempt%6];Ok(endpoint([130,61,a,b],443))},
 VAULT=>Ok(endpoint([130,61,[2,0,4][attempt%3], if attempt%3==0{224}else{226}],443)),
 _=>Err(70)
 }
}
struct Boot<'a>{wire:&'a Wire,net:Net,packets:Batch,attempt:usize}
struct Tcp<'b,'a>{boot:&'b mut Boot<'a>,id:u32,end:u64,keep:bool}
impl Drop for Tcp<'_, '_>{fn drop(&mut self){if !self.keep{self.boot.net.close(self.id)}}}
fn ms()->u64{now()/1_000_000}
impl Boot<'_>{
 fn pump(&mut self,end:u64)->Res<()>{
 let t=ms();
 if t>=end{return Err(71)}
 let b=&mut self.packets;
 for _ in 0..8{
 match self.wire.read(b.buffer(),&mut []){
 Ok(x) if x.bytes==8 || (x.bytes==20&&b.buffer().starts_with(b"FGD2"))=>{},
 Ok(x) if b.decode(x.bytes)=>while let Some(f)=b.take_frame(){self.net.frame_in(f,t)},
 Err(ReadError::Failed(Error::ShouldWait))=>break,
 _=>return Err(72),
 }
 }
 if self.net.poll_at().is_some_and(|d|d<=t){self.net.on_timer(t)}
 b.clear();
 while !b.full(){if self.net.frame_into(t,|len|b.reserve(len)).ok_or(73u16)?==0{break}}
 if b.count()!=0{match self.wire.write(b.bytes()){
 Ok(())|Err(Error::ShouldWait)=>{},_=>return Err(74)
 }}
 Ok(())
 }
}
impl Stream for Tcp<'_, '_>{
 fn send(&mut self,mut data:&[u8])->Res<()>{
 while !data.is_empty(){
 self.boot.pump(self.end)?;
 let n=self.boot.net.write(self.id,data,ms()).ok_or(75u16)?;
 if n==0{idle(self.boot.wire,1_000_000)}
 data=&data[n..];
 }
 self.boot.pump(self.end)
 }
 fn recv(&mut self,data:&mut[u8])->Res<usize>{
 loop{
 self.boot.pump(self.end)?;
 match self.boot.net.read(self.id,data){
 Read::Empty=>idle(self.boot.wire,2_000_000),
 Read::Bytes(n)=>return Ok(n),
 _=>return Err(76)
 }
 }
 }
}
impl<'a> Network for Boot<'a>{
 type Connection<'b>=Tcp<'b,'a> where Self:'b;
 fn open(&mut self,h:&'static str)->Res<Tcp<'_,'a>>{
 let addr=dest(h,self.attempt)?;
 let id=self.net.connect(addr,ms()).map_err(|_|77u16)?;
 let end=ms()+7000;
 loop{
 self.pump(end)?;
 if let Some((i,ready))=self.net.connected(){
 if i!=id||ready.is_none(){return Err(78)}
 return Ok(Tcp{boot:self,id,end:ms()+14000,keep:false})
 }
 idle(self.wire,2_000_000)
 }
 }
 fn clock(&self)->u64{lift_calls::clock_read(Kernel,1).unwrap_or_default()}
 fn random(&self)->&'static dyn ferrgate_crypto::Random{&RANDOM}
}
pub fn activate(wire:&Wire,report:&Wire,mac:[u8;6],keys:&dyn KeyChannel)->Res<()>{
 let client=Client::new(&RANDOM,lift_calls::clock_read(Kernel,1).map_err(|_|79u16)?)?;
 for attempt in 0..6{
 let mut seed=[0;8];lift_calls::random_fill(Kernel,&mut seed).map_err(|_|80u16)?;
 let plan=Plan{mac,mtu:1500,steered:vec![],steered_udp:vec![],listeners:vec![],
 upstreams:vec![dest(META,attempt)?,dest(AUTH,attempt)?,dest(VAULT,attempt)?]};
 let mut net=Net::new(plan,u64::from_ne_bytes(seed)).map_err(|_|81u16)?;
 let lease=include!(concat!(env!("OUT_DIR"),"/address.rs"));
 net.lease(lease);
 let mut boot=Boot{wire,net,packets:Batch::default(),attempt};
 let mut stage=0;
 match retrieve(&mut boot,&client,|s|stage=s){
 Ok(key)=>{
 let reply=keys.call(&*key).map_err(|_|82u16)?;
 if reply.as_slice()!=[1]{return Err(83)}
 let _=report.write(b"OCI-VAULT-READY");
 return Ok(())
 }
 Err(code)=>{let _=report.write(format!("OCI failed stage={stage} code={code}").as_bytes());}
 }
 for _ in 0..50{boot.pump(ms()+1000)?;idle(wire,20_000_000)}
 }
 Err(84)
}
