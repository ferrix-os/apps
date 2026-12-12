//! The key holder's refusals and limits (VERIFICATION.md §2.4): keys
//! outside D-5 refused at load, requests outside a channel's grant, bad
//! lengths, unknown operations, the rate limit; and what it signs.

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use ferrgate_crypto::{Random, RandomFailed};
    use ferrgate_keyproto::{Refusal, Request};
    use ferrgate_keys::pkcs8::KeyError;
    use ferrgate_keys::source::{MemorySource, SourceError};
    use ferrgate_keys::{Grant, Holder, KeySpec, LoadError, Purpose};

    const LEAF_KEY: &str = include_str!("../../tls/tests/data/leaf.key.pem");
    const RSA_KEY: &str = include_str!("../../tls/tests/data/rsa.key.pem");
    const P256_KEY: &str = include_str!("../../tls/tests/data/p256.key.pem");
    const ED25519_KEY: &str = include_str!("../../tls/tests/data/ed25519.key.pem");

    /// A PEM block's DER.
    fn der(text: &str) -> Vec<u8> {
        let body: String = text
            .lines()
            .skip_while(|line| !line.starts_with("-----BEGIN"))
            .skip(1)
            .take_while(|line| !line.starts_with("-----END"))
            .collect();
        let mut bits = 0_u32;
        let mut count = 0;
        let mut out = Vec::new();
        for byte in body.bytes() {
            let value = match byte {
                b'A'..=b'Z' => byte - b'A',
                b'a'..=b'z' => byte - b'a' + 26,
                b'0'..=b'9' => byte - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => continue,
            };
            bits = (bits << 6) | u32::from(value);
            count += 6;
            if count >= 8 {
                count -= 8;
                out.push((bits >> count) as u8);
            }
        }
        out
    }

    /// A counter-mode test generator (SHA-256), and one that always fails.
    #[derive(Debug)]
    struct Counter(Mutex<u64>);

    impl Random for Counter {
        fn fill(&self, out: &mut [u8]) -> Result<(), RandomFailed> {
            for chunk in out.chunks_mut(32) {
                let mut count = self.0.lock().map_err(|_| RandomFailed)?;
                *count += 1;
                let mut block = [0_u8; 32];
                ferrgate_provider_a::PROVIDER
                    .sha256
                    .hash(&count.to_le_bytes(), &mut block);
                chunk.copy_from_slice(&block[..chunk.len()]);
            }
            Ok(())
        }
    }

    #[derive(Debug)]
    struct Broken;

    impl Random for Broken {
        fn fill(&self, _out: &mut [u8]) -> Result<(), RandomFailed> {
            Err(RandomFailed)
        }
    }

    const SPEC: KeySpec<'static> = KeySpec {
        id: 1,
        file: "tls/server.p8",
        purpose: Purpose::Tls13Server,
    };

    fn load<'r>(key_pem: &str, random: &'r dyn Random) -> Result<Holder<'r>, LoadError> {
        let key = der(key_pem);
        let mut source = MemorySource::new(&[("tls/server.p8", &key)]);
        Holder::load(&mut source, &[SPEC], random)
    }

    fn sign_request(key: u16, hash: &[u8]) -> Vec<u8> {
        let mut request = vec![1, 1];
        request.extend_from_slice(&key.to_le_bytes());
        request.push(u8::try_from(hash.len()).unwrap());
        request.extend_from_slice(hash);
        request
    }

    fn refusal(response: &[u8]) -> Option<Refusal> {
        ferrgate_keyproto::parse_response(response).unwrap().err()
    }

    #[test]
    fn keys_outside_d5_are_refused_at_load() {
        let random = Counter(Mutex::new(0));
        assert_eq!(
            load(RSA_KEY, &random).err(),
            Some(LoadError::Key(KeyError::Rsa))
        );
        assert_eq!(
            load(P256_KEY, &random).err(),
            Some(LoadError::Key(KeyError::OtherCurve))
        );
        assert_eq!(
            load(ED25519_KEY, &random).err(),
            Some(LoadError::Key(KeyError::OtherAlgorithm))
        );
        assert!(load(LEAF_KEY, &random).is_ok());
        // A cut or extended file is malformed.
        let key = der(LEAF_KEY);
        for bad in [&key[..key.len() - 1], &[key.as_slice(), &[0]].concat()[..]] {
            let mut source = MemorySource::new(&[("tls/server.p8", bad)]);
            assert_eq!(
                Holder::load(&mut source, &[SPEC], &random).err(),
                Some(LoadError::Key(KeyError::Malformed))
            );
        }
        // A missing file.
        let mut empty = MemorySource::new(&[]);
        assert_eq!(
            Holder::load(&mut empty, &[SPEC], &random).err(),
            Some(LoadError::Source(SourceError::NotFound))
        );
    }

    #[test]
    fn rejects_inconsistent_public_points_and_invalid_p384_scalars() {
        use ferrgate_keys::backend::SoftwareP384;
        let mut key = der(LEAF_KEY);
        *key.last_mut().unwrap() ^= 1;
        assert_eq!(
            SoftwareP384::from_pkcs8(&key).unwrap_err(),
            KeyError::PublicKeyMismatch
        );
        for bad in [[0u8; 48], [0xff; 48]] {
            assert_eq!(
                SoftwareP384::from_scalar(&bad).unwrap_err(),
                KeyError::BadScalar
            );
        }
    }

    #[test]
    fn signs_only_certificate_verify_content_for_a_granted_key() {
        let random = Counter(Mutex::new(0));
        let mut holder = load(LEAF_KEY, &random).unwrap();
        let client = holder.open(
            Grant {
                keys: vec![(1, Purpose::Tls13Server)],
                per_second: 10,
                burst: 10,
            },
            0,
        );
        let hash = [0x5a_u8; 32];
        let response = holder.serve(client, 0, &sign_request(1, &hash));
        let signature = ferrgate_keyproto::parse_response(&response)
            .unwrap()
            .unwrap()
            .to_vec();
        let spki = holder.serve(client, 0, &[1, 2, 1, 0]);
        let spki = ferrgate_keyproto::parse_response(&spki)
            .unwrap()
            .unwrap()
            .to_vec();
        let point = ferrgate_keyproto::p384_point_of_spki(&spki).unwrap();
        let content = ferrgate_keyproto::server_verify_content(&hash);
        let verify = ferrgate_provider_a::PROVIDER.p384_sha384;
        assert_eq!(verify.verify(point, &content, &signature), Ok(()));
        assert!(verify.verify(point, &hash, &signature).is_err());
        // A SHA-384 transcript hash is taken too.
        let response = holder.serve(client, 0, &sign_request(1, &[1; 48]));
        assert!(
            ferrgate_keyproto::parse_response(&response)
                .unwrap()
                .is_ok()
        );
        let counts = holder.counts(client).unwrap();
        assert_eq!((counts.signed, counts.public), (2, 1));
    }

    #[test]
    fn refuses_what_is_outside_the_grant_or_the_protocol() {
        let random = Counter(Mutex::new(0));
        let mut holder = load(LEAF_KEY, &random).unwrap();
        let granted = holder.open(
            Grant {
                keys: vec![(1, Purpose::Tls13Server)],
                per_second: 10,
                burst: 10,
            },
            0,
        );
        let stranger = holder.open(
            Grant {
                keys: vec![],
                per_second: 10,
                burst: 10,
            },
            0,
        );
        let hash = [3_u8; 32];
        assert_eq!(
            refusal(&holder.serve(stranger, 0, &sign_request(1, &hash))),
            Some(Refusal::NotGranted)
        );
        assert_eq!(
            refusal(&holder.serve(stranger, 0, &[1, 2, 1, 0])),
            Some(Refusal::NotGranted)
        );
        // A key granted to nobody, unknown to the holder: the same answer to
        // a channel without it, so a channel learns nothing of other keys.
        assert_eq!(
            refusal(&holder.serve(stranger, 0, &sign_request(9, &hash))),
            Some(Refusal::NotGranted)
        );
        assert_eq!(
            refusal(&holder.serve(granted, 0, &sign_request(1, &[3; 31]))),
            Some(Refusal::BadHashLength)
        );
        assert_eq!(
            refusal(&holder.serve(granted, 0, &sign_request(1, &[3; 64]))),
            Some(Refusal::BadHashLength)
        );
        let mut wrong_length = sign_request(1, &hash);
        wrong_length.push(0);
        assert_eq!(
            refusal(&holder.serve(granted, 0, &wrong_length)),
            Some(Refusal::Malformed)
        );
        assert_eq!(
            refusal(&holder.serve(granted, 0, &[2, 1, 1, 0, 32])),
            Some(Refusal::Malformed)
        );
        assert_eq!(
            refusal(&holder.serve(granted, 0, &[1, 3, 1, 0])),
            Some(Refusal::UnknownOperation)
        );
        assert_eq!(
            refusal(&holder.serve(granted, 0, &[])),
            Some(Refusal::Malformed)
        );
        let counts = holder.counts(stranger).unwrap();
        assert_eq!(counts.refused[Refusal::NotGranted as usize], 3);
    }

    #[test]
    fn rate_limits_each_channel() {
        let random = Counter(Mutex::new(0));
        let mut holder = load(LEAF_KEY, &random).unwrap();
        let client = holder.open(
            Grant {
                keys: vec![(1, Purpose::Tls13Server)],
                per_second: 2,
                burst: 3,
            },
            1_000,
        );
        let request = sign_request(1, &[1; 32]);
        for _ in 0..3 {
            assert_eq!(refusal(&holder.serve(client, 1_000, &request)), None);
        }
        assert_eq!(
            refusal(&holder.serve(client, 1_000, &request)),
            Some(Refusal::RateLimited)
        );
        // Half a second earns one signature at two a second.
        assert_eq!(refusal(&holder.serve(client, 1_500, &request)), None);
        assert_eq!(
            refusal(&holder.serve(client, 1_500, &request)),
            Some(Refusal::RateLimited)
        );
        // A long pause refills no more than the burst.
        for _ in 0..3 {
            assert_eq!(refusal(&holder.serve(client, 100_000, &request)), None);
        }
        assert_eq!(
            refusal(&holder.serve(client, 100_000, &request)),
            Some(Refusal::RateLimited)
        );
        // PUBLIC is not rate-limited.
        assert_eq!(refusal(&holder.serve(client, 100_000, &[1, 2, 1, 0])), None);
    }

    #[test]
    fn a_failed_generator_fails_the_signature() {
        let mut holder = load(LEAF_KEY, &Broken).unwrap();
        let client = holder.open(
            Grant {
                keys: vec![(1, Purpose::Tls13Server)],
                per_second: 10,
                burst: 10,
            },
            0,
        );
        assert_eq!(
            refusal(&holder.serve(client, 0, &sign_request(1, &[1; 32]))),
            Some(Refusal::SigningFailed)
        );
    }

    #[test]
    fn debug_output_never_shows_a_key() {
        let random = Counter(Mutex::new(0));
        let key = der(LEAF_KEY);
        let parsed = ferrgate_keys::pkcs8::parse_p384(&key).unwrap();
        let holder = load(LEAF_KEY, &random).unwrap();
        let shown = format!("{holder:?} {parsed:?}");
        let hex: String = parsed
            .scalar
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert!(!shown.contains(&hex));
        assert!(!shown.contains(&format!("{:?}", &parsed.scalar[..4])));
    }

    #[test]
    fn a_request_names_its_purpose_by_its_operation() {
        assert_eq!(
            ferrgate_keyproto::parse_request(&sign_request(7, &[0; 32])),
            Ok(Request::SignTls13Server {
                key: 7,
                transcript_hash: &[0; 32]
            })
        );
    }
}
