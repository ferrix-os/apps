//! A header field as HPACK carries it: bytes, judged by nobody yet.

use alloc::vec::Vec;

/// The bytes a field costs in a header list and in a table (RFC 7541 §4.1):
/// its name, its value and 32.
#[must_use]
pub const fn field_size(name: usize, value: usize) -> usize {
    name.saturating_add(value).saturating_add(32)
}

/// A decoded field.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Field {
    /// Its name, as sent: neither checked nor folded to lower case.
    pub name: Vec<u8>,
    /// Its value, as sent.
    pub value: Vec<u8>,
    /// Whether it came as a never-indexed literal (RFC 7541 §6.2.3): an
    /// intermediary sends it on the same way.
    pub never_indexed: bool,
}

impl Field {
    /// A field that may be indexed.
    #[must_use]
    pub fn new(name: impl Into<Vec<u8>>, value: impl Into<Vec<u8>>) -> Field {
        Field {
            name: name.into(),
            value: value.into(),
            never_indexed: false,
        }
    }

    /// Its size in a header list (RFC 7541 §4.1).
    #[must_use]
    pub fn size(&self) -> usize {
        field_size(self.name.len(), self.value.len())
    }

    /// It, borrowed, for an [`crate::Encoder`].
    #[must_use]
    pub fn as_ref(&self) -> FieldRef<'_> {
        FieldRef {
            name: &self.name,
            value: &self.value,
            never_indexed: self.never_indexed,
        }
    }
}

/// A field to encode, borrowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldRef<'a> {
    /// Its name; the HTTP/2 layer gives it in lower case.
    pub name: &'a [u8],
    /// Its value.
    pub value: &'a [u8],
    /// Whether it must go never-indexed whatever its name.
    pub never_indexed: bool,
}

impl<'a> FieldRef<'a> {
    /// A field the encoder may index.
    #[must_use]
    pub const fn new(name: &'a [u8], value: &'a [u8]) -> FieldRef<'a> {
        FieldRef {
            name,
            value,
            never_indexed: false,
        }
    }
}
