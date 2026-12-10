//! The server's key as rustls sees it: a key whose signatures come from
//! `fg-keys` over the signing channel (TLS.md §5).
//!
//! rustls hands a signer the whole CertificateVerify content. The signer
//! checks that it is exactly that content (RFC 8446 §4.4.3) and sends only
//! its transcript hash; the key holder builds the content again and signs
//! it. So whatever this process is made to do, the holder signs nothing but
//! TLS 1.3 server CertificateVerify contents with this channel's key.

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;

use ferrgate_keyproto::{KeyChannel, KeyId, Request};
use rustls::pki_types::SubjectPublicKeyInfoDer;
use rustls::sign::{Signer, SigningKey};
use rustls::{SignatureAlgorithm, SignatureScheme};

use crate::SetupError;

/// The scheme: ECDSA P-256 with SHA-256 (D-5).
const SCHEME: SignatureScheme = SignatureScheme::ECDSA_NISTP256_SHA256;

/// A key held by `fg-keys`.
pub struct RemoteKey {
    /// The channel to the holder.
    channel: Arc<dyn KeyChannel>,
    /// The key's id there.
    key: KeyId,
    /// Its `SubjectPublicKeyInfo`, as the holder named it.
    spki: Vec<u8>,
}

impl fmt::Debug for RemoteKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteKey").field("key", &self.key).finish()
    }
}

impl RemoteKey {
    /// The key `key` at the holder behind `channel`, its public half asked
    /// for once, now.
    ///
    /// # Errors
    ///
    /// [`SetupError::Holder`] when the holder refuses (no such key, not
    /// granted), [`SetupError::Channel`] when the channel fails or the
    /// answer is not a P-256 key.
    pub fn connect(channel: Arc<dyn KeyChannel>, key: KeyId) -> Result<Self, SetupError> {
        let request = ferrgate_keyproto::encode_request(&Request::Public { key })
            .map_err(SetupError::Holder)?;
        let response = channel.call(&request).map_err(|_| SetupError::Channel)?;
        let spki = ferrgate_keyproto::parse_response(&response)
            .map_err(|_| SetupError::Channel)?
            .map_err(SetupError::Holder)?;
        if ferrgate_keyproto::p256_point_of_spki(spki).is_none() {
            return Err(SetupError::Channel);
        }
        Ok(Self {
            spki: spki.to_vec(),
            channel,
            key,
        })
    }
}

impl SigningKey for RemoteKey {
    fn choose_scheme(&self, offered: &[SignatureScheme]) -> Option<Box<dyn Signer>> {
        offered.contains(&SCHEME).then(|| {
            Box::new(RemoteSigner {
                channel: Arc::clone(&self.channel),
                key: self.key,
            }) as Box<dyn Signer>
        })
    }

    fn public_key(&self) -> Option<SubjectPublicKeyInfoDer<'_>> {
        Some(SubjectPublicKeyInfoDer::from(self.spki.as_slice()))
    }

    fn algorithm(&self) -> SignatureAlgorithm {
        SignatureAlgorithm::ECDSA
    }
}

/// One handshake's signer.
struct RemoteSigner {
    /// The channel to the holder.
    channel: Arc<dyn KeyChannel>,
    /// The key's id there.
    key: KeyId,
}

impl fmt::Debug for RemoteSigner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteSigner")
            .field("key", &self.key)
            .finish()
    }
}

impl Signer for RemoteSigner {
    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, rustls::Error> {
        let refused = |what: &str| rustls::Error::General(alloc::format!("key holder: {what}"));
        let transcript_hash = ferrgate_keyproto::transcript_hash_of(message)
            .ok_or_else(|| refused("not a TLS 1.3 server CertificateVerify content"))?;
        let request = ferrgate_keyproto::encode_request(&Request::SignTls13Server {
            key: self.key,
            transcript_hash,
        })
        .map_err(|refusal| refused(&alloc::format!("{refusal}")))?;
        let response = self
            .channel
            .call(&request)
            .map_err(|_| refused("channel failed"))?;
        match ferrgate_keyproto::parse_response(&response) {
            Ok(Ok(signature)) => Ok(signature.to_vec()),
            Ok(Err(refusal)) => Err(refused(&alloc::format!("{refusal}"))),
            Err(_) => Err(refused("unreadable answer")),
        }
    }

    fn scheme(&self) -> SignatureScheme {
        SCHEME
    }
}
