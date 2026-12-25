//! ECDHE over P-384, for the services that take no hybrid exchange: the object
//! store and the certificate authority. What crosses to them is public or soon
//! will be. The login and the vault are never spoken to with it.

use alloc::boxed::Box;
use alloc::vec::Vec;

use ferrgate_crypto::Random;
use p384::elliptic_curve::sec1::ToSec1Point as _;
use p384::{PublicKey, SecretKey};
use rustls::crypto::{ActiveKeyExchange, SharedSecret, SupportedKxGroup};
use rustls::{Error, NamedGroup, PeerMisbehaved};
use zeroize::Zeroizing;

/// The group, for a client.
#[derive(Debug)]
pub struct P384(pub &'static dyn Random);

impl SupportedKxGroup for P384 {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, Error> {
        // A string of random bytes that is no scalar is as good as impossible.
        for _ in 0..4 {
            let mut bytes = Zeroizing::new([0_u8; 48]);
            self.0
                .fill(bytes.as_mut())
                .map_err(|_| Error::FailedToGetRandomBytes)?;
            if let Ok(secret) = SecretKey::from_slice(bytes.as_ref()) {
                let share = secret.public_key().to_sec1_point(false).as_bytes().to_vec();
                return Ok(Box::new(Started { secret, share }));
            }
        }
        Err(Error::FailedToGetRandomBytes)
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::secp384r1
    }
}

struct Started {
    secret: SecretKey,
    share: Vec<u8>,
}

impl ActiveKeyExchange for Started {
    fn complete(self: Box<Self>, share: &[u8]) -> Result<SharedSecret, Error> {
        let refused = || Error::from(PeerMisbehaved::InvalidKeyShare);
        // TLS takes the uncompressed form alone (RFC 8446 §4.2.8.2).
        if share.len() != 97 || share.first() != Some(&4) {
            return Err(refused());
        }
        let peer = PublicKey::from_sec1_bytes(share).map_err(|_| refused())?;
        let secret = p384::elliptic_curve::ecdh::diffie_hellman(
            self.secret.to_nonzero_scalar(),
            peer.as_affine(),
        );
        Ok(SharedSecret::from(secret.raw_secret_bytes().as_slice()))
    }

    fn pub_key(&self) -> &[u8] {
        &self.share
    }

    fn group(&self) -> NamedGroup {
        NamedGroup::secp384r1
    }
}
