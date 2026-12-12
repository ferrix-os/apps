//! The holder's start with the platform's TPM, against a test TPM: a key
//! generated and sealed on the first start and unsealed after, a request for
//! the configured names signed by it, the chain's leaf compared, a slot not
//! released refused, and a holder that serves nothing until it is ready.

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use ferrgate_crypto::{Random, RandomFailed};
    use ferrgate_keyproto::Refusal;
    use ferrgate_keys::backend::KeyBackend;
    use ferrgate_keys::provision::{ProvisionError, TestTpm, provision};
    use ferrgate_keys::{Grant, Holder, Purpose};

    const LEAF: &str = include_str!("../../tls/tests/data/leaf.pem");
    const LEAF_KEY: &str = include_str!("../../tls/tests/data/leaf.key.pem");
    const RSA: &str = include_str!("../../tls/tests/data/rsa.pem");
    const NAMES: [&str; 2] = ["ferrgate.test", "*.sites.test"];
    const SLOT: u32 = 1;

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
                    .hash(&(*count + 1000).to_le_bytes(), &mut block);
                chunk.copy_from_slice(&block[..chunk.len()]);
            }
            Ok(())
        }
    }

    fn random() -> Counter {
        Counter(Mutex::new(0))
    }

    /// One DER element: tag, contents, the whole element, the rest.
    fn element(input: &[u8]) -> (u8, &[u8], &[u8], &[u8]) {
        let tag = input[0];
        let (length, header) = match input[1] {
            short @ 0..=0x7f => (usize::from(short), 2),
            0x81 => (usize::from(input[2]), 3),
            _ => (usize::from(u16::from_be_bytes([input[2], input[3]])), 4),
        };
        (
            tag,
            &input[header..header + length],
            &input[..header + length],
            &input[header + length..],
        )
    }

    /// A CSR's signed part, its signature, and the key it names, checked
    /// against provider A's ECDSA P-384.
    fn csr_verifies(csr_pem: &str, spki: &[u8]) -> bool {
        let der = ferrgate_keys::csr::pem_blocks(csr_pem, "CERTIFICATE REQUEST").remove(0);
        let (_, body, _, _) = element(&der);
        let (_, info, info_whole, rest) = element(body);
        assert!(
            info.windows(spki.len()).any(|window| window == spki),
            "the request names the key"
        );
        let (_, _, algorithm, rest) = element(rest);
        assert_eq!(
            algorithm,
            &[
                0x30, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03
            ]
        );
        let (tag, bits, _, _) = element(rest);
        assert_eq!((tag, bits[0]), (0x03, 0));
        let point = ferrgate_keyproto::p384_point_of_spki(spki).unwrap();
        ferrgate_provider_a::PROVIDER
            .p384_sha384
            .verify(point, info_whole, &bits[1..])
            .is_ok()
    }

    /// The scalar of the test leaf's key.
    fn leaf_scalar() -> [u8; 48] {
        let der = ferrgate_keys::csr::pem_blocks(LEAF_KEY, "PRIVATE KEY").remove(0);
        *ferrgate_keys::pkcs8::parse_p384(&der).unwrap().scalar
    }

    #[test]
    fn the_first_start_generates_and_seals_and_later_starts_unseal_the_same_key() {
        let random = random();
        let mut tpm = TestTpm::default();
        let first = provision(&mut tpm, SLOT, &random, &NAMES, None).unwrap();
        assert!(first.generated);
        assert!(!first.ready, "no chain: nothing served");
        assert_eq!((tpm.calls.seal, tpm.calls.random), (1, 1));
        assert!(
            first
                .csr_pem
                .starts_with("-----BEGIN CERTIFICATE REQUEST-----\n")
        );
        assert!(csr_verifies(&first.csr_pem, first.backend.spki()));

        let second = provision(&mut tpm, SLOT, &random, &NAMES, None).unwrap();
        assert!(!second.generated);
        assert_eq!(second.backend.spki(), first.backend.spki(), "the same key");
        assert_eq!((tpm.calls.seal, tpm.calls.unseal), (1, 1));
    }

    #[test]
    fn legacy_sealed_keys_are_never_reinterpreted_or_replaced() {
        use ferrgate_keys::pkcs8::KeyError;
        use ferrgate_keys::provision::Tpm as _;
        let old = [0x55; 32];
        let mut tpm = TestTpm::sealed(SLOT, &old);
        assert_eq!(
            provision(&mut tpm, SLOT, &random(), &NAMES, None).err(),
            Some(ProvisionError::Key(KeyError::OtherCurve))
        );
        assert_eq!(tpm.calls.seal, 0);
        assert_eq!(tpm.unseal(SLOT).unwrap().as_slice(), old);
    }

    #[test]
    fn the_chain_must_carry_the_holders_key() {
        let random = random();
        let mut tpm = TestTpm::sealed(SLOT, &leaf_scalar());
        let started = provision(&mut tpm, SLOT, &random, &NAMES, Some(LEAF)).unwrap();
        assert!(started.ready && !started.generated);
        let wrong = provision(&mut tpm, SLOT, &random, &NAMES, Some(RSA)).unwrap();
        assert!(!wrong.ready, "another key's certificate");
        let none = provision(&mut tpm, SLOT, &random, &NAMES, Some("no PEM here")).unwrap();
        assert!(!none.ready);
    }

    #[test]
    fn a_sealed_pkcs8_key_without_its_public_key_is_taken() {
        // PKCS#8 { 0, { ecPublicKey, secp384r1 }, OCTET STRING { ECPrivateKey
        // { 1, OCTET STRING scalar } } }: 80 bytes, under the TPM's 128.
        let mut der = vec![
            0x30, 0x4e, 0x02, 0x01, 0x00, 0x30, 0x10, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d,
            0x02, 0x01, 0x06, 0x05, 0x2b, 0x81, 0x04, 0x00, 0x22, 0x04, 0x37, 0x30, 0x35, 0x02,
            0x01, 0x01, 0x04, 0x30,
        ];
        der.extend_from_slice(&leaf_scalar());
        assert_eq!(der.len(), 80);
        let mut tpm = TestTpm::sealed(SLOT, &der);
        let started = provision(&mut tpm, SLOT, &random(), &NAMES, Some(LEAF)).unwrap();
        assert!(started.ready);
    }

    #[test]
    fn a_slot_not_released_or_a_bad_payload_is_refused() {
        let mut tpm = TestTpm::sealed(SLOT, &leaf_scalar());
        tpm.withheld = true;
        assert_eq!(
            provision(&mut tpm, SLOT, &random(), &NAMES, Some(LEAF)).err(),
            Some(ProvisionError::NotReleased)
        );
        assert_eq!(tpm.calls.seal, 0, "a withheld key is never replaced");
        let mut zero = TestTpm::sealed(SLOT, &[0; 48]);
        assert!(matches!(
            provision(&mut zero, SLOT, &random(), &NAMES, None),
            Err(ProvisionError::Key(_))
        ));
        let mut tpm = TestTpm::default();
        assert!(matches!(
            provision(&mut tpm, SLOT, &random(), &["bad name!"], None),
            Err(ProvisionError::Csr(_))
        ));
    }

    #[test]
    fn a_holder_not_ready_serves_nothing() {
        let random = random();
        let mut holder = Holder::not_ready(&random);
        let client = holder.open(
            Grant {
                keys: vec![(1, Purpose::Tls13Server)],
                per_second: 10,
                burst: 10,
            },
            0,
        );
        for request in [&[1_u8, 2, 1, 0][..], &[1, 1, 1, 0, 32, 0, 0, 0]] {
            assert_eq!(
                ferrgate_keyproto::parse_response(&holder.serve(client, 0, request)),
                Ok(Err(Refusal::NotReady))
            );
        }
    }
}
