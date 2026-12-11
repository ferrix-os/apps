//! The platform's generator as the `rand_core` generator libcrux's ECDSA
//! takes its nonces from.

use core::fmt;

use ferrgate_crypto::Random;

/// The generator failed: the signature is not made.
#[derive(Debug)]
pub(crate) struct Failed;

impl fmt::Display for Failed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the generator failed")
    }
}

impl core::error::Error for Failed {}

/// `Random` as `rand_core::TryCryptoRng`.
pub(crate) struct Adapter<'r>(pub(crate) &'r dyn Random);

impl rand_core::TryRng for Adapter<'_> {
    type Error = Failed;

    fn try_next_u32(&mut self) -> Result<u32, Failed> {
        let mut bytes = [0_u8; 4];
        self.0.fill(&mut bytes).map_err(|_| Failed)?;
        Ok(u32::from_le_bytes(bytes))
    }

    fn try_next_u64(&mut self) -> Result<u64, Failed> {
        let mut bytes = [0_u8; 8];
        self.0.fill(&mut bytes).map_err(|_| Failed)?;
        Ok(u64::from_le_bytes(bytes))
    }

    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Failed> {
        self.0.fill(dst).map_err(|_| Failed)
    }
}

impl rand_core::TryCryptoRng for Adapter<'_> {}
