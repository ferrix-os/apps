//! The platform's generator supplies extra entropy to randomized ECDSA.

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
pub(crate) struct Adapter<'r> {
    pub(crate) source: &'r dyn Random,
    pub(crate) failed: bool,
}

impl rand_core::TryRng for Adapter<'_> {
    type Error = Failed;

    fn try_next_u32(&mut self) -> Result<u32, Failed> {
        let mut bytes = [0_u8; 4];
        self.try_fill_bytes(&mut bytes)?;
        Ok(u32::from_le_bytes(bytes))
    }

    fn try_next_u64(&mut self) -> Result<u64, Failed> {
        let mut bytes = [0_u8; 8];
        self.try_fill_bytes(&mut bytes)?;
        Ok(u64::from_le_bytes(bytes))
    }

    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Failed> {
        self.source.fill(dst).map_err(|_| {
            self.failed = true;
            Failed
        })
    }
}

impl rand_core::TryCryptoRng for Adapter<'_> {}
