//! The `csr` purpose (TLS.md §5.2) and the certificate check: a PKCS#10
//! certificate request (RFC 2986) **built by the holder** for the names it is
//! configured with and signed with the key being certified, and the public
//! key read out of a certificate's leaf to compare with the holder's own.
//!
//! The request, DER:
//!
//! ```text
//! CertificationRequest ::= SEQUENCE {
//!   SEQUENCE {                                  -- certificationRequestInfo
//!     INTEGER 0,
//!     SEQUENCE { SET { SEQUENCE { OID commonName, UTF8String <first name> } } },
//!     <the key's SubjectPublicKeyInfo>,
//!     [0] { SEQUENCE { OID extensionRequest, SET { SEQUENCE {
//!           SEQUENCE { OID subjectAltName, OCTET STRING { SEQUENCE { [2] <name> ... } } } } } } } },
//!   SEQUENCE { OID ecdsa-with-SHA256 },
//!   BIT STRING { 0, <ECDSA-Sig-Value> } }
//! ```
//!
//! What it carries is the holder's configuration, never bytes a client sent:
//! no channel can have a request signed.

use alloc::string::String;
use alloc::vec::Vec;

use ferrgate_crypto::Random;

use crate::backend::{BackendError, KeyBackend};
use crate::pkcs8::{KeyError, expect};

/// `commonName` (2.5.4.3).
const COMMON_NAME: &[u8] = &[0x06, 0x03, 0x55, 0x04, 0x03];
/// `extensionRequest` (1.2.840.113549.1.9.14).
const EXTENSION_REQUEST: &[u8] = &[
    0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x0e,
];
/// `subjectAltName` (2.5.29.17).
const SUBJECT_ALT_NAME: &[u8] = &[0x06, 0x03, 0x55, 0x1d, 0x11];
/// `ecdsa-with-SHA256` (1.2.840.10045.4.3.2).
const ECDSA_WITH_SHA256: &[u8] = &[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];

/// Why no request was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CsrError {
    /// No name, or a name that is not a host name (letters, digits, hyphens,
    /// dots; a leading `*.` once; at most 253 bytes).
    BadName,
    /// The key did not sign.
    Sign(BackendError),
}

/// A DER element of `tag` holding `contents`, which is under 64 KiB: what
/// this module encodes is a request for a bounded list of names.
#[must_use]
pub fn tlv(tag: u8, contents: &[u8]) -> Vec<u8> {
    let length = contents.len();
    let mut out = Vec::with_capacity(contents.len() + 4);
    out.push(tag);
    if length < 0x80 {
        out.push(length as u8);
    } else if length <= 0xff {
        out.extend_from_slice(&[0x81, length as u8]);
    } else {
        let [high, low] = (length.min(0xffff) as u16).to_be_bytes();
        out.extend_from_slice(&[0x82, high, low]);
    }
    out.extend_from_slice(contents);
    out
}

/// The concatenation of `parts`.
fn join(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
}

/// Whether `name` is a host name a certificate may carry.
fn good_name(name: &str) -> bool {
    let bare = name.strip_prefix("*.").unwrap_or(name);
    !bare.is_empty()
        && name.len() <= 253
        && bare
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'.')
        && !bare.starts_with('.')
        && !bare.ends_with('.')
        && !bare.contains("..")
}

/// A PKCS#10 request for `names` (the first is the subject's common name;
/// all are its `subjectAltName` DNS names), with `key`'s public key, signed
/// by `key`.
///
/// # Errors
///
/// [`CsrError::BadName`] for no name or one that is not a host name,
/// [`CsrError::Sign`] when the key does not sign.
pub fn request(
    key: &mut dyn KeyBackend,
    names: &[&str],
    random: &dyn Random,
) -> Result<Vec<u8>, CsrError> {
    let first = names.first().ok_or(CsrError::BadName)?;
    if !names.iter().all(|name| good_name(name)) {
        return Err(CsrError::BadName);
    }
    let subject = tlv(
        0x30,
        &tlv(
            0x31,
            &tlv(0x30, &join(&[COMMON_NAME, &tlv(0x0c, first.as_bytes())])),
        ),
    );
    let dns: Vec<u8> = names
        .iter()
        .flat_map(|name| tlv(0x82, name.as_bytes()))
        .collect();
    let alt_names = tlv(
        0x30,
        &join(&[SUBJECT_ALT_NAME, &tlv(0x04, &tlv(0x30, &dns))]),
    );
    let extensions = tlv(0x30, &alt_names);
    let attribute = tlv(0x30, &join(&[EXTENSION_REQUEST, &tlv(0x31, &extensions)]));
    let info = tlv(
        0x30,
        &join(&[
            &tlv(0x02, &[0]),
            &subject,
            key.spki(),
            &tlv(0xa0, &attribute),
        ]),
    );
    let signature = key.sign(&info, random).map_err(CsrError::Sign)?;
    let mut bits = Vec::with_capacity(signature.len() + 1);
    bits.push(0);
    bits.extend_from_slice(&signature);
    Ok(tlv(
        0x30,
        &join(&[&info, &tlv(0x30, ECDSA_WITH_SHA256), &tlv(0x03, &bits)]),
    ))
}

/// The `SubjectPublicKeyInfo` DER of a certificate's subject (RFC 5280
/// §4.1): the whole element, as `fg-keys`'s key compares with it.
///
/// # Errors
///
/// [`KeyError::Malformed`] when `certificate` is not a certificate this
/// reads.
pub fn certificate_spki(certificate: &[u8]) -> Result<&[u8], KeyError> {
    let (body, trailing) = expect(certificate, 0x30)?;
    if !trailing.is_empty() {
        return Err(KeyError::Malformed);
    }
    let (tbs, _) = expect(body, 0x30)?;
    let mut rest = tbs;
    // [0] version, if present.
    if let Ok((_, after)) = expect(rest, 0xa0) {
        rest = after;
    }
    let (_, rest) = expect(rest, 0x02)?; // serialNumber
    let (_, rest) = expect(rest, 0x30)?; // signature
    let (_, rest) = expect(rest, 0x30)?; // issuer
    let (_, rest) = expect(rest, 0x30)?; // validity
    let (_, rest) = expect(rest, 0x30)?; // subject
    let (_, after) = expect(rest, 0x30)?; // subjectPublicKeyInfo
    let length = rest.len() - after.len();
    rest.get(..length).ok_or(KeyError::Malformed)
}

/// PEM text of `der` under `label` (RFC 7468), 64 characters a line.
#[must_use]
pub fn pem(label: &str, der: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut body = String::new();
    for chunk in der.chunks(3) {
        let first = chunk.first().copied().unwrap_or(0);
        let second = chunk.get(1).copied().unwrap_or(0);
        let third = chunk.get(2).copied().unwrap_or(0);
        let word = (u32::from(first) << 16) | (u32::from(second) << 8) | u32::from(third);
        for index in 0..4 {
            let character = if index <= chunk.len() {
                let digit = (word >> (18 - 6 * index)) & 0x3f;
                ALPHABET.get(digit as usize).copied().unwrap_or(b'=')
            } else {
                b'='
            };
            body.push(char::from(character));
        }
    }
    let mut out = alloc::format!("-----BEGIN {label}-----\n");
    for line in body.as_bytes().chunks(64) {
        out.push_str(core::str::from_utf8(line).unwrap_or_default());
        out.push('\n');
    }
    out.push_str(&alloc::format!("-----END {label}-----\n"));
    out
}

/// Every PEM block's DER in `text` labelled `label`, in order.
#[must_use]
pub fn pem_blocks(text: &str, label: &str) -> Vec<Vec<u8>> {
    let begin = alloc::format!("-----BEGIN {label}-----");
    let end = alloc::format!("-----END {label}-----");
    let mut blocks = Vec::new();
    let mut inside: Option<Vec<u8>> = None;
    let (mut bits, mut count) = (0_u32, 0_u32);
    for line in text.lines() {
        let line = line.trim();
        if line == begin {
            inside = Some(Vec::new());
            (bits, count) = (0, 0);
        } else if line == end {
            if let Some(block) = inside.take() {
                blocks.push(block);
            }
        } else if let Some(block) = inside.as_mut() {
            for byte in line.bytes() {
                let value = match byte {
                    b'A'..=b'Z' => byte - b'A',
                    b'a'..=b'z' => byte - b'a' + 26,
                    b'0'..=b'9' => byte - b'0' + 52,
                    b'+' => 62,
                    b'/' => 63,
                    _ => continue,
                };
                bits = (bits << 6) | u32::from(value);
                count += 6;
                if count >= 8 {
                    count -= 8;
                    block.push(((bits >> count) & 0xff) as u8);
                }
            }
        }
    }
    blocks
}
