//! Ferrix TLS credential provider. No private-key or filesystem fallback.
use rustls::{
    Error, SignatureAlgorithm, SignatureScheme,
    pki_types::{CertificateDer, SubjectPublicKeyInfoDer},
    sign::{CertifiedKey, Signer, SigningKey},
};
use std::sync::{Arc, OnceLock};

pub trait ServerKey: Send + Sync + std::fmt::Debug {
    fn public_key(&self) -> &'static [u8];
    fn sign_transcript(&self, hash: &[u8]) -> Result<Vec<u8>, Error>;
}

#[derive(Debug)]
struct Remote(Arc<dyn ServerKey>);
const SCHEME: SignatureScheme = SignatureScheme::ECDSA_NISTP384_SHA384;
impl SigningKey for Remote {
    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn Signer>> {
        offered
            .contains(&SCHEME)
            .then(|| Box::new(Self(self.0.clone())) as Box<dyn Signer>)
    }
    fn algorithm(&self) -> SignatureAlgorithm {
        SignatureAlgorithm::ECDSA
    }
    fn public_key(&self) -> Option<SubjectPublicKeyInfoDer<'_>> {
        Some(self.0.public_key().into())
    }
}
impl Signer for Remote {
    fn scheme(&self) -> SignatureScheme {
        SCHEME
    }
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, Error> {
        let hash = message
            .strip_prefix(&[0x20; 64])
            .and_then(|b| b.strip_prefix(b"TLS 1.3, server CertificateVerify\0"))
            .filter(|b| matches!(b.len(), 32 | 48))
            .ok_or_else(|| Error::General("unsupported TLS signing context".into()))?;
        self.0.sign_transcript(hash)
    }
}
static KEY: OnceLock<Arc<CertifiedKey>> = OnceLock::new();
pub fn install(
    chain: Vec<CertificateDer<'static>>,
    provider: Arc<dyn ServerKey>,
) -> Result<(), String> {
    let key = CertifiedKey::new(chain, Arc::new(Remote(provider)));
    key.keys_match().map_err(|e| e.to_string())?;
    KEY.set(Arc::new(key))
        .map_err(|_| "TLS credential already installed".into())
}
pub fn load() -> Result<Arc<CertifiedKey>, String> {
    KEY.get()
        .cloned()
        .ok_or_else(|| "missing TLS credential".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Debug)]
    struct Echo;
    impl ServerKey for Echo {
        fn public_key(&self) -> &'static [u8] {
            &[]
        }
        fn sign_transcript(&self, hash: &[u8]) -> Result<Vec<u8>, Error> {
            Ok(hash.to_vec())
        }
    }

    #[test]
    fn only_the_negotiated_curve() {
        let k = Remote(Arc::new(Echo));
        assert!(
            k.choose_scheme(&[SignatureScheme::ECDSA_NISTP256_SHA256])
                .is_none()
        );
        assert_eq!(k.choose_scheme(&[SCHEME]).unwrap().scheme(), SCHEME);
    }
    #[test]
    fn accept_only_tls13_server_transcripts() {
        let k = Remote(Arc::new(Echo));
        for n in [0, 31, 32, 33, 47, 48, 49, 64] {
            let mut input = vec![0x20; 64];
            input.extend_from_slice(b"TLS 1.3, server CertificateVerify\0");
            let hash = vec![0x55; n];
            input.extend_from_slice(&hash);
            if matches!(n, 32 | 48) {
                assert_eq!(k.sign(&input).unwrap(), hash)
            } else {
                assert!(k.sign(&input).is_err())
            }
            for idx in 0..97 {
                input[idx] ^= 1;
                assert!(k.sign(&input).is_err());
                input[idx] ^= 1;
            }
        }
    }
    #[test]
    fn reject_missing_identity() {
        assert!(load().is_err());
        assert!(install(vec![], Arc::new(Echo)).is_err());
        assert!(load().is_err());
    }
}
