//! Per-process Ed25519 leaf, explicitly enrolled over trusted serial.
//! No shared private material or network enrollment protocol.
use alloc::{format, sync::Arc, vec, vec::Vec};
use ed25519_dalek::{Signer, SigningKey};
use rustls::{
    ClientConfig, DigitallySignedStruct, Error, RootCertStore, SignatureScheme,
    client::{
        WebPkiServerVerifier,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    pki_types::{CertificateDer, ServerName, UnixTime},
    time_provider::TimeProvider,
};

#[derive(Debug)]
struct Clock;
impl TimeProvider for Clock {
    fn current_time(&self) -> Option<UnixTime> {
        let s = ferrix_rt::native::lift_calls::clock_read(ferrix_rt::Kernel, 1).ok()?;
        (1767225600..=4102444800)
            .contains(&s)
            .then(|| UnixTime::since_unix_epoch(core::time::Duration::from_secs(s)))
    }
}
#[derive(Debug)]
struct Pinned(Arc<WebPkiServerVerifier>);
impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end: &CertificateDer<'_>,
        chain: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        if end.as_ref() != include_bytes!(concat!(env!("OUT_DIR"), "/SERVER")) {
            return Err(Error::General("wrong relay".into()));
        }
        self.0.verify_server_cert(end, chain, name, ocsp, now)
    }
    fn verify_tls12_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        s: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.0.verify_tls12_signature(m, c, s)
    }
    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        s: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.0.verify_tls13_signature(m, c, s)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}
// Fixed X.509 v3 profile, no external strings or ASN.1 input.
fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let n: usize = parts.iter().map(|p| p.len()).sum();
    let mut out = vec![tag];
    match n {
        0..128 => out.push(n as u8),
        128..256 => out.extend([129, n as u8]),
        _ => out.extend([130, (n >> 8) as u8, n as u8]),
    }
    for p in parts {
        out.extend_from_slice(p);
    }
    out
}
fn date(s: u64) -> Option<Vec<u8>> {
    let d = time::OffsetDateTime::from_unix_timestamp(s.try_into().ok()?).ok()?;
    let text = format!(
        "{:04}{:02}{:02}{:02}{:02}{:02}Z",
        d.year(),
        u8::from(d.month()),
        d.day(),
        d.hour(),
        d.minute(),
        d.second()
    );
    Some(if d.year() < 2050 {
        der(23, &[&text.as_bytes()[2..]])
    } else {
        der(24, &[text.as_bytes()])
    })
}
fn leaf(k: &SigningKey, now: u64) -> Option<Vec<u8>> {
    let alg = b"\x30\x05\x06\x03\x2b\x65\x70";
    let subject = b"\x30\x12\x31\x10\x30\x0e\x06\x03\x55\x04\x03\x0c\x07fg-lode";
    let pk = k.verifying_key().to_bytes();
    let mut serial = pk[..16].to_vec();
    serial[0] = 1;
    let validity = der(
        48,
        &[
            &date(now.checked_sub(300)?)?,
            &date(now.checked_add(7 * 86400)?)?,
        ],
    );
    let spki = der(48, &[alg, &der(3, &[&[0], &pk])]);
    // Critical CA=false, digitalSignature only, id-kp-clientAuth.
    let ext=der(163,&[&der(48,&[
 b"\x30\x0c\x06\x03\x55\x1d\x13\x01\x01\xff\x04\x02\x30\x00",
 b"\x30\x0e\x06\x03\x55\x1d\x0f\x01\x01\xff\x04\x04\x03\x02\x07\x80",
 b"\x30\x13\x06\x03\x55\x1d\x25\x04\x0c\x30\x0a\x06\x08\x2b\x06\x01\x05\x05\x07\x03\x02"])]);
    let tbs = der(
        48,
        &[
            b"\xa0\x03\x02\x01\x02",
            &der(2, &[&serial]),
            alg,
            subject,
            &validity,
            subject,
            &spki,
            &ext,
        ],
    );
    Some(der(
        48,
        &[&tbs, alg, &der(3, &[&[0], &k.sign(&tbs).to_bytes()])],
    ))
}
pub fn make() -> Option<(Arc<ClientConfig>, Vec<u8>)> {
    let now = Clock.current_time()?.as_secs();
    let mut seed = zeroize::Zeroizing::new([0; 32]);
    crate::random::fill(seed.as_mut()).ok()?;
    let key = SigningKey::from_bytes(&seed);
    let cert = leaf(&key, now)?;
    let mut message = Vec::from(b"FX-LIVE1".as_slice());
    for b in &cert {
        message.extend_from_slice(format!("{b:02x}").as_bytes());
    }
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from(
            include_bytes!(concat!(env!("OUT_DIR"), "/CA")).as_slice(),
        ))
        .ok()?;
    let crypto = Arc::new(crate::provider::provider());
    let verifier = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), crypto.clone())
        .build()
        .ok()?;
    let mut cfg = ClientConfig::builder_with_details(crypto, Arc::new(Clock))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .ok()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Pinned(verifier)))
        .with_client_cert_resolver(Arc::new(rustls::sign::SingleCertAndKey::from(
            rustls::sign::CertifiedKey::new(
                vec![CertificateDer::from(cert)],
                crate::provider::boot_key(key),
            ),
        )));
    cfg.alpn_protocols = vec![b"lode-live/1".to_vec()];
    cfg.resumption = rustls::client::Resumption::disabled();
    Some((Arc::new(cfg), message))
}
