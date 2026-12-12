//! QUIC packet protection (RFC 9001 §5) over ferrgate's crypto interface:
//! rustls's [`quic::Algorithm`] for each suite [`crate::provider`] offers, so
//! that `fg-quic` takes its Initial, Handshake and 1-RTT keys from rustls with
//! every primitive the provider's (TLS.md §3.1), and the Retry integrity tag
//! (§5.8).
//!
//! The driver that runs a QUIC handshake through rustls is rustls's `std`
//! half and `fg-quic`'s business; this module is the `no_std` half it needs.

use alloc::boxed::Box;
use alloc::vec::Vec;

use ferrgate_crypto::{
    Aead, AeadError, HP_SAMPLE_LEN, HeaderProtect, NONCE_LEN, Provider, TAG_LEN,
};
use rustls::crypto::cipher::{AeadKey, Iv, Nonce};
use rustls::quic;
use zeroize::Zeroize as _;

/// One suite's packet and header protection.
pub(crate) struct Algorithm {
    /// The suite's AEAD.
    aead: &'static dyn Aead,
    /// Its header protection.
    header: &'static dyn HeaderProtect,
    /// Packets one key may seal (RFC 9001 §6.6).
    confidentiality_limit: u64,
    /// Packets that may fail to open across a connection (RFC 9001 §6.6).
    integrity_limit: u64,
}

impl Algorithm {
    /// AES-128-GCM's: RFC 9001 §6.6 gives 2^23 sealed packets and 2^52 that
    /// fail to open.
    pub(crate) fn aes128_gcm(crypto: &'static Provider) -> Self {
        Self {
            aead: crypto.aes128_gcm,
            header: crypto.aes128_hp,
            confidentiality_limit: 1 << 23,
            integrity_limit: 1 << 52,
        }
    }

    /// ChaCha20-Poly1305's: no confidentiality limit short of the packet
    /// numbers there are (2^62), and 2^36 packets that fail to open (RFC 9001
    /// §6.6).
    pub(crate) fn chacha20_poly1305(crypto: &'static Provider) -> Self {
        Self {
            aead: crypto.chacha20_poly1305,
            header: crypto.chacha20_hp,
            confidentiality_limit: u64::MAX,
            integrity_limit: 1 << 36,
        }
    }
}

impl quic::Algorithm for Algorithm {
    fn packet_key(&self, key: AeadKey, iv: Iv) -> Box<dyn quic::PacketKey> {
        Box::new(PacketKey {
            aead: self.aead,
            key: key.as_ref().to_vec(),
            iv,
            confidentiality_limit: self.confidentiality_limit,
            integrity_limit: self.integrity_limit,
        })
    }

    fn header_protection_key(&self, key: AeadKey) -> Box<dyn quic::HeaderProtectionKey> {
        Box::new(HeaderProtectionKey {
            header: self.header,
            key: key.as_ref().to_vec(),
        })
    }

    fn aead_key_len(&self) -> usize {
        self.aead.key_len()
    }
}

/// One direction's packet protection: key and IV, the key zeroed when
/// dropped.
struct PacketKey {
    /// The suite's AEAD.
    aead: &'static dyn Aead,
    /// The packet key.
    key: Vec<u8>,
    /// The IV, which the packet number is XORed into (RFC 9001 §5.3).
    iv: Iv,
    /// See [`quic::PacketKey::confidentiality_limit`].
    confidentiality_limit: u64,
    /// See [`quic::PacketKey::integrity_limit`].
    integrity_limit: u64,
}

impl Drop for PacketKey {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

impl quic::PacketKey for PacketKey {
    fn encrypt_in_place(
        &self,
        packet_number: u64,
        header: &[u8],
        payload: &mut [u8],
    ) -> Result<quic::Tag, rustls::Error> {
        let nonce = Nonce::new(&self.iv, packet_number).0;
        // The interface seals a Vec and appends the tag: the payload is
        // copied in, sealed, and copied back, the copy zeroed.
        let mut buffer = Vec::with_capacity(payload.len() + TAG_LEN);
        buffer.extend_from_slice(payload);
        let sealed = self.aead.seal(&self.key, &nonce, header, &mut buffer);
        let result = match (sealed, buffer.split_at_checked(payload.len())) {
            (Ok(()), Some((ciphertext, tag))) if tag.len() == TAG_LEN => {
                payload.copy_from_slice(ciphertext);
                Ok(quic::Tag::from(tag))
            }
            _ => Err(rustls::Error::EncryptError),
        };
        buffer.zeroize();
        result
    }

    fn decrypt_in_place<'a>(
        &self,
        packet_number: u64,
        header: &[u8],
        payload: &'a mut [u8],
    ) -> Result<&'a [u8], rustls::Error> {
        let nonce: [u8; NONCE_LEN] = Nonce::new(&self.iv, packet_number).0;
        let length = self
            .aead
            .open(&self.key, &nonce, header, payload)
            .map_err(|_| rustls::Error::DecryptError)?;
        payload.get(..length).ok_or(rustls::Error::DecryptError)
    }

    fn tag_len(&self) -> usize {
        TAG_LEN
    }

    fn confidentiality_limit(&self) -> u64 {
        self.confidentiality_limit
    }

    fn integrity_limit(&self) -> u64 {
        self.integrity_limit
    }
}

/// One direction's header protection key, zeroed when dropped.
struct HeaderProtectionKey {
    /// The suite's header protection.
    header: &'static dyn HeaderProtect,
    /// The key.
    key: Vec<u8>,
}

impl Drop for HeaderProtectionKey {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

impl HeaderProtectionKey {
    /// RFC 9001 §5.4.1's application of the mask, which is its own inverse
    /// but for where the packet number's length is read: before masking when
    /// protecting, after unmasking when removing. Nothing is changed unless
    /// all is well.
    fn xor_in_place(
        &self,
        sample: &[u8],
        first: &mut u8,
        packet_number: &mut [u8],
        masked: bool,
    ) -> Result<(), rustls::Error> {
        let sample: &[u8; HP_SAMPLE_LEN] = sample
            .try_into()
            .map_err(|_| rustls::Error::General("sample of invalid length".into()))?;
        let mask = self
            .header
            .mask(&self.key, sample)
            .map_err(|_| rustls::Error::General("header protection key refused".into()))?;
        let Some((first_mask, number_mask)) = mask.split_first() else {
            return Err(rustls::Error::EncryptError);
        };
        if packet_number.len() > number_mask.len() {
            return Err(rustls::Error::General("packet number too long".into()));
        }
        // Long header: four bits of the first byte; short: five.
        let bits = if *first & 0x80 == 0x80 { 0x0f } else { 0x1f };
        let plain = if masked {
            *first ^ (first_mask & bits)
        } else {
            *first
        };
        let length = usize::from(plain & 0x03) + 1;
        *first ^= first_mask & bits;
        for (byte, mask) in packet_number.iter_mut().zip(number_mask).take(length) {
            *byte ^= mask;
        }
        Ok(())
    }
}

impl quic::HeaderProtectionKey for HeaderProtectionKey {
    fn encrypt_in_place(
        &self,
        sample: &[u8],
        first: &mut u8,
        packet_number: &mut [u8],
    ) -> Result<(), rustls::Error> {
        self.xor_in_place(sample, first, packet_number, false)
    }

    fn decrypt_in_place(
        &self,
        sample: &[u8],
        first: &mut u8,
        packet_number: &mut [u8],
    ) -> Result<(), rustls::Error> {
        self.xor_in_place(sample, first, packet_number, true)
    }

    fn sample_len(&self) -> usize {
        HP_SAMPLE_LEN
    }
}

/// QUIC version 1's Retry integrity key (RFC 9001 §5.8).
const RETRY_KEY: [u8; 16] = [
    0xbe, 0x0c, 0x69, 0x0b, 0x9f, 0x66, 0x57, 0x5a, 0x1d, 0x76, 0x6b, 0x54, 0xe3, 0x68, 0xc8, 0x4e,
];

/// QUIC version 1's Retry integrity nonce (RFC 9001 §5.8).
const RETRY_NONCE: [u8; NONCE_LEN] = [
    0x46, 0x15, 0x99, 0xd3, 0x5d, 0x63, 0x2b, 0xf2, 0x23, 0x98, 0x25, 0xbb,
];

/// The longest connection id QUIC version 1 allows (RFC 9000 §17.2).
pub const MOST_CONNECTION_ID: usize = 20;

/// The Retry Integrity Tag of a QUIC version 1 Retry packet (RFC 9001 §5.8):
/// AES-128-GCM, under the fixed key and nonce, of nothing, with the Retry
/// pseudo-packet (`original_dcid`'s length and bytes, then `retry`, the Retry
/// packet without its tag) as the associated data.
///
/// # Errors
///
/// [`AeadError`] for an `original_dcid` longer than [`MOST_CONNECTION_ID`],
/// or when the provider's AES-128-GCM fails.
pub fn retry_integrity_tag(
    crypto: &Provider,
    original_dcid: &[u8],
    retry: &[u8],
) -> Result<[u8; TAG_LEN], AeadError> {
    let length = u8::try_from(original_dcid.len())
        .ok()
        .filter(|&length| usize::from(length) <= MOST_CONNECTION_ID)
        .ok_or(AeadError)?;
    let mut pseudo = Vec::with_capacity(1 + original_dcid.len() + retry.len());
    pseudo.push(length);
    pseudo.extend_from_slice(original_dcid);
    pseudo.extend_from_slice(retry);
    let mut sealed = Vec::with_capacity(TAG_LEN);
    crypto
        .aes128_gcm
        .seal(&RETRY_KEY, &RETRY_NONCE, &pseudo, &mut sealed)?;
    sealed.as_slice().try_into().map_err(|_| AeadError)
}
