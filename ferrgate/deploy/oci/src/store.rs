//! The object store, and the site as its publisher signed it.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use ferrgate_crypto::VerifyP384;
use zeroize::Zeroizing;

use crate::{Error, Result, Session, Settings};

/// The site's object, and the certificate chain's.
pub const SITE: &str = "site.fgs";
/// The certificate chain's object, PEM.
pub const CHAIN: &str = "chain.pem";
/// The object that asks for a renewal before it is due: the moment it was asked
/// for, in seconds since the epoch, as text.
pub const RENEW: &str = "renew";
/// The largest object read.
pub const LARGEST: usize = 1_000_000;

/// What a published site begins with.
const MAGIC: &[u8; 8] = b"FGSITE1\n";

/// A published site: when, and its bundle.
///
/// ```text
/// "FGSITE1\n", when it was published (u64, seconds since the epoch),
/// the signature's length (u16), the signature, the bundle
/// ```
///
/// The signature is the publisher's, ECDSA P-384 with SHA-384 over the first
/// sixteen bytes and the bundle. Who can write to the bucket can so bring back
/// an old site to a machine that starts, but never make one.
///
/// # Errors
///
/// It is not whole, or not the publisher's.
pub fn site<'a>(
    object: &'a [u8],
    publisher: &[u8],
    verify: &dyn VerifyP384,
) -> Result<(u64, &'a [u8])> {
    let short = Error::What("the published site is cut short");
    let (head, rest) = object.split_at_checked(16).ok_or(short)?;
    let when = head
        .strip_prefix(MAGIC)
        .and_then(|when| when.try_into().ok())
        .map(u64::from_le_bytes)
        .ok_or(Error::What("the object is not a published site"))?;
    let (length, rest) = rest.split_first_chunk::<2>().ok_or(short)?;
    let (signature, bundle) = rest
        .split_at_checked(usize::from(u16::from_le_bytes(*length)))
        .ok_or(short)?;
    let signed = [head, bundle].concat();
    verify
        .verify(publisher, &signed, signature)
        .map_err(|_| Error::What("the published site is not its publisher's"))?;
    Ok((when, bundle))
}

/// Whether a 404's body says that the object is not there, and not that the
/// bucket is unknown or closed to this machine.
#[must_use]
pub fn is_missing(body: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(body)
        .is_ok_and(|said| said.get("code").and_then(|code| code.as_str()) == Some("ObjectNotFound"))
}

impl Session {
    /// The request for the object `name`, if it is not the one `etag` names.
    ///
    /// # Errors
    ///
    /// No store in the settings, or the request did not sign.
    pub fn fetch(
        &mut self,
        settings: &Settings,
        now: u64,
        name: &str,
        etag: Option<&str>,
    ) -> Result<Zeroizing<Vec<u8>>> {
        let condition = etag
            .map(|etag| format!("If-None-Match: {etag}\r\n"))
            .unwrap_or_default();
        self.object(settings, now, "GET", name, &condition, &[])
    }

    /// The request that writes `body` as the object `name`.
    ///
    /// # Errors
    ///
    /// As [`Self::fetch`]'s.
    pub fn store(
        &mut self,
        settings: &Settings,
        now: u64,
        name: &str,
        body: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>> {
        let framing = format!(
            "Content-Length: {}\r\nContent-Type: application/octet-stream\r\n",
            body.len()
        );
        self.object(settings, now, "PUT", name, &framing, body)
    }

    fn object(
        &mut self,
        settings: &Settings,
        now: u64,
        method: &str,
        name: &str,
        more: &str,
        body: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>> {
        let store = settings.store.as_ref().ok_or(Error::What("no store"))?;
        let host = &store.host.0;
        let path = format!("/n/{}/b/{}/o/{name}", store.namespace, store.bucket);
        let date = crate::session::date(now)?;
        let target = method.to_ascii_lowercase();
        let authorization = self.authorize(
            "date (request-target) host",
            &format!("date: {date}\n(request-target): {target} {path}\nhost: {host}"),
        )?;
        let head: Zeroizing<String> = Zeroizing::new(format!(
            "{method} {path} HTTP/1.1\r\nHost: {host}\r\nDate: {date}\r\n{more}Authorization: {}\r\nConnection: close\r\n\r\n",
            *authorization
        ));
        let mut request = Zeroizing::new(Vec::with_capacity(head.len() + body.len()));
        request.extend_from_slice(head.as_bytes());
        request.extend_from_slice(body);
        Ok(request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use p384::ecdsa::signature::Signer as _;
    use p384::ecdsa::{Signature, SigningKey};

    fn published(when: u64, bundle: &[u8], key: &SigningKey) -> Vec<u8> {
        let head = [MAGIC.as_slice(), &when.to_le_bytes()].concat();
        let signature: Signature = key.sign(&[&head, bundle].concat());
        let signature = signature.to_der();
        let length = u16::try_from(signature.as_bytes().len()).unwrap();
        [
            head.as_slice(),
            &length.to_le_bytes(),
            signature.as_bytes(),
            bundle,
        ]
        .concat()
    }

    #[test]
    fn a_missing_object_is_told_from_a_closed_bucket() {
        assert!(is_missing(br#"{"code":"ObjectNotFound","message":"no"}"#));
        assert!(!is_missing(br#"{"code":"BucketNotFound","message":"no"}"#));
        assert!(!is_missing(b""));
    }

    #[test]
    fn only_the_publishers_site_opens_and_only_as_it_was_signed() {
        let verify = ferrgate_provider_a::PROVIDER.p384_sha384;
        let key = SigningKey::from_slice(&[7; 48]).unwrap();
        let point = key.verifying_key().to_sec1_point(false);
        let other = SigningKey::from_slice(&[8; 48]).unwrap();
        let object = published(77, b"bundle", &key);
        assert_eq!(
            site(&object, point.as_bytes(), verify),
            Ok((77, &b"bundle"[..]))
        );
        let forged = published(77, b"bundle", &other);
        assert!(site(&forged, point.as_bytes(), verify).is_err());
        for at in 0..object.len() {
            let mut changed = object.clone();
            changed[at] ^= 1;
            assert!(site(&changed, point.as_bytes(), verify).is_err(), "{at}");
            assert!(site(&object[..at], point.as_bytes(), verify).is_err());
        }
    }
}
