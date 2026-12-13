//! The test client's TLS 1.3: a rustls client over the unbuffered API, the
//! server's leaf pinned (the test chain's), its CertificateVerify checked
//! with provider A's ECDSA P-384. Adapted from d11t's `fg-tls-selftest`
//! client (`tests/guest-tls`), for a client that runs over its own TCP.

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{ClientConnectionData, UnbufferedClientConnection};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::time_provider::TimeProvider;
use rustls::unbuffered::{
    ConnectionState, EncodeError, InsufficientSizeError, UnbufferedStatus, WriteTraffic,
};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};

/// The name the client asks for, which the test leaf carries.
pub const NAME: &str = "ferrgate.test";

/// A TLS 1.3 client.
pub struct Client {
    conn: UnbufferedClientConnection,
    /// Ciphertext from the server, not yet read.
    pub incoming: Vec<u8>,
    /// Ciphertext for the server.
    pub outgoing: Vec<u8>,
    /// Plaintext to send once the handshake allows.
    pub send: Vec<u8>,
    /// Plaintext read.
    pub received: Vec<u8>,
    /// Whether the handshake ended and traffic may flow.
    pub established: bool,
    /// Whether the server closed.
    pub closed: bool,
}

impl core::fmt::Debug for Client {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Client")
            .field("established", &self.established)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// A client for [`NAME`] offering `http/1.1`, pinned to `leaf` (DER).
    ///
    /// # Errors
    ///
    /// rustls's refusal, as text.
    pub fn new(
        provider: CryptoProvider,
        time: Arc<dyn TimeProvider>,
        leaf: Vec<u8>,
    ) -> Result<Self, String> {
        Self::named(provider, time, leaf, NAME)
    }

    /// The same, asking for `name` in its SNI.
    ///
    /// # Errors
    ///
    /// rustls's refusal, as text.
    pub fn named(
        provider: CryptoProvider,
        time: Arc<dyn TimeProvider>,
        leaf: Vec<u8>,
        name: &str,
    ) -> Result<Self, String> {
        let mut config = pinned(provider, time, leaf)?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let name = ServerName::try_from(String::from(name))
            .map_err(|_| String::from("client: the name"))?;
        let conn = UnbufferedClientConnection::new(Arc::new(config), name)
            .map_err(|error| format!("client: {error:?}"))?;
        Ok(Self {
            conn,
            incoming: Vec::new(),
            outgoing: Vec::new(),
            send: Vec::new(),
            received: Vec::new(),
            established: false,
            closed: false,
        })
    }

    /// The key exchange group agreed, by name, once it is.
    #[must_use]
    pub fn group(&self) -> Option<String> {
        self.conn
            .negotiated_key_exchange_group()
            .map(|group| format!("{:?}", group.name()))
    }

    /// The cipher suite agreed, by name, once it is.
    #[must_use]
    pub fn suite(&self) -> Option<String> {
        self.conn
            .negotiated_cipher_suite()
            .map(|suite| format!("{:?}", suite.suite()))
    }

    /// Run rustls until it waits.
    ///
    /// # Errors
    ///
    /// rustls's error, as text: the server refused or failed the handshake.
    pub fn step(&mut self) -> Result<(), String> {
        loop {
            let UnbufferedStatus { mut discard, state } =
                self.conn.process_tls_records(&mut self.incoming);
            let mut again = true;
            match state.map_err(|error| format!("{error:?}"))? {
                ConnectionState::EncodeTlsData(mut encode) => {
                    encode_into(&mut self.outgoing, |buffer| encode.encode(buffer));
                }
                ConnectionState::TransmitTlsData(transmit) => transmit.done(),
                ConnectionState::ReadTraffic(mut read) => {
                    while let Some(record) = read.next_record() {
                        let record = record.map_err(|error| format!("{error:?}"))?;
                        discard = discard.saturating_add(record.discard);
                        self.received.extend_from_slice(record.payload);
                    }
                }
                ConnectionState::WriteTraffic(mut write) => {
                    self.established = true;
                    let data = core::mem::take(&mut self.send);
                    encrypt(&mut self.outgoing, &data, &mut write);
                    again = false;
                }
                ConnectionState::PeerClosed => {
                    self.closed = true;
                    again = false;
                }
                _ => again = false,
            }
            let discard = discard.min(self.incoming.len());
            let _ = self.incoming.drain(..discard);
            if !again {
                return Ok(());
            }
        }
    }
}

/// The DER of the first PEM block in `text`.
#[must_use]
pub fn pem(text: &str) -> Vec<u8> {
    let mut bits = 0_u32;
    let mut count = 0_u32;
    let mut out = Vec::new();
    let body = text
        .lines()
        .skip_while(|line| !line.starts_with("-----BEGIN"))
        .skip(1)
        .take_while(|line| !line.starts_with("-----END"));
    for byte in body.flat_map(str::bytes) {
        let value = match byte {
            b'A'..=b'Z' => byte.wrapping_sub(b'A'),
            b'a'..=b'z' => byte.wrapping_sub(b'a').wrapping_add(26),
            b'0'..=b'9' => byte.wrapping_sub(b'0').wrapping_add(52),
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        };
        bits = bits.wrapping_shl(6) | u32::from(value);
        count = count.saturating_add(6);
        if count >= 8 {
            count = count.saturating_sub(8);
            out.push(u8::try_from(bits.wrapping_shr(count) & 0xff).unwrap_or(0));
        }
    }
    out
}

/// Encrypt `data`, if any, onto `outgoing`.
fn encrypt(
    outgoing: &mut Vec<u8>,
    data: &[u8],
    write: &mut WriteTraffic<'_, ClientConnectionData>,
) {
    if data.is_empty() {
        return;
    }
    encode_into(outgoing, |buffer| {
        write
            .encrypt(data, buffer)
            .map_err(|_| EncodeError::AlreadyEncoded)
    });
}

/// Append what `write` writes to `outgoing`, growing the space it gets.
fn encode_into(
    outgoing: &mut Vec<u8>,
    mut write: impl FnMut(&mut [u8]) -> Result<usize, EncodeError>,
) {
    let mut space = 4096;
    loop {
        let start = outgoing.len();
        outgoing.resize(start.saturating_add(space), 0);
        let result = write(outgoing.get_mut(start..).unwrap_or_default());
        match result {
            Ok(written) => {
                outgoing.truncate(start.saturating_add(written));
                return;
            }
            Err(EncodeError::InsufficientSize(InsufficientSizeError { required_size }))
                if required_size > space =>
            {
                outgoing.truncate(start);
                space = required_size;
            }
            Err(_) => {
                outgoing.truncate(start);
                return;
            }
        }
    }
}

/// The client's verifier: the test leaf, pinned.
#[derive(Debug)]
struct Pinned {
    leaf: Vec<u8>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if end_entity.as_ref() == self.leaf.as_slice() {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::UnknownIssuer,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::PeerIncompatible(
            rustls::PeerIncompatible::Tls12NotOffered,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

/// The same pinned leaf and provider policy for the QUIC test.
pub fn pinned(
    provider: CryptoProvider,
    time: Arc<dyn TimeProvider>,
    leaf: Vec<u8>,
) -> Result<ClientConfig, String> {
    let algorithms = provider.signature_verification_algorithms;
    let config = ClientConfig::builder_with_details(Arc::new(provider), time)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|error| format!("client: {error:?}"))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Pinned { leaf, algorithms }))
        .with_no_client_auth();
    Ok(config)
}
