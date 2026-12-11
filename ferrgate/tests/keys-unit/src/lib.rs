//! `fg-keys-test`'s start: the key holder (`ferrgate-keys`, `docs/TLS.md`
//! §5) with the host tests' public test key sealed in a test TPM, in the
//! place of Ferrix's NS-13 key store until it exists, and the one client it
//! grants, `fg-tls` over the `keys` link. A test image's program only: the
//! key is public.

#![no_std]
#![forbid(unsafe_code)]
#![deny(clippy::arithmetic_side_effects)]

extern crate alloc;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec;

use ferrgate_crypto::Random;
use ferrgate_keyproto::KeyId;
use ferrgate_keys::csr::pem_blocks;
use ferrgate_keys::provision::{TestTpm, provision};
use ferrgate_keys::{ClientId, Grant, HeldKey, Holder, Purpose};

/// The test chain's leaf, for `ferrgate.test` and `*.sites.test`.
const LEAF: &str = include_str!("../../../proc/tls/tests/data/leaf.pem");
/// The leaf's key, PKCS#8: the host tests' public test key.
const LEAF_KEY: &str = include_str!("../../../proc/tls/tests/data/leaf.key.pem");
/// The names the leaf carries.
const NAMES: [&str; 2] = ["ferrgate.test", "*.sites.test"];
/// The test TPM's slot.
const SLOT: u32 = 1;

/// The key's id at the holder, which `fg-tls`'s site names.
pub const KEY: KeyId = 1;

/// The holder, its key unsealed from a test TPM and found carried by the
/// chain's leaf, and the client it grants: TLS 1.3 server signatures with
/// [`KEY`], 100 a second.
///
/// # Errors
///
/// The step that failed, as text.
pub fn start(random: &'static dyn Random) -> Result<(Holder<'static>, ClientId), String> {
    let der = pem_blocks(LEAF_KEY, "PRIVATE KEY")
        .into_iter()
        .next()
        .ok_or_else(|| String::from("test key: no PRIVATE KEY block"))?;
    let scalar = ferrgate_keys::pkcs8::parse_p256(&der)
        .map_err(|error| format!("test key: {error:?}"))?
        .scalar;
    let mut tpm = TestTpm::sealed(SLOT, scalar.as_slice());
    let started = provision(&mut tpm, SLOT, random, &NAMES, Some(LEAF))
        .map_err(|error| format!("start: {error:?}"))?;
    if !started.ready || started.generated {
        return Err(format!("start: {started:?}"));
    }
    let mut holder = Holder::new(
        vec![HeldKey {
            id: KEY,
            purpose: Purpose::Tls13Server,
            backend: Box::new(started.backend),
        }],
        random,
    )
    .map_err(|error| format!("holder: {error:?}"))?;
    let client = holder.open(
        Grant {
            keys: vec![(KEY, Purpose::Tls13Server)],
            per_second: 100,
            burst: 100,
        },
        0,
    );
    Ok((holder, client))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrgate_crypto::RandomFailed;

    /// A counter, enough for a test's start.
    #[derive(Debug)]
    struct Counter;

    impl Random for Counter {
        fn fill(&self, out: &mut [u8]) -> Result<(), RandomFailed> {
            for (index, byte) in out.iter_mut().enumerate() {
                *byte = u8::try_from(index & 0xff).unwrap_or(0) | 1;
            }
            Ok(())
        }
    }

    static RANDOM: Counter = Counter;

    #[test]
    fn the_test_key_starts_ready_for_the_leaf() {
        let (mut holder, client) = start(&RANDOM).expect("start");
        // A malformed request is answered, and refused, never a panic.
        assert!(!holder.serve(client, 0, &[0xff]).is_empty());
    }
}
