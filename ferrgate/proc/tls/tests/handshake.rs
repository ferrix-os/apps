//! `fg-tls` against a rustls client on provider A, in memory, with the key
//! holder on a thread of its own: the profile of TLS.md §2 as decided
//! (D-2, D-4, D-5), and the refusals it implies.

#[cfg(test)]
mod common;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ferrgate_tls::conn::{Failure, Phase};
    use rustls::{AlertDescription, CipherSuite, NamedGroup, PeerIncompatible};

    use crate::common::{
        LEAF, LEAF_KEY, TestRandom, client_config, failed, handshake, provider, pump, server,
    };

    /// A clock that knows no date, as a ticket's age needs none.
    #[derive(Debug)]
    struct Uptime;

    impl rustls::time_provider::TimeProvider for Uptime {
        fn current_time(&self) -> Option<rustls::pki_types::UnixTime> {
            let up = std::time::Duration::from_secs(5);
            Some(rustls::pki_types::UnixTime::since_unix_epoch(up))
        }
    }

    /// The server's configuration over the leaf and its key.
    fn config() -> Arc<rustls::ServerConfig> {
        server(LEAF, LEAF_KEY).0.unwrap()
    }

    #[test]
    fn hybrid_handshake_with_the_held_key_and_data_both_ways() {
        let mut outcome = handshake(client_config(provider()), "ferrgate.test", config());
        assert_eq!(outcome.client_error, None);
        assert_eq!(outcome.server.phase(), &Phase::Open);
        assert!(!outcome.client.is_handshaking());
        // D-4: the hybrid, on both sides.
        assert_eq!(
            outcome.server.key_exchange_group(),
            Some(NamedGroup::X25519MLKEM768)
        );
        assert_eq!(
            outcome
                .client
                .negotiated_key_exchange_group()
                .map(|group| group.name()),
            Some(NamedGroup::X25519MLKEM768)
        );
        // The server's order: ChaCha20-Poly1305 first.
        assert_eq!(
            outcome.server.cipher_suite(),
            Some(CipherSuite::TLS13_CHACHA20_POLY1305_SHA256)
        );
        assert_eq!(outcome.server.alpn(), Some(&b"http/1.1"[..]));
        assert_eq!(outcome.server.server_name(), Some("ferrgate.test"));

        // Data both ways, then close.
        use std::io::{Read, Write};
        outcome
            .client
            .writer()
            .write_all(b"GET / HTTP/1.1\r\nHost: ferrgate.test\r\n\r\n")
            .unwrap();
        let mut error = None;
        pump(&mut outcome.client, &mut outcome.server, &mut error);
        assert_eq!(
            outcome.server.take_plaintext(),
            b"GET / HTTP/1.1\r\nHost: ferrgate.test\r\n\r\n"
        );
        outcome
            .server
            .send(b"HTTP/1.1 204 No Content\r\n\r\n")
            .unwrap();
        outcome.server.close();
        pump(&mut outcome.client, &mut outcome.server, &mut error);
        assert_eq!(error, None);
        let mut answer = Vec::new();
        let _ = outcome.client.reader().read_to_end(&mut answer);
        assert_eq!(answer, b"HTTP/1.1 204 No Content\r\n\r\n");
    }

    #[test]
    fn aes_128_gcm_when_the_client_offers_only_it() {
        let mut provider = provider();
        provider
            .cipher_suites
            .retain(|suite| suite.suite() == CipherSuite::TLS13_AES_128_GCM_SHA256);
        let outcome = handshake(client_config(provider), "ferrgate.test", config());
        assert_eq!(outcome.client_error, None);
        assert_eq!(
            outcome.server.cipher_suite(),
            Some(CipherSuite::TLS13_AES_128_GCM_SHA256)
        );
    }

    #[test]
    fn a_wildcard_name_is_served_for_one_label() {
        let outcome = handshake(client_config(provider()), "www.sites.test", config());
        assert_eq!(outcome.client_error, None);
        assert_eq!(outcome.server.server_name(), Some("www.sites.test"));
    }

    #[test]
    fn strict_sni_refuses_an_unknown_name_and_no_name() {
        let outcome = handshake(client_config(provider()), "other.test", config());
        assert!(failed(&outcome.server));
        assert_eq!(
            outcome.client_error,
            Some(rustls::Error::AlertReceived(AlertDescription::AccessDenied))
        );
        let outcome = handshake(client_config(provider()), "a.b.sites.test", config());
        assert!(failed(&outcome.server));

        let mut no_sni = client_config(provider());
        no_sni.enable_sni = false;
        let outcome = handshake(no_sni, "ferrgate.test", config());
        assert!(failed(&outcome.server));
        assert_eq!(outcome.server.server_name(), None);
        assert_eq!(
            outcome.client_error,
            Some(rustls::Error::AlertReceived(AlertDescription::AccessDenied))
        );
    }

    #[test]
    fn a_client_comes_back_without_a_signature_and_with_the_hybrid_exchange() {
        let (config, holder) = server(LEAF, LEAF_KEY);
        let config = ferrgate_tls::sessions::resuming(config.unwrap(), Arc::new(Uptime), 10);
        let client = client_config(provider());
        let mut asked = Vec::new();
        for resumed in [false, true, true] {
            let outcome = handshake(client.clone(), "ferrgate.test", Arc::clone(&config));
            assert_eq!(outcome.client_error, None);
            assert_eq!(outcome.server.phase(), &Phase::Open);
            assert_eq!(outcome.server.resumed(), resumed);
            assert_eq!(
                outcome.server.key_exchange_group(),
                Some(NamedGroup::X25519MLKEM768)
            );
            asked.push(holder.tap.lock().unwrap().len());
        }
        assert!(asked[0] > 0 && asked[2] == asked[0], "{asked:?}");
    }

    #[test]
    fn a_client_offering_only_classical_x25519_is_refused() {
        let mut classical = provider();
        classical.kx_groups = vec![ferrgate_tlsglue::x25519_group(
            &ferrgate_provider_a::PROVIDER,
            TestRandom::leaked(),
        )];
        let outcome = handshake(client_config(classical), "ferrgate.test", config());
        assert_eq!(
            outcome.server.phase(),
            &Phase::Failed(Failure::Tls(rustls::Error::PeerIncompatible(
                PeerIncompatible::NoKxGroupsInCommon
            )))
        );
        assert_eq!(
            outcome.client_error,
            Some(rustls::Error::AlertReceived(
                AlertDescription::HandshakeFailure
            ))
        );
    }

    #[test]
    fn the_server_provider_lists_the_hybrid_alone() {
        let groups: Vec<NamedGroup> = provider()
            .kx_groups
            .iter()
            .map(|group| group.name())
            .collect();
        assert_eq!(groups, [NamedGroup::X25519MLKEM768]);
    }
}
