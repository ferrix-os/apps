use ferrix_oci_boot::*;
use std::io::{Read,Write};
use std::net::TcpStream;
use std::time::{SystemTime,UNIX_EPOCH,Duration};
#[derive(Debug)]
struct Os;
impl ferrgate_crypto::Random for Os {
 fn fill(&self,b:&mut [u8])->Result<(),ferrgate_crypto::RandomFailed>{
 std::fs::File::open("/dev/urandom").and_then(|mut f|f.read_exact(b)).map_err(|_|ferrgate_crypto::RandomFailed)
 }
}
struct Socket(TcpStream);
impl Stream for Socket{
 fn send(&mut self,b:&[u8])->Res<()>{self.0.write_all(b).map_err(|_|91)}
 fn recv(&mut self,b:&mut[u8])->Res<usize>{self.0.read(b).map_err(|_|92)}
}
impl Network for Os{
 type Connection<'a>=Socket;
 fn open(&mut self,h:&'static str)->Res<Socket>{
 let s=TcpStream::connect((h,if h==META{80}else{443})).map_err(|_|93u16)?;
 s.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
 Ok(Socket(s))
 }
 fn clock(&self)->u64{SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()}
 fn random(&self)->&'static dyn ferrgate_crypto::Random{&Os}
}
fn main(){
 let c=Client::new(&Os,Os.clock()).unwrap();
 if let Some(action)=std::env::args().nth(1){
     use std::io::IsTerminal;
     assert!(action=="verify" || action=="wrap-pipe");
     let key=retrieve(&mut Os,&c,|phase|eprintln!("OCI stage {phase}")).unwrap();
     eprintln!("Verified Vault response");
     if action=="wrap-pipe"{
         // Dedicated installer consumes this through a pinned SSH pipe.
         assert!(!std::io::stdout().is_terminal());
         let mut nonce=[0u8;32];
         std::io::stdin().read_exact(&mut nonce).unwrap();
         assert!(nonce.iter().any(|b|*b!=0));
         std::io::stdout().write_all(&*key).unwrap();
     }
     return
 }
 for h in [AUTH,VAULT]{
 let mut s=Os.open(h).unwrap();
 let r=c.exchange(&mut s,h,format!("GET / HTTP/1.1\r\nHost: {h}\r\nConnection: close\r\n\r\n").as_bytes());
 println!("{h} {:?}",r.map(|b|b.len()));
 }
}
