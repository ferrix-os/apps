//! Instance identity, boot envelopes and HSM signing over Ferrix transport.
//! No redirects, configurable URLs, general-purpose credential API or logging.
#![no_std]
#![forbid(unsafe_code)]
extern crate alloc;
use alloc::{format, string::String, vec, vec::Vec, sync::Arc};
use core::{sync::atomic::{AtomicU64,Ordering},time::Duration};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use ferrgate_crypto::Random;
use rand_chacha::{ChaCha20Rng,rand_core::SeedableRng};
use rsa::{RsaPrivateKey,RsaPublicKey,Pkcs1v15Sign,Pss,pkcs1::{DecodeRsaPublicKey,DecodeRsaPrivateKey},pkcs8::{DecodePrivateKey,EncodePublicKey},traits::PublicKeyParts};
use rustls::{ClientConfig,RootCertStore,SignatureScheme,crypto::WebPkiSupportedAlgorithms,client::UnbufferedClientConnection,unbuffered::ConnectionState as State,pki_types::{AlgorithmIdentifier,InvalidSignature,SignatureVerificationAlgorithm,alg_id,UnixTime}};
use sha2::{Digest,Sha256};
use zeroize::{Zeroizing as Z,Zeroize};
pub const AUTH:&str="auth.eu-frankfurt-1.oraclecloud.com";
pub const VAULT:&str="secrets.vaults.eu-frankfurt-1.oci.oraclecloud.com";
pub const META:&str="169.254.169.254";
pub const ID:&str="ocid1.vaultsecret.oc1.eu-frankfurt-1.amaaaaaaib5miuyalqkn6l6rqitj4ptzgouthdcbydmd6onwmeubh6fujwyq";
pub type Res<T> = Result<T,u16>;
const MAX:usize=65536;
pub trait Stream{
 fn send(&mut self,data:&[u8])->Res<()>;
 fn recv(&mut self,buf:&mut[u8])->Res<usize>;
}
pub trait Network{
 type Connection<'a>:Stream where Self:'a;
 fn open(&mut self,host:&'static str)->Res<Self::Connection<'_>>;
 fn clock(&self)->u64;
 fn random(&self)->&'static dyn Random;
}
/// The wall clock certificates are judged by, set before each use.
#[derive(Debug)]
struct Clock(AtomicU64);
impl Clock{
 fn set(&self,now:u64)->Res<()>{
 if now<1796083200{return Err(10)}
 self.0.store(now,Ordering::Relaxed);
 Ok(())
 }
}
impl rustls::time_provider::TimeProvider for Clock{
 fn current_time(&self)->Option<UnixTime>{Some(UnixTime::since_unix_epoch(Duration::from_secs(self.0.load(Ordering::Relaxed))))}
}
#[derive(Debug)]
struct Verify(bool);
impl SignatureVerificationAlgorithm for Verify{
 fn public_key_alg_id(&self)->AlgorithmIdentifier{alg_id::RSA_ENCRYPTION}
 fn signature_alg_id(&self)->AlgorithmIdentifier{if self.0{alg_id::RSA_PSS_SHA256}else{alg_id::RSA_PKCS1_SHA256}}
 fn verify_signature(&self,k:&[u8],m:&[u8],s:&[u8])->Result<(),InvalidSignature>{
 let key=RsaPublicKey::from_pkcs1_der(k).map_err(|_|InvalidSignature)?;
 if !(2048..=4096).contains(&key.n().bits()){return Err(InvalidSignature)}
 let hash=Sha256::digest(m);
 if self.0{key.verify(Pss::new::<Sha256>(),&hash,s)}
 else{key.verify(Pkcs1v15Sign::new::<Sha256>(),&hash,s)}.map_err(|_|InvalidSignature)
 }
}
pub struct Client(Arc<ClientConfig>,Arc<Clock>);
impl Client{
 /// Make one and keep it: the provider's tables are leaked, once a call.
 pub fn new(rng:&'static dyn Random,now:u64)->Res<Self>{
 let clock=Arc::new(Clock(AtomicU64::new(0)));
 clock.set(now)?;
 let mut p=ferrgate_tlsglue::provider(&ferrgate_provider_a::PROVIDER,rng);
 p.signature_verification_algorithms=WebPkiSupportedAlgorithms{
 all:&[&Verify(false),&Verify(true)],
 mapping:&[(SignatureScheme::RSA_PSS_SHA256,&[&Verify(true)]),
           (SignatureScheme::RSA_PKCS1_SHA256,&[&Verify(false)])]};
 let mut roots=RootCertStore::empty();
 roots.add(include_bytes!("root.der").to_vec().into()).map_err(|_|11u16)?;
 let mut cfg=ClientConfig::builder_with_details(Arc::new(p),clock.clone())
 .with_protocol_versions(&[&rustls::version::TLS13]).map_err(|_|12u16)?
 .with_root_certificates(roots).with_no_client_auth();
 cfg.resumption=rustls::client::Resumption::disabled();
 cfg.alpn_protocols=vec![b"http/1.1".to_vec()];
 Ok(Self(Arc::new(cfg),clock))
 }
 /// Judge certificates by `now` from here on.
 pub fn set_time(&self,now:u64)->Res<()>{self.1.set(now)}
 /// A connection of its own for one request.
 pub fn exchange(&self,stream:&mut impl Stream,host:&'static str,request:&[u8])->Res<Z<Vec<u8>>>{
 self.link(host)?.request(stream,request)
 }
 /// The TLS side of a connection to `host`, which the first request opens.
 pub fn link(&self,host:&'static str)->Res<Link>{
 let conn=UnbufferedClientConnection::new(self.0.clone(),host.try_into().map_err(|_|13u16)?).map_err(|_|14u16)?;
 Ok(Link{conn,input:Z::new(vec![0u8;32768]),n:0,open:false})
 }
}
/// One TLS connection, for one request at a time over the same stream.
pub struct Link{
 conn:UnbufferedClientConnection,
 input:Z<Vec<u8>>,
 n:usize,
 open:bool,
}
impl Link{
 /// Whether the last reply left it usable for another request.
 pub fn is_open(&self)->bool{self.open}
 pub fn request(&mut self,stream:&mut impl Stream,request:&[u8])->Res<Z<Vec<u8>>>{
 self.open=false;
 let mut output=Z::new(vec![0u8;32768]);
 let mut response=Z::new(Vec::new());
 let mut sent=false;
 for _ in 0..1024{
 let state=self.conn.process_tls_records(&mut self.input[..self.n]);
 let mut discard=state.discard;
 let mut more=false;
 let mut answer=None;
 match state.state.map_err(|_|15u16)?{
 State::EncodeTlsData(mut t)=>{let count=t.encode(&mut output).map_err(|_|16u16)?;stream.send(&output[..count])?;}
 State::TransmitTlsData(t)=>t.done(),
 State::BlockedHandshake=>more=true,
 State::WriteTraffic(mut t) if !sent=>{
 let count=t.encrypt(request,&mut output).map_err(|_|17u16)?;
 stream.send(&output[..count])?;sent=true;
 }
 State::WriteTraffic(_)=>more=true,
 // Bytes nobody asked for are not this request's reply.
 State::ReadTraffic(_) if !sent=>return Err(18),
 State::ReadTraffic(mut t)=>{
 while let Some(record)=t.next_record(){
 let r=record.map_err(|_|18u16)?;discard+=r.discard;
 if response.len()+r.payload.len()>MAX{return Err(19)}
 response.extend_from_slice(r.payload);
 }
 answer=parse(&response)?;
 }
 _=>return Err(20)
 }
 if discard>self.n{return Err(21)}
 self.input.copy_within(discard..self.n,0);self.n-=discard;
 if let Some(body)=answer{self.open=persistent(&response);return Ok(body)}
 if more{if self.n==self.input.len(){return Err(22)}
 let count=stream.recv(&mut self.input[self.n..])?;if count==0{return Err(23)}self.n+=count}
 }
 Err(24)
 }
}
/// Whether a complete reply lets the connection live on.
fn persistent(data:&[u8])->bool{
 let Some((head,_))=split(data,b"\r\n\r\n") else{return false};
 let Ok(head)=core::str::from_utf8(head) else{return false};
 head.starts_with("HTTP/1.1 ")&&!head.split("\r\n").skip(1).filter_map(|l|l.split_once(':'))
 .any(|(name,value)|name.eq_ignore_ascii_case("connection")&&value.split(',').any(|v|v.trim().eq_ignore_ascii_case("close")))
}
fn split<'a>(data:&'a[u8],sep:&[u8])->Option<(&'a[u8],&'a[u8])>{
 let p=data.windows(sep.len()).position(|w|w==sep)?;
 Some((&data[..p],&data[p+sep.len()..]))
}
fn parse(data:&[u8])->Res<Option<Z<Vec<u8>>>>{
 let Some((head,body))=split(data,b"\r\n\r\n") else {return Ok(None)};
 let mut lines=core::str::from_utf8(head).map_err(|_|25u16)?.split("\r\n");
 let status=lines.next().and_then(|l|l.split_ascii_whitespace().nth(1)).and_then(|s|s.parse::<u16>().ok()).ok_or(26u16)?;
 if status!=200{return Err(status)}
 let mut length=None;
 let mut chunked=false;
 for line in lines{
 let (name,value)=line.split_once(':').ok_or(27u16)?;
 if name.eq_ignore_ascii_case("content-length"){
 if length.is_some()||chunked{return Err(28)}
 length=Some(value.trim().parse::<usize>().map_err(|_|29u16)?);
 }else if name.eq_ignore_ascii_case("transfer-encoding"){
 if chunked||length.is_some()||!value.trim().eq_ignore_ascii_case("chunked"){return Err(30)}
 chunked=true;
 }
 }
 if let Some(n)=length{
 if n>MAX||body.len()>n{return Err(31)}
 return Ok((body.len()==n).then(||Z::new(body.to_vec())))
 }
 if !chunked{return Err(32)}
 let mut out=Z::new(Vec::new());
 let mut b=body;
 loop{
 let Some((hex,rest))=split(b,b"\r\n") else{return Ok(None)};
 let size=usize::from_str_radix(core::str::from_utf8(hex).map_err(|_|33u16)?,16).map_err(|_|34u16)?;
 if size>MAX{return Err(35)}
 if rest.len()<size+2{return Ok(None)}
 if &rest[size..size+2]!=b"\r\n"{return Err(36)}
 b=&rest[size+2..];
 if size==0{return if b.is_empty(){Ok(Some(out))}else{Err(37)}}
 out.extend_from_slice(&rest[..size]);
 }
}
fn metadata(net:&mut impl Network,path:&str)->Res<Z<Vec<u8>>>{
 let mut s=net.open(META)?;
 s.send(format!("GET /opc/v2/identity/{path}.pem HTTP/1.1\r\nHost: {META}\r\nAuthorization: Bearer Oracle\r\nConnection: close\r\n\r\n").as_bytes())?;
 let mut data=Z::new(Vec::new());
 let mut buf=Z::new([0;2048]);
 while data.len()<16384{
 let n=s.recv(buf.as_mut())?;
 if n==0{break}
 data.extend_from_slice(&buf[..n]);
 if let Some(b)=parse(&data)?{return Ok(b)}
 }
 Err(38)
}
fn der(pem:&[u8])->Res<Z<Vec<u8>>>{
 let lines=core::str::from_utf8(pem).map_err(|_|39u16)?.lines();
 let text=Z::new(lines.filter(|line|!line.starts_with("-----")).collect::<String>());
 B64.decode(text.as_bytes()).map(Z::new).map_err(|_|40)
}
fn tenancy(cert:&[u8])->Res<&str>{
 let prefix=b"ocid1.tenancy.oc1..";
 let i=cert.windows(prefix.len()).position(|w|w==prefix).ok_or(41u16)?;
 let end=i+prefix.len()+60;
 let v=cert.get(i..end).ok_or(42u16)?;
 if !v[prefix.len()..].iter().all(u8::is_ascii_alphanumeric){return Err(43)}
 core::str::from_utf8(v).map_err(|_|44)
}
fn date(now:u64)->Res<String>{
 let t=ferrgate_http1::HttpDate::from_unix(now);
 String::from_utf8(t.as_bytes().to_vec()).map_err(|_|45)
}
fn signature(key:&RsaPrivateKey,rng:&mut ChaCha20Rng,id:&str,headers:&str,canonical:&str)->Res<Z<String>>{
 let bytes=key.sign_with_rng(rng,Pkcs1v15Sign::new::<Sha256>(),&Sha256::digest(canonical.as_bytes())).map_err(|_|46u16)?;
 Ok(Z::new(format!("Signature version=\"1\",keyId=\"{id}\",algorithm=\"rsa-sha256\",headers=\"{headers}\",signature=\"{}\"",B64.encode(bytes))))
}
fn value(data:&[u8],path:&str)->Res<Z<String>>{
 let mut v:serde_json::Value=serde_json::from_slice(data).map_err(|_|47u16)?;
 match v.pointer_mut(path).map(|p|p.take()){
 Some(serde_json::Value::String(s))=>Ok(Z::new(s)),
 _=>Err(48)
 }
}
pub struct Session {
    session:RsaPrivateKey,
    token:Z<String>,
    rng:ChaCha20Rng,
    issued:u64,
}
pub fn federate(net:&mut impl Network,client:&Client,mut progress:impl FnMut(u16))->Res<Session>{
 let mut seed=Z::new([0u8;32]);
 net.random().fill(&mut *seed).map_err(|_|49u16)?;
 let mut rng=ChaCha20Rng::from_seed(*seed);
 progress(1);
 let cert=der(&metadata(net,"cert")?)?;
 let tenancy=tenancy(&cert)?;
 progress(2);
 let ca=der(&metadata(net,"intermediate")?)?;
 progress(3);
 let leaf=der(&metadata(net,"key")?)?;
 let key=RsaPrivateKey::from_pkcs8_der(&leaf).or_else(|_|RsaPrivateKey::from_pkcs1_der(&leaf)).map_err(|_|50u16)?;
 drop(leaf);
 progress(4);
 let session=RsaPrivateKey::new(&mut rng,2048).map_err(|_|51u16)?;
 let spki=session.to_public_key().to_public_key_der().map_err(|_|52u16)?;
 let body=format!(r#"{{"certificate":"{}","intermediateCertificates":["{}"],"publicKey":"{}"}}"#,B64.encode(&*cert),B64.encode(&*ca),B64.encode(spki.as_bytes()));
 // Only the OCI certificate identifier uses SHA-1.
 let fp=sha1::Sha1::digest(&*cert).iter().map(|b|format!("{b:02X}")).collect::<Vec<_>>().join(":");
 let kid=format!("{tenancy}/fed-x509/{fp}");
 let d=date(net.clock())?;
 let hash=B64.encode(Sha256::digest(body.as_bytes()));
 let n=body.len();
 let canonical=format!("date: {d}\n(request-target): post /v1/x509\ncontent-length: {n}\ncontent-type: application/json\nx-content-sha256: {hash}");
 let auth=signature(&key,&mut rng,&kid,"date (request-target) content-length content-type x-content-sha256",&canonical)?;
 drop(key);
 let req=Z::new(format!("POST /v1/x509 HTTP/1.1\r\nHost: {AUTH}\r\nDate: {d}\r\nContent-Length: {n}\r\nContent-Type: application/json\r\nx-content-sha256: {hash}\r\nAuthorization: {}\r\nConnection: close\r\n\r\n{body}",auth.as_str()));
 progress(5);
 let token=value(&client.exchange(&mut net.open(AUTH)?,AUTH,req.as_bytes())?,"/token")?;
 if token.len()>12288 || token.is_empty() || !token.bytes().all(|b|b.is_ascii_alphanumeric() || b"-_.=".contains(&b)){return Err(53)}
 Ok(Session{session,token,rng,issued:net.clock()})
}
pub fn retrieve(net:&mut impl Network,client:&Client,mut progress:impl FnMut(u16))->Res<Z<[u8;32]>>{
 let Session{session,token,mut rng,..}=federate(net,client,&mut progress)?;
 let path=format!("/20190301/secretbundles/{ID}?stage=CURRENT");
 let d=date(net.clock())?;
 let canonical=format!("date: {d}\n(request-target): get {path}\nhost: {VAULT}");
 let kid=Z::new(format!("ST{dollar}{}",token.as_str(),dollar='$'));
 let auth=signature(&session,&mut rng,&kid,"date (request-target) host",&canonical)?;
 let req=Z::new(format!("GET {path} HTTP/1.1\r\nHost: {VAULT}\r\nDate: {d}\r\nAuthorization: {}\r\nConnection: close\r\n\r\n",auth.as_str()));
 progress(6);
 let reply=client.exchange(&mut net.open(VAULT)?,VAULT,req.as_bytes())?;
 let encoded=value(&reply,"/secretBundleContent/content")?;
 let mut secret=Z::new(B64.decode(encoded.as_bytes()).map_err(|_|54u16)?);
 if secret.len()!=32{return Err(55)}
 let mut h=Sha256::new();
 h.update(b"ferrix-oci-envelope-v1\0");
 h.update(ID.as_bytes());
 h.update(&*secret);
 secret.zeroize();
 Ok(Z::new(h.finalize().into()))
}
include!("hsm-oci.rs");
