//! QUIC v1 TLS over reassembled CRYPTO data, using the host-only rustls
//! connection API. No UDP listener or HTTP/3 stream handling is involved.

#[cfg(test)]
mod common;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ferrgate_keyproto::{Request, parse_request, parse_response};
    use rustls::quic::{
        ClientConnection, Connection, KeyChange, Keys, ServerConnection, Space, Version,
    };
    use rustls::{AlertDescription, Error, NamedGroup, PeerIncompatible, ProtocolVersion};

    use crate::common::{
        KEY, LEAF, LEAF_KEY, TestRandom, ThreadChannel, client_config, provider, server,
    };

    // initial_source_connection_id and initial_max_data, plus the server's
    // original_destination_connection_id. TLS carries these as opaque bytes.
    const CLIENT_PARAMS: &[u8] = &[0x0f, 4, 1, 2, 3, 4, 0x04, 1, 32];
    const SERVER_PARAMS: &[u8] = &[
        0x00, 8, 1, 2, 3, 4, 5, 6, 7, 8, 0x0f, 4, 5, 6, 7, 8, 0x04, 1, 48,
    ];

    fn endpoints(
        mut config: rustls::ClientConfig,
        alpn: &[u8],
    ) -> (Connection, Connection, Arc<ThreadChannel>) {
        config.alpn_protocols = vec![alpn.to_vec()];
        let client = ClientConnection::new(
            Arc::new(config),
            Version::V1,
            "ferrgate.test".try_into().unwrap(),
            CLIENT_PARAMS.to_vec(),
        )
        .unwrap();
        let (config, holder) = server(LEAF, LEAF_KEY);
        let mut config = config.unwrap();
        // Only this QUIC fixture offers h3. Keep the stream listener's
        // certificate resolver, remote signer, provider and TLS policy.
        Arc::get_mut(&mut config).unwrap().alpn_protocols = vec![b"h3".to_vec()];
        let server = ServerConnection::new(config, Version::V1, SERVER_PARAMS.to_vec()).unwrap();
        (client.into(), server.into(), holder)
    }

    fn client_hello(client: &mut Connection, server: &mut Connection) -> Result<(), Error> {
        let mut hello = Vec::new();
        assert!(client.write_hs(&mut hello).is_none());
        assert!(!hello.is_empty());
        server.read_hs_in_space(&hello, Space::Initial)
    }

    // Test the matching packet keys at each level, independently of framing.
    fn check_keys(sender: &Keys, receiver: &Keys) {
        let header = b"associated data";
        let mut packet = b"payload".to_vec();
        let tag = sender
            .local
            .packet
            .encrypt_in_place(0, header, &mut packet)
            .unwrap();
        packet.extend_from_slice(tag.as_ref());
        assert_eq!(
            receiver
                .remote
                .packet
                .decrypt_in_place(0, header, &mut packet)
                .unwrap(),
            b"payload"
        );
    }

    fn finished(sender: &mut Connection, receiver: &mut Connection) -> Keys {
        let mut flight = Vec::new();
        let Some(KeyChange::OneRtt { keys, .. }) = sender.write_hs(&mut flight) else {
            panic!("expected 1-RTT keys after Finished");
        };
        assert!(!flight.is_empty());
        receiver
            .read_hs_in_space(&flight, Space::Handshake)
            .unwrap();
        keys
    }

    #[test]
    fn hybrid_h3_with_the_held_p384_key() {
        let (mut client, mut server, holder) = endpoints(client_config(provider()), b"h3");
        client_hello(&mut client, &mut server).unwrap();

        // ServerHello is still Initial. The client also switches keys here,
        // without sending any CRYPTO data of its own.
        let mut hello = Vec::new();
        let Some(KeyChange::Handshake { keys: server_hs }) = server.write_hs(&mut hello) else {
            panic!("expected server Handshake keys");
        };
        client.read_hs_in_space(&hello, Space::Initial).unwrap();
        let mut pending = Vec::new();
        let Some(KeyChange::Handshake { keys: client_hs }) = client.write_hs(&mut pending) else {
            panic!("expected client Handshake keys");
        };
        assert!(pending.is_empty());
        check_keys(&server_hs, &client_hs);
        check_keys(&client_hs, &server_hs);

        let server_keys = finished(&mut server, &mut client);
        let client_keys = finished(&mut client, &mut server);
        check_keys(&client_keys, &server_keys);
        check_keys(&server_keys, &client_keys);
        for (peer, params) in [(&client, SERVER_PARAMS), (&server, CLIENT_PARAMS)] {
            assert!(!peer.is_handshaking());
            assert!(peer.zero_rtt_keys().is_none());
            assert_eq!(peer.protocol_version(), Some(ProtocolVersion::TLSv1_3));
            assert_eq!(
                peer.negotiated_key_exchange_group().map(|g| g.name()),
                Some(NamedGroup::X25519MLKEM768)
            );
            assert_eq!(peer.alpn_protocol(), Some(b"h3".as_slice()));
            assert_eq!(peer.quic_transport_parameters(), Some(params));
        }

        // One PUBLIC exchange at setup, then one remote CertificateVerify.
        let tap = holder.tap.lock().unwrap();
        assert_eq!(tap.len(), 4);
        let spki = parse_response(&tap[1]).unwrap().unwrap();
        let point = ferrgate_keyproto::p384_point_of_spki(spki).unwrap();
        let Request::SignTls13Server {
            key,
            transcript_hash,
        } = parse_request(&tap[2]).unwrap()
        else {
            panic!("expected a signing request");
        };
        assert_eq!(key, KEY);
        let content = ferrgate_keyproto::server_verify_content(transcript_hash);
        let signature = parse_response(&tap[3]).unwrap().unwrap();
        assert_eq!(
            ferrgate_provider_a::PROVIDER
                .p384_sha384
                .verify(point, &content, signature),
            Ok(())
        );
    }

    #[test]
    fn h2_is_rejected_before_signing() {
        let (mut client, mut server, holder) = endpoints(client_config(provider()), b"h2");
        assert_eq!(
            client_hello(&mut client, &mut server),
            Err(Error::NoApplicationProtocol)
        );
        assert_eq!(
            server.alert(),
            Some(AlertDescription::NoApplicationProtocol)
        );
        assert_eq!(holder.tap.lock().unwrap().len(), 2);
    }

    #[test]
    fn classical_x25519_is_rejected_before_signing() {
        let mut classical = provider();
        classical.kx_groups = vec![ferrgate_tlsglue::x25519_group(
            &ferrgate_provider_a::PROVIDER,
            TestRandom::leaked(),
        )];
        let (mut client, mut server, holder) = endpoints(client_config(classical), b"h3");
        assert_eq!(
            client_hello(&mut client, &mut server),
            Err(Error::PeerIncompatible(
                PeerIncompatible::NoKxGroupsInCommon
            ))
        );
        assert_eq!(server.alert(), Some(AlertDescription::HandshakeFailure));
        assert_eq!(holder.tap.lock().unwrap().len(), 2);
    }
}
