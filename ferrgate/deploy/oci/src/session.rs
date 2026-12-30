//! The machine's login, and the signature it is for.

use alloc::string::String;
use alloc::vec::Vec;
use alloc::{format, vec};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use ferrgate_crypto::Random;
use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::SeedableRng as _;
use rsa::pkcs1::DecodeRsaPrivateKey as _;
use rsa::pkcs8::{DecodePrivateKey as _, EncodePublicKey as _};
use rsa::{Pkcs1v15Sign, RsaPrivateKey};
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use crate::{Client, Error, Network, Result, Service, Settings, Stream as _, http, what};

/// How long a token is used, seconds: Oracle's storage takes one for about 20
/// minutes.
const FRESH: u64 = 900;
/// The longest metadata answer.
const LONGEST: usize = 16_384;

/// A login: the token, and the key that speaks for it.
pub struct Session {
    key: RsaPrivateKey,
    token: Zeroizing<String>,
    random: ChaCha20Rng,
    issued: u64,
}

impl core::fmt::Debug for Session {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Session")
            .field("issued", &self.issued)
            .finish_non_exhaustive()
    }
}

/// Log in: the machine's own certificate and key from its metadata service,
/// exchanged at the identity service for a token bound to a key made here.
///
/// # Errors
///
/// The step that failed.
pub fn login(
    network: &mut impl Network,
    client: &Client,
    settings: &Settings,
    random: &dyn Random,
) -> Result<Session> {
    let mut seed = Zeroizing::new([0_u8; 32]);
    random
        .fill(seed.as_mut())
        .map_err(what("no random bytes"))?;
    let mut random = ChaCha20Rng::from_seed(*seed);

    let certificate = der(&metadata(network, settings, "cert")?)?;
    let tenancy = tenancy(&certificate)?;
    let intermediate = der(&metadata(network, settings, "intermediate")?)?;
    let machine = der(&metadata(network, settings, "key")?)?;
    let machine = RsaPrivateKey::from_pkcs8_der(&machine)
        .or_else(|_| RsaPrivateKey::from_pkcs1_der(&machine))
        .map_err(what("the machine's key is not RSA"))?;

    let key = RsaPrivateKey::new(&mut random, 2048).map_err(what("no session key"))?;
    let public = key
        .to_public_key()
        .to_public_key_der()
        .map_err(what("the session key does not encode"))?;
    let body = format!(
        r#"{{"certificate":"{}","intermediateCertificates":["{}"],"publicKey":"{}"}}"#,
        BASE64.encode(&*certificate),
        BASE64.encode(&*intermediate),
        BASE64.encode(public.as_bytes()),
    );
    // The certificate's fingerprint, which Oracle names it by, is SHA-1.
    let print: Vec<String> = sha1::Sha1::digest(&*certificate)
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect();
    let id = format!("{tenancy}/fed-x509/{}", print.join(":"));
    let (host, _) = &settings.identity;
    let date = date(network.clock())?;
    let hash = BASE64.encode(Sha256::digest(body.as_bytes()));
    let length = body.len();
    let authorization = authorization(
        &machine,
        &mut random,
        &id,
        "date (request-target) content-length content-type x-content-sha256",
        &format!(
            "date: {date}\n(request-target): post /v1/x509\ncontent-length: {length}\ncontent-type: application/json\nx-content-sha256: {hash}"
        ),
    )?;
    let request = Zeroizing::new(format!(
        "POST /v1/x509 HTTP/1.1\r\nHost: {host}\r\nDate: {date}\r\nContent-Length: {length}\r\nContent-Type: application/json\r\nx-content-sha256: {hash}\r\nAuthorization: {}\r\nConnection: close\r\n\r\n{body}",
        *authorization
    ));
    let mut link = client.link(host)?;
    let reply = link.request(&mut network.open(Service::Identity)?, request.as_bytes())?;
    let token = value(&reply, "/token")?;
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-_.=".contains(&byte);
    if token.is_empty() || token.len() > 12_288 || !token.bytes().all(plain) {
        return Err(Error::What("the token is not one"));
    }
    Ok(Session {
        key,
        token,
        random,
        issued: network.clock(),
    })
}

impl Session {
    /// Whether its token is still good to use at `now`.
    #[must_use]
    pub fn fresh(&self, now: u64) -> bool {
        now.checked_sub(self.issued).is_some_and(|age| age < FRESH)
    }

    /// The `Authorization` of a request: the session key's signature over the
    /// named headers.
    pub(crate) fn authorize(&mut self, headers: &str, signed: &str) -> Result<Zeroizing<String>> {
        let id = Zeroizing::new(format!("ST${}", *self.token));
        authorization(&self.key, &mut self.random, &id, headers, signed)
    }

    /// The vault's ECDSA P-384 signature over a SHA-384 `digest`, DER, by the
    /// key the settings call `key`. `ask`
    /// carries the request to the vault and brings its reply's body back.
    ///
    /// # Errors
    ///
    /// `ask`'s, or a reply that is no signature by the settings' key.
    pub fn sign_digest(
        &mut self,
        settings: &Settings,
        key: &str,
        now: u64,
        digest: &[u8; 48],
        ask: impl FnOnce(&[u8]) -> Result<Zeroizing<Vec<u8>>>,
    ) -> Result<Vec<u8>> {
        const PATH: &str = "/20180608/sign";
        let (host, _) = &settings.vault;
        let date = date(now)?;
        let body = format!(
            r#"{{"keyId":"{key}","message":"{}","messageType":"DIGEST","signingAlgorithm":"ECDSA_SHA_384"}}"#,
            BASE64.encode(digest)
        );
        let hash = BASE64.encode(Sha256::digest(body.as_bytes()));
        let length = body.len();
        let authorization = self.authorize(
            "date (request-target) host content-length content-type x-content-sha256",
            &format!(
                "date: {date}\n(request-target): post {PATH}\nhost: {host}\ncontent-length: {length}\ncontent-type: application/json\nx-content-sha256: {hash}"
            ),
        )?;
        let request = Zeroizing::new(format!(
            "POST {PATH} HTTP/1.1\r\nHost: {host}\r\nDate: {date}\r\nContent-Length: {length}\r\nContent-Type: application/json\r\nx-content-sha256: {hash}\r\nAuthorization: {}\r\n\r\n{body}",
            *authorization
        ));
        let reply = ask(request.as_bytes())?;
        if *value(&reply, "/keyId")? != key {
            return Err(Error::What("another key's signature"));
        }
        let signature = BASE64
            .decode(value(&reply, "/signature")?.as_bytes())
            .map_err(what("the signature is not base64"))?;
        // One DER sequence of a P-384 signature's size, and nothing behind it.
        match signature.as_slice() {
            [0x30, length, rest @ ..]
                if usize::from(*length) == rest.len() && (6..=102).contains(&rest.len()) =>
            {
                Ok(signature)
            }
            _ => Err(Error::What("the signature is not one")),
        }
    }
}

/// One of the machine's identity files.
fn metadata(
    network: &mut impl Network,
    settings: &Settings,
    file: &str,
) -> Result<Zeroizing<Vec<u8>>> {
    let ([a, b, c, d], _) = settings.metadata;
    let mut stream = network.open(Service::Metadata)?;
    stream.send(
        format!("GET /opc/v2/identity/{file}.pem HTTP/1.1\r\nHost: {a}.{b}.{c}.{d}\r\nAuthorization: Bearer Oracle\r\nConnection: close\r\n\r\n")
            .as_bytes(),
    )?;
    let mut data = Zeroizing::new(Vec::new());
    let mut chunk = Zeroizing::new(vec![0_u8; 2048]);
    while data.len() < LONGEST {
        let count = stream.receive(&mut chunk)?;
        if count == 0 {
            break;
        }
        data.extend_from_slice(chunk.get(..count).unwrap_or(&[]));
        if let Some(body) = http::body(&data)? {
            return Ok(body);
        }
    }
    Err(Error::What("the metadata service's answer is not whole"))
}

/// The first PEM block's bytes.
fn der(pem: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    let text = core::str::from_utf8(pem).map_err(what("an identity file is not text"))?;
    let base64: Zeroizing<String> = Zeroizing::new(
        text.lines()
            .skip_while(|line| !line.starts_with("-----BEGIN"))
            .skip(1)
            .take_while(|line| !line.starts_with("-----END"))
            .map(str::trim)
            .collect(),
    );
    BASE64
        .decode(base64.as_bytes())
        .map(Zeroizing::new)
        .map_err(what("an identity file is not PEM"))
}

/// The tenancy's id, which the machine's certificate names.
fn tenancy(certificate: &[u8]) -> Result<&str> {
    const PREFIX: &[u8] = b"ocid1.tenancy.oc1..";
    let missing = Error::What("the certificate names no tenancy");
    let at = certificate
        .windows(PREFIX.len())
        .position(|window| window == PREFIX)
        .ok_or(missing)?;
    let id = certificate.get(at..at + PREFIX.len() + 60).ok_or(missing)?;
    if !id.iter().skip(PREFIX.len()).all(u8::is_ascii_alphanumeric) {
        return Err(missing);
    }
    core::str::from_utf8(id).map_err(|_| missing)
}

pub(crate) fn date(now: u64) -> Result<String> {
    let date = ferrgate_http1::HttpDate::from_unix(now);
    String::from_utf8(date.as_bytes().to_vec()).map_err(what("no date"))
}

/// Oracle's request signature: RSA with SHA-256 over the named headers.
fn authorization(
    key: &RsaPrivateKey,
    random: &mut ChaCha20Rng,
    id: &str,
    headers: &str,
    signed: &str,
) -> Result<Zeroizing<String>> {
    let hash = Sha256::digest(signed.as_bytes());
    let signature = key
        .sign_with_rng(random, Pkcs1v15Sign::new::<Sha256>(), &hash)
        .map_err(what("the request did not sign"))?;
    Ok(Zeroizing::new(format!(
        "Signature version=\"1\",keyId=\"{id}\",algorithm=\"rsa-sha256\",headers=\"{headers}\",signature=\"{}\"",
        BASE64.encode(signature)
    )))
}

/// The string at `path` in a JSON reply.
fn value(data: &[u8], path: &str) -> Result<Zeroizing<String>> {
    let mut read: serde_json::Value =
        serde_json::from_slice(data).map_err(what("a reply is not JSON"))?;
    match read.pointer_mut(path).map(serde_json::Value::take) {
        Some(serde_json::Value::String(text)) => Ok(Zeroizing::new(text)),
        _ => Err(Error::What("a reply lacks what was asked")),
    }
}
