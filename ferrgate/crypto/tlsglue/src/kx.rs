//! Key exchange: `X25519MLKEM768`, the hybrid of draft-ietf-tls-ecdhe-mlkem,
//! built from the provider's X25519 and ML-KEM-768 (TLS.md §2.2, D-4).
//!
//! The draft's layout for this group puts ML-KEM first:
//!
//! * the client's share: ML-KEM-768's encapsulation key (1,184 bytes), then
//!   its X25519 public key (32): 1,216 bytes;
//! * the server's share: the ML-KEM-768 ciphertext (1,088), then its X25519
//!   public key (32): 1,120 bytes;
//! * the shared secret: ML-KEM's (32), then X25519's (32): 64 bytes.
//!
//! The order is held to an independent implementation by the host test that
//! completes a handshake with OpenSSL 3.5's `X25519MLKEM768`
//! (`proc/tls/tests/openssl.rs`). The server checks the client's
//! encapsulation key (FIPS 203 §7.2) and refuses an X25519 result of all
//! zeros; either is `illegal_parameter`.

use alloc::boxed::Box;
use alloc::vec::Vec;

use ferrgate_crypto::{MLKEM768_CT_LEN, MLKEM768_EK_LEN, Provider, Random};
use rustls::crypto::{ActiveKeyExchange, CompletedKeyExchange, SharedSecret, SupportedKxGroup};
use rustls::{Error, NamedGroup, PeerMisbehaved};
use zeroize::{Zeroize as _, Zeroizing};

/// X25519's share length.
const X25519_LEN: usize = 32;

/// The client's share length.
pub const CLIENT_SHARE_LEN: usize = MLKEM768_EK_LEN + X25519_LEN;

/// The server's share length.
pub const SERVER_SHARE_LEN: usize = MLKEM768_CT_LEN + X25519_LEN;

/// The hybrid group.
pub(crate) fn hybrid_group(
    crypto: &'static Provider,
    random: &'static dyn Random,
) -> &'static dyn SupportedKxGroup {
    Box::leak(Box::new(Hybrid { crypto, random }))
}

/// The classical X25519 group: never in a server's provider.
pub(crate) fn x25519_group(
    crypto: &'static Provider,
    random: &'static dyn Random,
) -> &'static dyn SupportedKxGroup {
    Box::leak(Box::new(Classical { crypto, random }))
}

/// The peer's share was malformed or refused.
fn bad_share() -> Error {
    PeerMisbehaved::InvalidKeyShare.into()
}

/// A random X25519 secret and its public key.
fn x25519_pair(
    crypto: &Provider,
    random: &dyn Random,
) -> Result<(Zeroizing<[u8; 32]>, [u8; 32]), Error> {
    let mut secret = Zeroizing::new([0_u8; 32]);
    random
        .fill(secret.as_mut_slice())
        .map_err(|_| Error::FailedToGetRandomBytes)?;
    let public = crypto.x25519.public(&secret);
    Ok((secret, public))
}

/// X25519 of `secret` with the peer's `share`.
fn x25519_agree(crypto: &Provider, secret: &[u8; 32], share: &[u8]) -> Result<[u8; 32], Error> {
    let peer: [u8; 32] = share.try_into().map_err(|_| bad_share())?;
    crypto.x25519.agree(secret, &peer).map_err(|_| bad_share())
}

/// `X25519MLKEM768`.
#[derive(Debug)]
struct Hybrid {
    /// The provider.
    crypto: &'static Provider,
    /// The platform's generator.
    random: &'static dyn Random,
}

impl SupportedKxGroup for Hybrid {
    /// The client's half: an ML-KEM key pair and an X25519 key pair.
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, Error> {
        let mut seed = Zeroizing::new([0_u8; 64]);
        self.random
            .fill(seed.as_mut_slice())
            .map_err(|_| Error::FailedToGetRandomBytes)?;
        let (dk, ek) = self.crypto.mlkem768.generate(&seed);
        let (secret, public) = x25519_pair(self.crypto, self.random)?;
        let mut share = ek;
        share.extend_from_slice(&public);
        Ok(Box::new(HybridClient {
            crypto: self.crypto,
            dk: Zeroizing::new(dk),
            secret,
            share,
        }))
    }

    /// The server's half, in one step since ML-KEM's ciphertext depends on
    /// the client's key: encapsulate to its key, agree with its X25519.
    fn start_and_complete(&self, client: &[u8]) -> Result<CompletedKeyExchange, Error> {
        if client.len() != CLIENT_SHARE_LEN {
            return Err(bad_share());
        }
        let (ek, x25519) = client.split_at(MLKEM768_EK_LEN);
        let mut randomness = Zeroizing::new([0_u8; 32]);
        self.random
            .fill(randomness.as_mut_slice())
            .map_err(|_| Error::FailedToGetRandomBytes)?;
        let (ciphertext, mut pq) = self
            .crypto
            .mlkem768
            .encapsulate(ek, &randomness)
            .map_err(|_| bad_share())?;
        let (secret, public) = x25519_pair(self.crypto, self.random)?;
        let classical = x25519_agree(self.crypto, &secret, x25519);
        let mut shared = Zeroizing::new(Vec::with_capacity(64));
        shared.extend_from_slice(&pq);
        pq.zeroize();
        let mut classical = classical?;
        shared.extend_from_slice(&classical);
        classical.zeroize();
        let mut share = ciphertext;
        share.extend_from_slice(&public);
        Ok(CompletedKeyExchange {
            group: NamedGroup::X25519MLKEM768,
            pub_key: share,
            secret: SharedSecret::from(shared.as_slice()),
        })
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::X25519MLKEM768
    }
}

/// The client's hybrid exchange under way.
struct HybridClient {
    /// The provider.
    crypto: &'static Provider,
    /// ML-KEM's decapsulation key.
    dk: Zeroizing<Box<[u8]>>,
    /// X25519's secret.
    secret: Zeroizing<[u8; 32]>,
    /// Our share, sent in the ClientHello.
    share: Vec<u8>,
}

impl ActiveKeyExchange for HybridClient {
    fn complete(self: Box<Self>, server: &[u8]) -> Result<SharedSecret, Error> {
        if server.len() != SERVER_SHARE_LEN {
            return Err(bad_share());
        }
        let (ciphertext, x25519) = server.split_at(MLKEM768_CT_LEN);
        let mut pq = self
            .crypto
            .mlkem768
            .decapsulate(&self.dk, ciphertext)
            .map_err(|_| bad_share())?;
        let classical = x25519_agree(self.crypto, &self.secret, x25519);
        let mut shared = Zeroizing::new(Vec::with_capacity(64));
        shared.extend_from_slice(&pq);
        pq.zeroize();
        let mut classical = classical?;
        shared.extend_from_slice(&classical);
        classical.zeroize();
        Ok(SharedSecret::from(shared.as_slice()))
    }

    fn pub_key(&self) -> &[u8] {
        &self.share
    }

    fn group(&self) -> NamedGroup {
        NamedGroup::X25519MLKEM768
    }
}

/// Classical X25519, for the refusal tests only.
#[derive(Debug)]
struct Classical {
    /// The provider.
    crypto: &'static Provider,
    /// The platform's generator.
    random: &'static dyn Random,
}

impl SupportedKxGroup for Classical {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, Error> {
        let (secret, public) = x25519_pair(self.crypto, self.random)?;
        Ok(Box::new(ClassicalExchange {
            crypto: self.crypto,
            secret,
            public,
        }))
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::X25519
    }
}

/// A classical exchange under way.
struct ClassicalExchange {
    /// The provider.
    crypto: &'static Provider,
    /// Our secret.
    secret: Zeroizing<[u8; 32]>,
    /// Our public key.
    public: [u8; 32],
}

impl ActiveKeyExchange for ClassicalExchange {
    fn complete(self: Box<Self>, peer: &[u8]) -> Result<SharedSecret, Error> {
        let mut shared = x25519_agree(self.crypto, &self.secret, peer)?;
        let secret = SharedSecret::from(shared.as_slice());
        shared.zeroize();
        Ok(secret)
    }

    fn pub_key(&self) -> &[u8] {
        &self.public
    }

    fn group(&self) -> NamedGroup {
        NamedGroup::X25519
    }
}
