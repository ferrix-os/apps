//! RFC 9001 Appendix A's sample packet protection, through rustls's QUIC key
//! schedule and this crate's suites over provider A: the Initial keys (A.1),
//! the client's protected Initial (A.2), the server's (A.3), the Retry
//! integrity tag (A.4) and the ChaCha20-Poly1305 short header packet (A.5).
//!
//! The long vectors were cut by a script from the RFC's text as
//! rfc-editor.org serves it (fetched 2026-12-12); the short ones copied from
//! the same text. None is typed from memory.

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use ferrgate_crypto::{Random, RandomFailed};
    use ferrgate_provider_a::PROVIDER;
    use ferrgate_tlsglue::quic::retry_integrity_tag;
    use rustls::crypto::cipher::{AeadKey, Iv};
    use rustls::quic::{self, Keys, Version};
    use rustls::{CipherSuite, Side, SupportedCipherSuite, Tls13CipherSuite};

    /// The client's first Destination Connection ID in every example.
    const DCID: &str = "8394c8f03e515708";

    /// RFC 9001 Appendix A, as fetched from rfc-editor.org.
    const A2_CRYPTO: &str = "060040f1010000ed0303ebf8fa56f12939b9584a3896472ec40bb863cfd3e868\
     04fe3a47f06a2b69484c00000413011302010000c000000010000e00000b6578\
     616d706c652e636f6dff01000100000a00080006001d00170018001000070005\
     04616c706e000500050100000000003300260024001d00209370b2c9caa47fba\
     baf4559fedba753de171fa71f50f1ce15d43e994ec74d748002b000302030400\
     0d0010000e0403050306030203080408050806002d00020101001c0002400100\
     3900320408ffffffffffffffff05048000ffff07048000ffff08011001048000\
     75300901100f088394c8f03e51570806048000ffff";

    /// RFC 9001 Appendix A, as fetched from rfc-editor.org.
    const A2_HEADER: &str = "c300000001088394c8f03e5157080000449e00000002";

    /// RFC 9001 Appendix A, as fetched from rfc-editor.org.
    const A2_PACKET: &str = "c000000001088394c8f03e5157080000449e7b9aec34d1b1c98dd7689fb8ec11\
     d242b123dc9bd8bab936b47d92ec356c0bab7df5976d27cd449f63300099f399\
     1c260ec4c60d17b31f8429157bb35a1282a643a8d2262cad67500cadb8e7378c\
     8eb7539ec4d4905fed1bee1fc8aafba17c750e2c7ace01e6005f80fcb7df6212\
     30c83711b39343fa028cea7f7fb5ff89eac2308249a02252155e2347b63d58c5\
     457afd84d05dfffdb20392844ae812154682e9cf012f9021a6f0be17ddd0c208\
     4dce25ff9b06cde535d0f920a2db1bf362c23e596d11a4f5a6cf3948838a3aec\
     4e15daf8500a6ef69ec4e3feb6b1d98e610ac8b7ec3faf6ad760b7bad1db4ba3\
     485e8a94dc250ae3fdb41ed15fb6a8e5eba0fc3dd60bc8e30c5c4287e53805db\
     059ae0648db2f64264ed5e39be2e20d82df566da8dd5998ccabdae053060ae6c\
     7b4378e846d29f37ed7b4ea9ec5d82e7961b7f25a9323851f681d582363aa5f8\
     9937f5a67258bf63ad6f1a0b1d96dbd4faddfcefc5266ba6611722395c906556\
     be52afe3f565636ad1b17d508b73d8743eeb524be22b3dcbc2c7468d54119c74\
     68449a13d8e3b95811a198f3491de3e7fe942b330407abf82a4ed7c1b311663a\
     c69890f4157015853d91e923037c227a33cdd5ec281ca3f79c44546b9d90ca00\
     f064c99e3dd97911d39fe9c5d0b23a229a234cb36186c4819e8b9c5927726632\
     291d6a418211cc2962e20fe47feb3edf330f2c603a9d48c0fcb5699dbfe58964\
     25c5bac4aee82e57a85aaf4e2513e4f05796b07ba2ee47d80506f8d2c25e50fd\
     14de71e6c418559302f939b0e1abd576f279c4b2e0feb85c1f28ff18f58891ff\
     ef132eef2fa09346aee33c28eb130ff28f5b766953334113211996d20011a198\
     e3fc433f9f2541010ae17c1bf202580f6047472fb36857fe843b19f5984009dd\
     c324044e847a4f4a0ab34f719595de37252d6235365e9b84392b061085349d73\
     203a4a13e96f5432ec0fd4a1ee65accdd5e3904df54c1da510b0ff20dcc0c77f\
     cb2c0e0eb605cb0504db87632cf3d8b4dae6e705769d1de354270123cb11450e\
     fc60ac47683d7b8d0f811365565fd98c4c8eb936bcab8d069fc33bd801b03ade\
     a2e1fbc5aa463d08ca19896d2bf59a071b851e6c239052172f296bfb5e724047\
     90a2181014f3b94a4e97d117b438130368cc39dbb2d198065ae3986547926cd2\
     162f40a29f0c3c8745c0f50fba3852e566d44575c29d39a03f0cda721984b6f4\
     40591f355e12d439ff150aab7613499dbd49adabc8676eef023b15b65bfc5ca0\
     6948109f23f350db82123535eb8a7433bdabcb909271a6ecbcb58b936a88cd4e\
     8f2e6ff5800175f113253d8fa9ca8885c2f552e657dc603f252e1a8e308f76f0\
     be79e2fb8f5d5fbbe2e30ecadd220723c8c0aea8078cdfcb3868263ff8f09400\
     54da48781893a7e49ad5aff4af300cd804a6b6279ab3ff3afb64491c85194aab\
     760d58a606654f9f4400e8b38591356fbf6425aca26dc85244259ff2b19c41b9\
     f96f3ca9ec1dde434da7d2d392b905ddf3d1f9af93d1af5950bd493f5aa731b4\
     056df31bd267b6b90a079831aaf579be0a39013137aac6d404f518cfd4684064\
     7e78bfe706ca4cf5e9c5453e9f7cfd2b8b4c8d169a44e55c88d4a9a7f9474241\
     e221af44860018ab0856972e194cd934";

    /// RFC 9001 Appendix A, as fetched from rfc-editor.org.
    const A3_PAYLOAD: &str = "02000000000600405a020000560303eefce7f7b37ba1d1632e96677825ddf739\
     88cfc79825df566dc5430b9a045a1200130100002e00330024001d00209d3c94\
     0d89690b84d08a60993c144eca684d1081287c834d5311bcf32bb9da1a002b00\
     020304";

    /// RFC 9001 Appendix A, as fetched from rfc-editor.org.
    const A3_HEADER: &str = "c1000000010008f067a5502a4262b50040750001";

    /// RFC 9001 Appendix A, as fetched from rfc-editor.org.
    const A3_PACKET: &str = "cf000000010008f067a5502a4262b5004075c0d95a482cd0991cd25b0aac406a\
     5816b6394100f37a1c69797554780bb38cc5a99f5ede4cf73c3ec2493a1839b3\
     dbcba3f6ea46c5b7684df3548e7ddeb9c3bf9c73cc3f3bded74b562bfb19fb84\
     022f8ef4cdd93795d77d06edbb7aaf2f58891850abbdca3d20398c276456cbc4\
     2158407dd074ee";

    /// RFC 9001 Appendix A, as fetched from rfc-editor.org.
    const A4_RETRY: &str = "ff000000010008f067a5502a4262b5746f6b656e04a265ba2eff4d829058fb3f\
     0f2496ba";

    /// No test here draws a random byte.
    #[derive(Debug)]
    struct NoRandom;

    impl Random for NoRandom {
        fn fill(&self, _out: &mut [u8]) -> Result<(), RandomFailed> {
            Err(RandomFailed)
        }
    }

    fn hex(text: &str) -> Vec<u8> {
        assert!(text.len().is_multiple_of(2), "odd hex");
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hex digit"))
            .collect()
    }

    /// The provider's TLS 1.3 suite named `name`.
    fn suite(name: CipherSuite) -> &'static Tls13CipherSuite {
        let provider = ferrgate_tlsglue::provider(&PROVIDER, &NoRandom);
        provider
            .cipher_suites
            .into_iter()
            .find_map(|suite| match suite {
                SupportedCipherSuite::Tls13(suite) if suite.common.suite == name => Some(suite),
                _ => None,
            })
            .expect("suite offered")
    }

    /// The AES-128-GCM suite's QUIC Initial keys for the examples' connection id.
    fn initial(side: Side) -> Keys {
        suite(CipherSuite::TLS13_AES_128_GCM_SHA256)
            .quic_suite()
            .expect("AES-128-GCM has QUIC protection")
            .keys(&hex(DCID), side, Version::V1)
    }

    /// Every key and IV rustls derives, handed on to the suite's own algorithm.
    struct Recorder {
        inner: &'static dyn quic::Algorithm,
        seen: Mutex<Vec<(&'static str, Vec<u8>)>>,
    }

    impl quic::Algorithm for Recorder {
        fn packet_key(&self, key: AeadKey, iv: Iv) -> Box<dyn quic::PacketKey> {
            let mut seen = self.seen.lock().expect("lock");
            seen.push(("key", key.as_ref().to_vec()));
            seen.push(("iv", iv.as_ref().to_vec()));
            self.inner.packet_key(key, iv)
        }

        fn header_protection_key(&self, key: AeadKey) -> Box<dyn quic::HeaderProtectionKey> {
            let mut seen = self.seen.lock().expect("lock");
            seen.push(("hp", key.as_ref().to_vec()));
            self.inner.header_protection_key(key)
        }

        fn aead_key_len(&self) -> usize {
            self.inner.aead_key_len()
        }
    }

    #[test]
    fn a1_initial_keys() {
        let suite = suite(CipherSuite::TLS13_AES_128_GCM_SHA256);
        let recorder: &'static Recorder = Box::leak(Box::new(Recorder {
            inner: suite.quic.expect("QUIC protection"),
            seen: Mutex::new(Vec::new()),
        }));
        let _keys = Keys::initial(Version::V1, suite, recorder, &hex(DCID), Side::Client);
        let seen = recorder.seen.lock().expect("lock");
        for (what, value) in [
            // The client's.
            ("key", "1f369613dd76d5467730efcbe3b1a22d"),
            ("iv", "fa044b2f42a3fd3b46fb255c"),
            ("hp", "9f50449e04a0e810283a1e9933adedd2"),
            // The server's.
            ("key", "cf3a5331653c364c88f0f379b6067e37"),
            ("iv", "0ac1493ca1905853b0bba03e"),
            ("hp", "c206b8d9b9f0f37644430b490eeaa314"),
        ] {
            assert!(
                seen.contains(&(what, hex(value))),
                "{what} {value} not derived: {seen:?}"
            );
        }
        assert_eq!(seen.len(), 6);
    }

    /// Protect a long header packet: the payload sealed with the header as
    /// associated data, then the header protected with the sample taken four
    /// bytes past the packet number's start (RFC 9001 §5.4.2).
    fn protect(
        keys: &Keys,
        number: u64,
        header: &[u8],
        number_at: usize,
        payload: &[u8],
    ) -> Vec<u8> {
        let mut body = payload.to_vec();
        let tag = keys
            .local
            .packet
            .encrypt_in_place(number, header, &mut body)
            .expect("seal");
        let mut packet = header.to_vec();
        packet.extend_from_slice(&body);
        packet.extend_from_slice(tag.as_ref());
        let sample = packet[number_at + 4..number_at + 20].to_vec();
        let length = header.len() - number_at;
        let (first, rest) = packet.split_first_mut().expect("a first byte");
        keys.local
            .header
            .encrypt_in_place(
                &sample,
                first,
                &mut rest[number_at - 1..number_at - 1 + length],
            )
            .expect("header protection");
        packet
    }

    /// Remove what [`protect`] added, with the peer's keys.
    fn unprotect(keys: &Keys, packet: &[u8], number_at: usize, number: u64) -> Vec<u8> {
        let mut packet = packet.to_vec();
        let sample = packet[number_at + 4..number_at + 20].to_vec();
        let (first, rest) = packet.split_first_mut().expect("a first byte");
        keys.remote
            .header
            .decrypt_in_place(&sample, first, &mut rest[number_at - 1..number_at + 3])
            .expect("header protection");
        let length = usize::from(packet[0] & 0x03) + 1;
        let (header, body) = packet.split_at_mut(number_at + length);
        let plain = keys
            .remote
            .packet
            .decrypt_in_place(number, header, body)
            .expect("open");
        plain.to_vec()
    }

    #[test]
    fn a2_client_initial() {
        let client = initial(Side::Client);
        let mut payload = hex(A2_CRYPTO);
        payload.resize(1162, 0);
        let packet = protect(&client, 2, &hex(A2_HEADER), 18, &payload);
        assert_eq!(
            packet[22..38],
            hex("d1b1c98dd7689fb8ec11d242b123dc9b"),
            "sample"
        );
        assert_eq!(
            packet[..22],
            hex("c000000001088394c8f03e5157080000449e7b9aec34"),
            "protected header (mask 437b9aec36)"
        );
        assert_eq!(packet, hex(A2_PACKET), "the whole protected packet");
        let server = initial(Side::Server);
        assert_eq!(unprotect(&server, &packet, 18, 2), payload);
    }

    #[test]
    fn a3_server_initial() {
        let server = initial(Side::Server);
        let packet = protect(&server, 1, &hex(A3_HEADER), 18, &hex(A3_PAYLOAD));
        assert_eq!(
            packet[22..38],
            hex("2cd0991cd25b0aac406a5816b6394100"),
            "sample"
        );
        assert_eq!(packet, hex(A3_PACKET), "the whole protected packet");
        let client = initial(Side::Client);
        assert_eq!(unprotect(&client, &packet, 18, 1), hex(A3_PAYLOAD));
    }

    #[test]
    fn a4_retry_integrity_tag() {
        let retry = hex(A4_RETRY);
        let (packet, tag) = retry.split_at(retry.len() - 16);
        let computed = retry_integrity_tag(&PROVIDER, &hex(DCID), packet).expect("tag");
        assert_eq!(computed.as_slice(), tag);
        let other = retry_integrity_tag(&PROVIDER, &hex("8394c8f03e515709"), packet).expect("tag");
        assert_ne!(other.as_slice(), tag, "the original connection id is bound");
        assert!(retry_integrity_tag(&PROVIDER, &[0; 21], packet).is_err());
    }

    #[test]
    fn a5_chacha20_poly1305_short_header() {
        let algorithm = suite(CipherSuite::TLS13_CHACHA20_POLY1305_SHA256)
            .quic
            .expect("QUIC protection");
        let key =
            |text: &str| -> AeadKey { <[u8; 32]>::try_from(hex(text)).expect("32 bytes").into() };
        let iv = Iv::from(<[u8; 12]>::try_from(hex("e0459b3474bdd0e44a41c144")).expect("12 bytes"));
        let packet_key = algorithm.packet_key(
            key("c6d98ff3441c3fe1b2182094f69caa2ed4b716b65488960a7a984979fb23e1c8"),
            iv,
        );
        let header_key = algorithm.header_protection_key(key(
            "25a282b9e82f06f21f488917a4fc8f1b73573685608597d0efcb076b0ab7a7a4",
        ));
        let header = hex("4200bff4");
        let mut payload = hex("01");
        let tag = packet_key
            .encrypt_in_place(654_360_564, &header, &mut payload)
            .expect("seal");
        let mut packet = header.clone();
        packet.extend_from_slice(&payload);
        packet.extend_from_slice(tag.as_ref());
        assert_eq!(
            packet[4..],
            hex("655e5cd55c41f69080575d7999c25a5bfb"),
            "ciphertext"
        );
        let sample = packet[5..21].to_vec();
        assert_eq!(sample, hex("5e5cd55c41f69080575d7999c25a5bfb"), "sample");
        let (first, rest) = packet.split_first_mut().expect("a first byte");
        header_key
            .encrypt_in_place(&sample, first, &mut rest[..3])
            .expect("header protection");
        assert_eq!(packet, hex("4cfe4189655e5cd55c41f69080575d7999c25a5bfb"));

        // And back.
        let (first, rest) = packet.split_first_mut().expect("a first byte");
        header_key
            .decrypt_in_place(&sample, first, &mut rest[..3])
            .expect("header protection");
        assert_eq!(packet[..4], header);
        let (header, body) = packet.split_at_mut(4);
        let plain = packet_key
            .decrypt_in_place(654_360_564, header, body)
            .expect("open");
        assert_eq!(plain, [0x01]);
    }

    #[test]
    fn header_protection_refuses_bad_lengths() {
        let keys = initial(Side::Client);
        let mut first = 0xc3;
        let mut number = [0_u8; 4];
        let header = &keys.local.header;
        assert!(
            header
                .encrypt_in_place(&[0; 15], &mut first, &mut number)
                .is_err()
        );
        assert!(
            header
                .encrypt_in_place(&[0; 16], &mut first, &mut [0; 5])
                .is_err()
        );
        assert_eq!(
            (first, number),
            (0xc3, [0; 4]),
            "nothing changed on refusal"
        );
        assert_eq!(header.sample_len(), 16);
    }

    #[test]
    fn a_tampered_packet_is_refused() {
        let client = initial(Side::Client);
        let server = initial(Side::Server);
        let header = hex(A2_HEADER);
        let mut payload = hex(A2_CRYPTO);
        payload.resize(1162, 0);
        let mut body = payload.clone();
        let tag = client
            .local
            .packet
            .encrypt_in_place(2, &header, &mut body)
            .expect("seal");
        body.extend_from_slice(tag.as_ref());
        body[0] ^= 1;
        assert!(
            server
                .remote
                .packet
                .decrypt_in_place(2, &header, &mut body)
                .is_err()
        );
    }
}
