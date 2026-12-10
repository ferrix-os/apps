//! The key never leaves the key holder (TLS.md §5, THREAT-MODEL §6): every
//! byte that crosses the signing channel during handshakes is tapped and
//! searched for the key; the TLS side cannot get a signature over bytes it
//! chose; and the TLS process's library does not link the key holder's.

#[cfg(test)]
mod common;

#[cfg(test)]
mod tests {
    use ferrgate_keyproto::{KeyChannel, Request};
    use ferrgate_tls::conn::Phase;
    use ferrgate_tls::signer::RemoteKey;
    use rustls::SignatureScheme;
    use rustls::sign::SigningKey;

    use crate::common::{KEY, LEAF, LEAF_KEY, client_config, der, handshake, provider, server};

    /// Whether `needle` occurs in `haystack`.
    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack
            .windows(needle.len())
            .any(|window| window == needle)
    }

    #[test]
    fn nothing_that_crosses_the_channel_carries_the_key() {
        let (config, channel) = server(LEAF, LEAF_KEY);
        let config = config.unwrap();
        for _ in 0..3 {
            let outcome = handshake(client_config(provider()), "ferrgate.test", config.clone());
            assert_eq!(outcome.server.phase(), &Phase::Open);
        }
        let pkcs8 = der(LEAF_KEY);
        let key = ferrgate_keys::pkcs8::parse_p256(&pkcs8).unwrap();
        let scalar: &[u8] = key.scalar.as_slice();
        let tap = channel.tap.lock().unwrap();
        // One PUBLIC and its answer at setup, then a SIGN and its answer
        // per handshake.
        assert_eq!(tap.len(), 2 + 3 * 2);
        for message in tap.iter() {
            assert!(!contains(message, scalar), "the scalar crossed the channel");
            assert!(
                !contains(message, &pkcs8),
                "the key file crossed the channel"
            );
            assert!(
                !contains(message, &scalar[..8]),
                "part of the scalar crossed"
            );
        }
        // Requests are exactly the protocol's two shapes.
        for request in tap.iter().step_by(2) {
            match ferrgate_keyproto::parse_request(request).unwrap() {
                Request::Public { key } => assert_eq!((key, request.len()), (KEY, 4)),
                Request::SignTls13Server {
                    key,
                    transcript_hash,
                } => assert_eq!((key, transcript_hash.len(), request.len()), (KEY, 32, 37)),
            }
        }
    }

    #[test]
    fn the_tls_side_signs_only_certificate_verify_content() {
        let (_, channel) = server(LEAF, LEAF_KEY);
        let key = RemoteKey::connect(channel.clone(), KEY).unwrap();
        let signer = key
            .choose_scheme(&[SignatureScheme::ECDSA_NISTP256_SHA256])
            .unwrap();
        let before = channel.tap.lock().unwrap().len();
        assert!(
            signer
                .sign(b"a CSR, a JWS, anything but a CertificateVerify")
                .is_err()
        );
        let mut long = ferrgate_keyproto::server_verify_content(&[7; 32]);
        long.push(0);
        assert!(signer.sign(&long).is_err());
        // Neither reached the holder.
        assert_eq!(channel.tap.lock().unwrap().len(), before);
        // Schemes other than ECDSA P-256 with SHA-256 get no signer (D-5).
        assert!(
            key.choose_scheme(&[
                SignatureScheme::RSA_PSS_SHA256,
                SignatureScheme::ED25519,
                SignatureScheme::ECDSA_NISTP384_SHA384,
            ])
            .is_none()
        );
    }

    #[test]
    fn a_compromised_tls_side_gets_signatures_over_certificate_verify_content_only() {
        // Asking the holder directly, as code running in fg-tls could: the
        // signature is over the content the holder built, never over the
        // bytes sent.
        let (_, channel) = server(LEAF, LEAF_KEY);
        let chosen = [0x41_u8; 32];
        let request = ferrgate_keyproto::encode_request(&Request::SignTls13Server {
            key: KEY,
            transcript_hash: &chosen,
        })
        .unwrap();
        let response = channel.call(&request).unwrap();
        let signature = ferrgate_keyproto::parse_response(&response)
            .unwrap()
            .unwrap()
            .to_vec();
        let public = ferrgate_keyproto::encode_request(&Request::Public { key: KEY }).unwrap();
        let spki = channel.call(&public).unwrap();
        let spki = ferrgate_keyproto::parse_response(&spki)
            .unwrap()
            .unwrap()
            .to_vec();
        let point = ferrgate_keyproto::p256_point_of_spki(&spki).unwrap();
        let verify = ferrgate_provider_a::PROVIDER.p256_sha256;
        let content = ferrgate_keyproto::server_verify_content(&chosen);
        assert_eq!(verify.verify(point, &content, &signature), Ok(()));
        assert!(verify.verify(point, &chosen, &signature).is_err());
        // An operation the protocol does not have is refused.
        let response = channel.call(&[1, 9, 1, 0]).unwrap();
        assert_eq!(
            ferrgate_keyproto::parse_response(&response),
            Ok(Err(ferrgate_keyproto::Refusal::UnknownOperation))
        );
    }

    #[test]
    fn the_tls_library_does_not_link_the_key_holder_or_a_signer() {
        let manifest = include_str!("../Cargo.toml");
        let dependencies = manifest
            .split("[dependencies]")
            .nth(1)
            .unwrap()
            .split("[dev-dependencies]")
            .next()
            .unwrap();
        for forbidden in ["ferrgate-keys", "libcrux", "provider-a", "rand"] {
            assert!(
                !dependencies.contains(forbidden),
                "fg-tls's library depends on {forbidden}"
            );
        }
    }
}
