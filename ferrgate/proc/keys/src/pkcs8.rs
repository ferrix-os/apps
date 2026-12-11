//! The one key format the MVP takes: an ECDSA P-256 private key in PKCS#8
//! DER (RFC 5958, its `privateKey` an RFC 5915 `ECPrivateKey`), what
//! `openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256` writes
//! and `openssl pkcs8 -topk8 -nocrypt -outform DER` converts to.
//!
//! Our own parser, strict and small (DEPENDENCIES.md §1: the tree writes its
//! own parsers): definite lengths in their shortest form, no trailing bytes,
//! exactly the algorithm identifiers below. Every other key is refused, and
//! an RSA key is refused **by name** ([`KeyError::Rsa`]), since the customer
//! decided ferrgate holds no RSA keys (D-5, 2026-12-11).

use alloc::vec::Vec;

use zeroize::Zeroizing;

pub use ferrgate_keyproto::{p256_point_of_spki, p256_spki};

/// `id-ecPublicKey` (1.2.840.10045.2.1), its DER body.
const EC_PUBLIC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];

/// `prime256v1` (1.2.840.10045.3.1.7), its DER body.
const PRIME256V1: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];

/// `rsaEncryption` (1.2.840.113549.1.1.1), its DER body.
const RSA_ENCRYPTION: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];

/// `id-RSASSA-PSS` (1.2.840.113549.1.1.10), its DER body.
const RSASSA_PSS: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0a];

/// Why a key file was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyError {
    /// Not well-formed PKCS#8 DER of the shape above.
    Malformed,
    /// An RSA key: ferrgate holds none (D-5).
    Rsa,
    /// A key of another algorithm (Ed25519, DSA, ...).
    OtherAlgorithm,
    /// An elliptic-curve key on a curve other than P-256.
    OtherCurve,
    /// The scalar is zero or not below the group order.
    BadScalar,
    /// The public key the file states is not the scalar's.
    PublicKeyMismatch,
}

/// A parsed P-256 key.
pub struct P256Key {
    /// The private scalar, big-endian, zeroed when dropped.
    pub scalar: Zeroizing<[u8; 32]>,
    /// The uncompressed public point the file states, if it states one.
    pub public: Option<Vec<u8>>,
}

impl core::fmt::Debug for P256Key {
    /// Never the scalar.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("P256Key").finish_non_exhaustive()
    }
}

/// One DER element: its tag, its contents, and what follows it.
pub(crate) fn element(input: &[u8]) -> Result<(u8, &[u8], &[u8]), KeyError> {
    let [tag, first, rest @ ..] = input else {
        return Err(KeyError::Malformed);
    };
    let (length, rest) = match *first {
        short @ 0..=0x7f => (usize::from(short), rest),
        0x81 => match rest {
            [length @ 0x80..=0xff, tail @ ..] => (usize::from(*length), tail),
            _ => return Err(KeyError::Malformed),
        },
        0x82 => match rest {
            [high @ 0x01..=0xff, low, tail @ ..] => {
                (usize::from(u16::from_be_bytes([*high, *low])), tail)
            }
            _ => return Err(KeyError::Malformed),
        },
        _ => return Err(KeyError::Malformed),
    };
    if first == &0x82 && length < 0x100 {
        return Err(KeyError::Malformed);
    }
    let (contents, rest) = rest.split_at_checked(length).ok_or(KeyError::Malformed)?;
    Ok((*tag, contents, rest))
}

/// One element that must have `tag`.
pub(crate) fn expect(input: &[u8], tag: u8) -> Result<(&[u8], &[u8]), KeyError> {
    let (found, contents, rest) = element(input)?;
    if found == tag {
        Ok((contents, rest))
    } else {
        Err(KeyError::Malformed)
    }
}

/// Parse a PKCS#8 DER ECDSA P-256 private key.
///
/// # Errors
///
/// [`KeyError`]: [`KeyError::Rsa`] for any RSA key, the other variants for
/// every other refusal.
pub fn parse_p256(der: &[u8]) -> Result<P256Key, KeyError> {
    let (info, trailing) = expect(der, 0x30)?;
    if !trailing.is_empty() {
        return Err(KeyError::Malformed);
    }
    let (version, rest) = expect(info, 0x02)?;
    if version != [0] && version != [1] {
        return Err(KeyError::Malformed);
    }
    let (algorithm, rest) = expect(rest, 0x30)?;
    let (oid, parameters) = expect(algorithm, 0x06)?;
    if oid == RSA_ENCRYPTION || oid == RSASSA_PSS {
        return Err(KeyError::Rsa);
    }
    if oid != EC_PUBLIC_KEY {
        return Err(KeyError::OtherAlgorithm);
    }
    let (curve, after) = expect(parameters, 0x06)?;
    if curve != PRIME256V1 {
        return Err(KeyError::OtherCurve);
    }
    if !after.is_empty() {
        return Err(KeyError::Malformed);
    }
    let (private, _attributes_and_public) = expect(rest, 0x04)?;
    ec_private_key(private)
}

/// RFC 5915's `ECPrivateKey`, inside the PKCS#8 octet string.
fn ec_private_key(der: &[u8]) -> Result<P256Key, KeyError> {
    let (key, trailing) = expect(der, 0x30)?;
    if !trailing.is_empty() {
        return Err(KeyError::Malformed);
    }
    let (version, rest) = expect(key, 0x02)?;
    if version != [1] {
        return Err(KeyError::Malformed);
    }
    let (scalar, mut rest) = expect(rest, 0x04)?;
    let scalar: [u8; 32] = scalar.try_into().map_err(|_| KeyError::Malformed)?;
    let scalar = Zeroizing::new(scalar);
    let mut public = None;
    // [0] parameters (P-256's OID if present), then [1] the public key.
    if let Ok((parameters, after)) = expect(rest, 0xa0) {
        let (curve, inner) = expect(parameters, 0x06)?;
        if curve != PRIME256V1 {
            return Err(KeyError::OtherCurve);
        }
        if !inner.is_empty() {
            return Err(KeyError::Malformed);
        }
        rest = after;
    }
    if let Ok((wrapped, after)) = expect(rest, 0xa1) {
        let (bits, inner) = expect(wrapped, 0x03)?;
        if !inner.is_empty() {
            return Err(KeyError::Malformed);
        }
        match bits {
            [0, point @ ..] if point.len() == 65 && point.first() == Some(&4) => {
                public = Some(point.to_vec());
            }
            _ => return Err(KeyError::Malformed),
        }
        rest = after;
    }
    if !rest.is_empty() {
        return Err(KeyError::Malformed);
    }
    Ok(P256Key { scalar, public })
}
