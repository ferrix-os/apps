//! The key holder's protocol (docs/TLS.md §5.3): what `fg-tls` asks
//! `fg-keys` over its signing channel, and what it gets back. Fixed
//! little-endian messages, every length checked once on receipt
//! (PROCESSES.md §4.3); both sides parse with this crate.
//!
//! The MVP's two requests:
//!
//! | Request | Bytes |
//! |---|---|
//! | `SIGN_TLS13_SERVER` | `01 01 <key id: u16> <n: u8> <transcript hash: n bytes>`, `n` 32 or 48 |
//! | `PUBLIC` | `01 02 <key id: u16>` |
//!
//! A request's operation names its purpose: `SIGN_TLS13_SERVER` signs only
//! the TLS 1.3 server CertificateVerify content, which the key holder builds
//! itself from the transcript hash (RFC 8446 §4.4.3): 64 spaces, the context
//! string, a zero byte, the hash. No request signs bytes the caller chose,
//! and none returns a private key: there is no such operation.
//!
//! A response is `01 <status: u8> <length: u16> <body>`: on success the DER
//! `ECDSA-Sig-Value` or the key's `SubjectPublicKeyInfo`; on a refusal an
//! empty body and the [`Refusal`]'s code.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::vec::Vec;
use core::fmt;

/// The protocol's version, every message's first byte.
pub const VERSION: u8 = 1;

/// `SIGN_TLS13_SERVER`'s operation byte.
pub const OP_SIGN_TLS13_SERVER: u8 = 1;

/// `PUBLIC`'s operation byte.
pub const OP_PUBLIC: u8 = 2;

/// The longest request: a SIGN with a SHA-384 transcript hash.
pub const MAX_REQUEST: usize = 5 + 48;

/// The longest response body: a P-256 key's `SubjectPublicKeyInfo` (91
/// bytes) or a DER signature (at most 72), with room to spare.
pub const MAX_BODY: usize = 128;

/// The longest response.
pub const MAX_RESPONSE: usize = 4 + MAX_BODY;

/// A key's id, as the supervisor's grant and the configuration name it.
pub type KeyId = u16;

/// The TLS 1.3 server CertificateVerify context string (RFC 8446 §4.4.3).
pub const SERVER_CONTEXT: &[u8] = b"TLS 1.3, server CertificateVerify";

/// The 64 spaces that start the CertificateVerify content.
const PAD: usize = 64;

/// A request, parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request<'a> {
    /// Sign the TLS 1.3 server CertificateVerify content over this
    /// transcript hash with this key.
    SignTls13Server {
        /// The key.
        key: KeyId,
        /// The transcript hash, 32 or 48 bytes.
        transcript_hash: &'a [u8],
    },
    /// The key's public half, as a `SubjectPublicKeyInfo`.
    Public {
        /// The key.
        key: KeyId,
    },
}

/// Why the key holder refused a request; each its code on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Refusal {
    /// Not a well-formed request: a wrong length or version.
    Malformed = 1,
    /// An operation this holder does not have.
    UnknownOperation = 2,
    /// No key of this id.
    UnknownKey = 3,
    /// The key exists, but this channel was not granted it for this purpose.
    NotGranted = 4,
    /// A transcript hash neither 32 nor 48 bytes long.
    BadHashLength = 5,
    /// The channel's signatures-per-second budget is spent.
    RateLimited = 6,
    /// The signature could not be made (the generator failed).
    SigningFailed = 7,
    /// The holder serves nothing yet: no certificate in its image carries
    /// its key (it printed a request for one at its start).
    NotReady = 8,
}

impl Refusal {
    /// The refusal a code names.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Malformed),
            2 => Some(Self::UnknownOperation),
            3 => Some(Self::UnknownKey),
            4 => Some(Self::NotGranted),
            5 => Some(Self::BadHashLength),
            6 => Some(Self::RateLimited),
            7 => Some(Self::SigningFailed),
            8 => Some(Self::NotReady),
            _ => None,
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Malformed => "malformed request",
            Self::UnknownOperation => "unknown operation",
            Self::UnknownKey => "unknown key",
            Self::NotGranted => "key or purpose not granted to this channel",
            Self::BadHashLength => "transcript hash neither 32 nor 48 bytes",
            Self::RateLimited => "signing rate limit reached",
            Self::SigningFailed => "signing failed",
            Self::NotReady => "no certificate carries the holder's key yet",
        })
    }
}

/// Parse a request.
///
/// # Errors
///
/// [`Refusal::Malformed`] for a wrong version or length,
/// [`Refusal::UnknownOperation`], [`Refusal::BadHashLength`].
pub fn parse_request(bytes: &[u8]) -> Result<Request<'_>, Refusal> {
    let [version, op, id_low, id_high, rest @ ..] = bytes else {
        return Err(Refusal::Malformed);
    };
    if *version != VERSION {
        return Err(Refusal::Malformed);
    }
    let key = u16::from_le_bytes([*id_low, *id_high]);
    match *op {
        OP_SIGN_TLS13_SERVER => {
            let [length, hash @ ..] = rest else {
                return Err(Refusal::Malformed);
            };
            if usize::from(*length) != hash.len() {
                return Err(Refusal::Malformed);
            }
            if hash.len() != 32 && hash.len() != 48 {
                return Err(Refusal::BadHashLength);
            }
            Ok(Request::SignTls13Server {
                key,
                transcript_hash: hash,
            })
        }
        OP_PUBLIC if rest.is_empty() => Ok(Request::Public { key }),
        OP_PUBLIC => Err(Refusal::Malformed),
        _ => Err(Refusal::UnknownOperation),
    }
}

/// Encode a request.
///
/// # Errors
///
/// [`Refusal::BadHashLength`] for a transcript hash neither 32 nor 48 bytes
/// long: it is never sent.
pub fn encode_request(request: &Request<'_>) -> Result<Vec<u8>, Refusal> {
    let mut out = Vec::with_capacity(MAX_REQUEST);
    out.push(VERSION);
    match request {
        Request::SignTls13Server {
            key,
            transcript_hash,
        } => {
            let length = u8::try_from(transcript_hash.len()).map_err(|_| Refusal::BadHashLength)?;
            if length != 32 && length != 48 {
                return Err(Refusal::BadHashLength);
            }
            out.push(OP_SIGN_TLS13_SERVER);
            out.extend_from_slice(&key.to_le_bytes());
            out.push(length);
            out.extend_from_slice(transcript_hash);
        }
        Request::Public { key } => {
            out.push(OP_PUBLIC);
            out.extend_from_slice(&key.to_le_bytes());
        }
    }
    Ok(out)
}

/// Encode a response: `body` on success, or a refusal with no body.
#[must_use]
pub fn encode_response(result: Result<&[u8], Refusal>) -> Vec<u8> {
    let mut out = Vec::with_capacity(MAX_RESPONSE);
    out.push(VERSION);
    match result {
        Ok(body) if body.len() <= MAX_BODY => {
            out.push(0);
            let length = u16::try_from(body.len()).unwrap_or(0);
            out.extend_from_slice(&length.to_le_bytes());
            out.extend_from_slice(body);
        }
        // A body too long for the protocol is the holder's own bug: refused
        // rather than sent.
        Ok(_) => {
            out.push(Refusal::SigningFailed as u8);
            out.extend_from_slice(&[0, 0]);
        }
        Err(refusal) => {
            out.push(refusal as u8);
            out.extend_from_slice(&[0, 0]);
        }
    }
    out
}

/// A response the caller could not read: a broken or hostile holder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadResponse;

/// Parse a response: the body, or the holder's refusal.
///
/// # Errors
///
/// `Err(BadResponse)` for a response that does not parse;
/// `Ok(Err(refusal))` for a refusal.
pub fn parse_response(bytes: &[u8]) -> Result<Result<&[u8], Refusal>, BadResponse> {
    let [version, status, low, high, body @ ..] = bytes else {
        return Err(BadResponse);
    };
    if *version != VERSION || usize::from(u16::from_le_bytes([*low, *high])) != body.len() {
        return Err(BadResponse);
    }
    match *status {
        0 if body.len() <= MAX_BODY => Ok(Ok(body)),
        0 => Err(BadResponse),
        code if body.is_empty() => Refusal::from_code(code).map(Err).ok_or(BadResponse),
        _ => Err(BadResponse),
    }
}

/// The TLS 1.3 server CertificateVerify content for `transcript_hash`
/// (RFC 8446 §4.4.3): what the key holder signs.
#[must_use]
pub fn server_verify_content(transcript_hash: &[u8]) -> Vec<u8> {
    let mut content = Vec::with_capacity(PAD + SERVER_CONTEXT.len() + 1 + transcript_hash.len());
    content.resize(PAD, 0x20);
    content.extend_from_slice(SERVER_CONTEXT);
    content.push(0);
    content.extend_from_slice(transcript_hash);
    content
}

/// The transcript hash inside `content`, if `content` is exactly a TLS 1.3
/// server CertificateVerify content with a 32- or 48-byte hash; else `None`.
/// The TLS side sends only this hash; the holder builds the content again.
#[must_use]
pub fn transcript_hash_of(content: &[u8]) -> Option<&[u8]> {
    let (pad, rest) = content.split_at_checked(PAD)?;
    if pad.iter().any(|byte| *byte != 0x20) {
        return None;
    }
    let rest = rest.strip_prefix(SERVER_CONTEXT)?;
    let hash = rest.strip_prefix(&[0])?;
    (hash.len() == 32 || hash.len() == 48).then_some(hash)
}

/// The signing channel, as the TLS side holds it: one request, one
/// response, in order. On Ferrix a native channel to `fg-keys`; in host
/// tests a thread standing for the other process.
pub trait KeyChannel: Send + Sync + fmt::Debug {
    /// Send `request` and wait for the response.
    ///
    /// # Errors
    ///
    /// [`ChannelError`] when the channel is closed or the response does not
    /// fit [`MAX_RESPONSE`].
    fn call(&self, request: &[u8]) -> Result<Vec<u8>, ChannelError>;
}

/// The channel to the key holder failed: closed, or it answered too much.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelError;

/// The DER of a P-256 `SubjectPublicKeyInfo` up to the point's bytes:
/// `SEQUENCE { SEQUENCE { ecPublicKey, prime256v1 }, BIT STRING (66) { 0, ` .
const SPKI_PREFIX: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];

/// The `SubjectPublicKeyInfo` DER of the P-256 point `x || y`.
#[must_use]
pub fn p256_spki(xy: &[u8; 64]) -> Vec<u8> {
    let mut spki = Vec::with_capacity(SPKI_PREFIX.len() + 65);
    spki.extend_from_slice(&SPKI_PREFIX);
    spki.push(4);
    spki.extend_from_slice(xy);
    spki
}

/// The uncompressed point (65 bytes) inside a P-256 `SubjectPublicKeyInfo`,
/// or `None` if `spki` is not exactly one: the TLS side's check that a
/// certificate's key is a P-256 key and no other (D-5).
#[must_use]
pub fn p256_point_of_spki(spki: &[u8]) -> Option<&[u8]> {
    let point = spki.strip_prefix(SPKI_PREFIX.as_slice())?;
    (point.len() == 65 && point.first() == Some(&4)).then_some(point)
}
