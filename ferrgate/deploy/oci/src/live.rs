//! A whole order at a real ACME authority, for whoever has one at hand:
//!
//! ```text
//! ACME_AT=localhost:14000 ACME_ADDRESS=127.0.0.1:14000 ACME_DIRECTORY=/dir
//! ACME_ROOT=root.der ACME_NAME=site.test ACME_HTTP=5002
//!     build.sh test -- --ignored
//! ```
//!
//! With `ACME_NAME` empty it stops once it has an account.

extern crate std;

use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::prelude::rust_2024::*;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use std::{panic, println, vec, write};

use crate::acme::{self, Hands, Next, Order, Plan};
use crate::{Client, Error, Reply, Result, Stream};
use ferrgate_crypto::{Random, RandomFailed};
use p384::ecdsa::signature::hazmat::PrehashSigner as _;
use p384::ecdsa::{Signature, SigningKey};

#[derive(Debug)]
struct Urandom;

impl Random for Urandom {
    fn fill(&self, out: &mut [u8]) -> core::result::Result<(), RandomFailed> {
        std::fs::File::open("/dev/urandom")
            .and_then(|mut file| file.read_exact(out))
            .map_err(|_| RandomFailed)
    }
}

struct Tcp(TcpStream);

impl Stream for Tcp {
    fn send(&mut self, data: &[u8]) -> Result<()> {
        self.0.write_all(data).map_err(|_| Error::What("send"))
    }
    fn receive(&mut self, into: &mut [u8]) -> Result<usize> {
        self.0.read(into).map_err(|_| Error::What("receive"))
    }
}

struct Here {
    client: Client,
    address: String,
    host: String,
    account: SigningKey,
    proofs: Arc<Mutex<Vec<(String, String)>>>,
}

impl Hands for Here {
    fn ask(&mut self, request: &[u8]) -> Result<Reply> {
        let stream = TcpStream::connect(&self.address).map_err(|_| Error::What("connect"))?;
        self.client
            .link(&self.host)?
            .exchange(&mut Tcp(stream), request, acme::LARGEST)
    }
    fn sign(&mut self, digest: &[u8; 48]) -> Result<Vec<u8>> {
        let signature: Signature = self.account.sign_prehash(digest).unwrap();
        Ok(signature.to_der().as_bytes().to_vec())
    }
    fn request(&mut self) -> Result<Vec<u8>> {
        // The web key's own request is the unit's to make; openssl's does here.
        let name = std::env::var("ACME_NAME").unwrap();
        let made = std::process::Command::new("openssl")
            .args([
                "req",
                "-new",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:P-384",
            ])
            .args([
                "-nodes",
                "-keyout",
                "/dev/null",
                "-outform",
                "DER",
                "-subj",
                "/",
            ])
            .args(["-addext", &format!("subjectAltName=DNS:{name}")])
            .output()
            .unwrap();
        assert!(made.status.success());
        Ok(made.stdout)
    }
    fn show(&mut self, token: &str, proof: &str) {
        self.proofs
            .lock()
            .unwrap()
            .push((token.into(), proof.into()));
    }
}

#[test]
#[ignore = "needs an ACME authority, named in the environment"]
fn an_order_at_a_real_authority() {
    let of = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name}?"));
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let root = std::fs::read(of("ACME_ROOT")).unwrap();
    let mut seed = [0; 48];
    Urandom.fill(&mut seed).unwrap();
    let account = SigningKey::from_slice(&seed).unwrap();
    let point = account.verifying_key().to_sec1_point(false);
    let authority = of("ACME_AT");
    let name = of("ACME_NAME");
    let proofs: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let mut order = Order::new(Plan {
        authority: authority.clone(),
        directory: of("ACME_DIRECTORY"),
        account: point.as_bytes().to_vec(),
        names: vec![name.clone()],
    });
    let mut here = Here {
        client: Client::new(&Urandom, &root, now, true).unwrap(),
        address: of("ACME_ADDRESS"),
        host: authority.split(':').next().unwrap().into(),
        account,
        proofs: Arc::clone(&proofs),
    };
    if name.is_empty() {
        for _ in 0..3 {
            let next = order.step(&mut here);
            assert_eq!(next, Ok(Next::After(0)), "{}", order.complaint());
        }
        return;
    }
    let listener = TcpListener::bind(("127.0.0.1", of("ACME_HTTP").parse().unwrap())).unwrap();
    std::thread::spawn(move || {
        for mut visitor in listener.incoming().flatten() {
            let mut asked = [0; 2048];
            let count = visitor.read(&mut asked).unwrap_or(0);
            let asked = String::from_utf8_lossy(&asked[..count]).into_owned();
            let proofs = proofs.lock().unwrap();
            let proof = proofs
                .iter()
                .find(|(token, _)| asked.contains(token.as_str()))
                .map_or("", |(_, proof)| proof.as_str());
            let _ = write!(
                visitor,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{proof}",
                proof.len()
            );
        }
    });
    let chain = loop {
        match order.step(&mut here) {
            Ok(Next::After(wait)) => std::thread::sleep(Duration::from_millis(wait)),
            Ok(Next::Done(chain)) => break chain,
            Err(why) => panic!("{why:?} {}", order.complaint()),
        }
    };
    assert!(chain.starts_with("-----BEGIN CERTIFICATE-----"));
    println!("{chain}");
}
