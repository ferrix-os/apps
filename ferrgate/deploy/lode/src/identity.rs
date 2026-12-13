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
struct Clock(Option<(u64, u64)>);
impl TimeProvider for Clock {
    fn current_time(&self) -> Option<UnixTime> {
        let s = if let Some((unix, at)) = self.0 {
            unix.checked_add(crate::clock().checked_sub(at)? / 1_000_000_000)?
        } else {
            ferrix_rt::native::lift_calls::clock_read(ferrix_rt::Kernel, 1).ok()?
        };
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
        if !cfg!(lode_auto) && end.as_ref() != include_bytes!(concat!(env!("OUT_DIR"), "/SERVER")) {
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
#[path = "../../../../../system/linux/lode-net/src/boot_profile.rs"]
mod profile;
pub(crate) use profile::{certificate, tbs};
pub fn make() -> Option<(Arc<ClientConfig>, Vec<u8>)> {
    let now = Clock(None).current_time()?.as_secs();
    let mut seed = zeroize::Zeroizing::new([0; 32]);
    crate::random::fill(seed.as_mut()).ok()?;
    let key = SigningKey::from_bytes(&seed);
    let body = tbs(&key.verifying_key().to_bytes(), now, false)?;
    let cert = certificate(&body, &key.sign(&body).to_bytes());
    let mut message = Vec::from(b"FX-LIVE1".as_slice());
    for b in &cert {
        message.extend_from_slice(format!("{b:02x}").as_bytes());
    }
    Some((config(Some((key, cert)), None)?, message))
}
pub fn config(
    pair: Option<(SigningKey, Vec<u8>)>,
    anchor: Option<(u64, u64)>,
) -> Option<Arc<ClientConfig>> {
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
    let builder = ClientConfig::builder_with_details(crypto, Arc::new(Clock(anchor)))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .ok()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Pinned(verifier)));
    let (mut cfg, alpn) = if let Some((key, cert)) = pair {
        (
            builder.with_client_cert_resolver(Arc::new(rustls::sign::SingleCertAndKey::from(
                rustls::sign::CertifiedKey::new(
                    vec![CertificateDer::from(cert)],
                    crate::provider::boot_key(key),
                ),
            ))),
            b"lode-live/1".to_vec(),
        )
    } else {
        (builder.with_no_client_auth(), b"lode-enroll/1".to_vec())
    };
    cfg.alpn_protocols = vec![alpn];
    cfg.resumption = rustls::client::Resumption::disabled();
    Some(Arc::new(cfg))
}
