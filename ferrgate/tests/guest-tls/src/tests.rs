//! The guest's self-test, run on the host: the same steps, with a test
//! generator and the key holder behind a mutex.

extern crate std;

use std::borrow::ToOwned;
use std::boxed::Box;
use std::string::String;
use std::sync::{Arc, Mutex};
use std::vec::Vec;

use ferrgate_crypto::{Random, RandomFailed};
use ferrgate_keyproto::{ChannelError, KeyChannel};
use ferrgate_keys::{ClientId, Holder};

/// SHA-256 in counter mode over a per-run seed.
#[derive(Debug)]
struct TestRandom(Mutex<u64>, u64);

impl Random for TestRandom {
    fn fill(&self, out: &mut [u8]) -> Result<(), RandomFailed> {
        for chunk in out.chunks_mut(32) {
            let mut count = self.0.lock().map_err(|_| RandomFailed)?;
            *count += 1;
            let mut input = self.1.to_le_bytes().to_vec();
            input.extend_from_slice(&count.to_le_bytes());
            let mut block = [0_u8; 32];
            ferrgate_provider_a::PROVIDER
                .sha256
                .hash(&input, &mut block);
            chunk.copy_from_slice(&block[..chunk.len()]);
        }
        Ok(())
    }
}

#[derive(Debug)]
struct Locked(Mutex<(Holder<'static>, ClientId)>);

impl KeyChannel for Locked {
    fn call(&self, request: &[u8]) -> Result<Vec<u8>, ChannelError> {
        let mut held = self.0.lock().map_err(|_| ChannelError)?;
        let client = held.1;
        Ok(held.0.serve(client, 0, request))
    }
}

#[test]
fn the_guest_self_test_passes_on_the_host() {
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64;
    let random: &'static TestRandom = Box::leak(Box::new(TestRandom(Mutex::new(0), seed)));
    let mut lines: Vec<String> = Vec::new();
    let (holder, client) = crate::holder(random, &mut |line| lines.push(line.to_owned())).unwrap();
    let passed = crate::run(
        random,
        Arc::new(rustls::time_provider::DefaultTimeProvider),
        Arc::new(Locked(Mutex::new((holder, client)))),
        &mut |line| lines.push(line.to_owned()),
    );
    assert!(passed, "{lines:#?}");
    assert_eq!(
        lines,
        [
            "fg-tls-selftest: first start generated and sealed a key, printed a request, serves \
             nothing yet",
            "fg-tls-selftest: key unsealed from the test TPM, the chain's leaf carries it",
            "fg-tls-selftest: provider A known answers ok",
            "fg-tls-selftest: handshake ok X25519MLKEM768 TLS13_CHACHA20_POLY1305_SHA256 \
             ferrgate.test http/1.1",
            "fg-tls-selftest: data ok both ways",
            "fg-tls-selftest: classical X25519 refused",
            "fg-tls-selftest: passed",
        ]
    );
}
