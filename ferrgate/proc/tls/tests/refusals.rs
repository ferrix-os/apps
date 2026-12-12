//! What `fg-tls` refuses: ClientHellos OpenSSL 3.5.5's `s_client` sent
//! (TLS 1.2 only; TLS 1.3 offering only X25519, or only P-256; the hybrid
//! with only RSA-PSS signatures), a client accepting no ECDSA signature,
//! and certificates or keys outside D-5 at setup.

#[cfg(test)]
mod common;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ferrgate_tls::SetupError;
    use ferrgate_tls::conn::{Failure, Phase, TlsConnection};
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use rustls::{AlertDescription, DigitallySignedStruct, SignatureScheme};

    use crate::common::{
        LEAF, LEAF_KEY, OTHER_KEY, RSA, client_config, failed, handshake, hex, provider, server,
    };

    /// The server's answer to one OpenSSL ClientHello: its phase, and the
    /// alert's description byte if it sent a plaintext alert.
    fn answer(fixture: &str) -> (Phase, Option<u8>) {
        let mut connection = TlsConnection::new(server(LEAF, LEAF_KEY).0.unwrap()).unwrap();
        connection.receive(&hex(fixture));
        let out = connection.take_outgoing();
        // A plaintext alert record: 15 03 0x 00 02 <level> <description>.
        let alert = match out.as_slice() {
            [0x15, 0x03, _, 0x00, 0x02, 0x02, description, ..] => Some(*description),
            _ => None,
        };
        (connection.phase().clone(), alert)
    }

    /// `handshake_failure`'s and `protocol_version`'s codes.
    const HANDSHAKE_FAILURE: u8 = 40;
    const PROTOCOL_VERSION: u8 = 70;

    #[test]
    fn tls_1_2_is_refused() {
        let (phase, alert) = answer(include_str!("data/hello-tls12.hex"));
        assert!(matches!(phase, Phase::Failed(Failure::Tls(_))), "{phase:?}");
        assert_eq!(alert, Some(PROTOCOL_VERSION));
    }

    #[test]
    fn classical_groups_are_refused() {
        for fixture in [
            include_str!("data/hello-x25519.hex"),
            include_str!("data/hello-p256.hex"),
        ] {
            let (phase, alert) = answer(fixture);
            assert_eq!(
                phase,
                Phase::Failed(Failure::Tls(rustls::Error::PeerIncompatible(
                    rustls::PeerIncompatible::NoKxGroupsInCommon
                )))
            );
            assert_eq!(alert, Some(HANDSHAKE_FAILURE));
        }
    }

    #[test]
    fn a_client_without_ecdsa_p384_signatures_is_refused() {
        // OpenSSL offering the hybrid but only RSA-PSS signatures. Its key
        // share is the hybrid's, so the refusal is the signature's.
        let (phase, alert) = answer(include_str!("data/hello-rsasig.hex"));
        assert_eq!(
            phase,
            Phase::Failed(Failure::Tls(rustls::Error::PeerIncompatible(
                rustls::PeerIncompatible::NoSignatureSchemesInCommon
            )))
        );
        // rustls picks the signature after its ServerHello, so this alert
        // goes out encrypted under the handshake keys: no plaintext alert.
        // The client below reads it.
        assert_eq!(alert, None);

        // And rustls on provider A told to accept only RSA-PSS.
        let mut config = client_config(provider());
        config
            .dangerous()
            .set_certificate_verifier(Arc::new(RsaOnly));
        let outcome = handshake(config, "ferrgate.test", server(LEAF, LEAF_KEY).0.unwrap());
        assert!(failed(&outcome.server));
        assert_eq!(
            outcome.client_error,
            Some(rustls::Error::AlertReceived(
                AlertDescription::HandshakeFailure
            ))
        );
    }

    #[test]
    fn a_record_that_is_not_a_client_hello_is_refused_before_rustls() {
        let mut connection = TlsConnection::new(server(LEAF, LEAF_KEY).0.unwrap()).unwrap();
        connection.receive(b"GET / HTTP/1.1\r\n\r\n");
        assert_eq!(
            connection.phase(),
            &Phase::Failed(Failure::Hello("first record is not a handshake record"))
        );
        assert!(connection.take_outgoing().is_empty());
    }

    #[test]
    fn a_legacy_leaf_is_refused_at_setup() {
        assert_eq!(
            server(include_str!("data/p256.pem"), LEAF_KEY).0.err(),
            Some(SetupError::NotP384Certificate)
        );
    }

    #[test]
    fn an_rsa_certificate_is_refused_at_setup() {
        assert_eq!(
            server(RSA, LEAF_KEY).0.err(),
            Some(SetupError::RsaCertificate)
        );
    }

    #[test]
    fn a_certificate_for_another_key_is_refused_at_setup() {
        assert_eq!(
            server(LEAF, OTHER_KEY).0.err(),
            Some(SetupError::KeyMismatch)
        );
    }

    /// A verifier that offers only RSA-PSS signatures.
    #[derive(Debug)]
    struct RsaOnly;

    impl ServerCertVerifier for RsaOnly {
        fn verify_server_cert(
            &self,
            _end_entity: &CertificateDer<'_>,
            _intermediates: &[CertificateDer<'_>],
            _server_name: &ServerName<'_>,
            _ocsp_response: &[u8],
            _now: UnixTime,
        ) -> Result<ServerCertVerified, rustls::Error> {
            Ok(ServerCertVerified::assertion())
        }

        fn verify_tls12_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Err(rustls::Error::General("no TLS 1.2".into()))
        }

        fn verify_tls13_signature(
            &self,
            _message: &[u8],
            _cert: &CertificateDer<'_>,
            _dss: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, rustls::Error> {
            Err(rustls::Error::General("never reached".into()))
        }

        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            vec![SignatureScheme::RSA_PSS_SHA256]
        }
    }
}
