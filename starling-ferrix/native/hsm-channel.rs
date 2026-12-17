//! Private request/reply transport. The other end chooses the service key.
use ferrix_rt::{Kernel, native::channel::Channel};
use rustls::{
    Error,
    pki_types::{CertificateDer, pem::PemObject},
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU32, Ordering},
};
#[derive(Debug)]
struct Key;
static LINK: std::sync::OnceLock<Arc<Channel<Kernel>>> = std::sync::OnceLock::new();
static SERIAL: Mutex<()> = Mutex::new(());
static NEXT: AtomicU32 = AtomicU32::new(1);
static REPLY: Mutex<Option<(u32, Vec<u8>)>> = Mutex::new(None);
pub fn receive(id: u32, data: &[u8]) {
    if data.len() <= 104 && id == NEXT.load(Ordering::Acquire) {
        *REPLY.lock().unwrap() = Some((id, data.to_vec()));
    }
}
pub fn install(link: Arc<Channel<Kernel>>) -> Result<(), String> {
    LINK.set(link).map_err(|_| "duplicate channel")?;
    let leaf = CertificateDer::from_pem_slice(include_bytes!("voice.pem"))
        .map_err(|_| "invalid certificate")?;
    ferrix_tls_key::install(vec![leaf], Arc::new(Key))
}
impl ferrix_tls_key::ServerKey for Key {
    fn public_key(&self) -> &'static [u8] {
        include_bytes!("voice.der")
    }
    fn sign_transcript(&self, hash: &[u8]) -> Result<Vec<u8>, Error> {
        let _guard = SERIAL.lock().unwrap();
        let id = NEXT.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        *REPLY.lock().unwrap() = None;
        let mut req = vec![9];
        req.extend(id.to_le_bytes());
        req.extend(hash);
        let fail = || Error::General("signing channel unavailable".into());
        LINK.get()
            .ok_or_else(fail)?
            .write(&req)
            .map_err(|_| fail())?;
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(6) {
            if let Some((tag, sig)) = REPLY.lock().unwrap().take() {
                if tag != id {
                    continue;
                }
                if sig.is_empty() {
                    return Err(fail());
                }
                return Ok(sig);
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        Err(fail())
    }
}
