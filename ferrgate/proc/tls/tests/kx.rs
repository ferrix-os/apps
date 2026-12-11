//! The hybrid group of `ferrgate-tlsglue` at the key-exchange level: client
//! and server agree on 64 bytes, ML-KEM's first; malformed shares and a bad
//! ML-KEM key are refused.

#[cfg(test)]
mod common;

#[cfg(test)]
mod tests {
    use rustls::NamedGroup;

    use crate::common::provider;

    #[test]
    fn client_and_server_agree_on_ml_kem_then_x25519() {
        let group = provider().kx_groups[0];
        assert_eq!(group.name(), NamedGroup::X25519MLKEM768);
        let client = group.start().unwrap();
        assert_eq!(client.pub_key().len(), 1184 + 32);
        let server = group.start_and_complete(client.pub_key()).unwrap();
        assert_eq!(server.pub_key.len(), 1088 + 32);
        let server_secret = server.secret.secret_bytes().to_vec();
        let client_secret = client.complete(&server.pub_key).unwrap();
        assert_eq!(client_secret.secret_bytes(), server_secret.as_slice());
        assert_eq!(server_secret.len(), 64);
    }

    #[test]
    fn malformed_shares_are_refused() {
        let group = provider().kx_groups[0];
        assert!(group.start_and_complete(&[0; 32]).is_err());
        assert!(group.start_and_complete(&[0; 1216 + 1]).is_err());
        // An encapsulation key failing FIPS 203's modulus check.
        let mut bad = vec![0xff; 1184];
        bad.extend_from_slice(&[9; 32]);
        assert!(group.start_and_complete(&bad).is_err());
        // A low-order X25519 point with a good ML-KEM key.
        let client = group.start().unwrap();
        let mut share = client.pub_key()[..1184].to_vec();
        share.extend_from_slice(&[0; 32]);
        assert!(group.start_and_complete(&share).is_err());
        assert!(client.complete(&[0; 10]).is_err());
    }
}
