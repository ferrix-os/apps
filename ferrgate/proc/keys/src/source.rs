//! Where a software key's bytes come from: the narrow interface between the
//! holder and whatever yields them at start.
//!
//! The customer moved ND-10 to TPM sealing for the MVP (2026-12-11; Ferrix's
//! `docs/microkernel/TPM-SEALED-KEYS.md`, being designed). If the platform
//! unseals the key into the holder's memory at start, its unsealing is a
//! `KeySource` and [`crate::backend::SoftwareP256`] signs; if the key stays
//! in the TPM, no `KeySource` is used at all and a TPM
//! [`crate::backend::KeyBackend`] signs. Until the platform's shape is
//! settled, and in every host test, [`MemorySource`] stands in, behind the
//! `test-source` feature so that no native build can carry a key in its
//! image.

use alloc::vec::Vec;

use zeroize::Zeroizing;

/// Why a key file could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceError {
    /// No such file in the store.
    NotFound,
    /// The file is longer than any key the holder takes.
    TooLong,
    /// The store did not answer.
    Unavailable,
}

/// The longest key file the holder reads: a PKCS#8 P-256 key is about 140
/// bytes; anything near this is not one.
pub const MAX_KEY_FILE: usize = 4096;

/// A key store, as the holder reads it: whole files by name, no listing, no
/// writing (the MVP imports no keys and generates none).
pub trait KeySource {
    /// The bytes of the file `name`, to be zeroed when dropped.
    ///
    /// # Errors
    ///
    /// [`SourceError`] when the file is missing, too long or unreadable.
    fn read(&mut self, name: &str) -> Result<Zeroizing<Vec<u8>>, SourceError>;
}

/// An in-memory key store, for host tests only.
#[cfg(feature = "test-source")]
#[derive(Default)]
pub struct MemorySource {
    /// The files, by name.
    files: Vec<(alloc::string::String, Zeroizing<Vec<u8>>)>,
    /// How many reads were made, for tests that a key is read once.
    pub reads: usize,
}

#[cfg(feature = "test-source")]
impl core::fmt::Debug for MemorySource {
    /// Names only.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list()
            .entries(self.files.iter().map(|(name, _)| name))
            .finish()
    }
}

#[cfg(feature = "test-source")]
impl MemorySource {
    /// A store holding `files`.
    #[must_use]
    pub fn new(files: &[(&str, &[u8])]) -> Self {
        Self {
            files: files
                .iter()
                .map(|(name, bytes)| ((*name).into(), Zeroizing::new(bytes.to_vec())))
                .collect(),
            reads: 0,
        }
    }
}

#[cfg(feature = "test-source")]
impl KeySource for MemorySource {
    fn read(&mut self, name: &str) -> Result<Zeroizing<Vec<u8>>, SourceError> {
        self.reads += 1;
        let (_, bytes) = self
            .files
            .iter()
            .find(|(found, _)| found == name)
            .ok_or(SourceError::NotFound)?;
        if bytes.len() > MAX_KEY_FILE {
            return Err(SourceError::TooLong);
        }
        Ok(Zeroizing::new(bytes.to_vec()))
    }
}
