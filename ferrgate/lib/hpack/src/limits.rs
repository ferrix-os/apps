//! The limits a connection's header blocks are held to (`docs/PROTOCOLS.md`
//! §3.1, `docs/CONFIG.md` §4).

/// The dynamic table's size both ends start from (RFC 9113 §6.5.2's initial
/// `SETTINGS_HEADER_TABLE_SIZE`).
pub const INITIAL_TABLE_SIZE: usize = 4096;

/// The limits on a decoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The dynamic table's size in force: our `SETTINGS_HEADER_TABLE_SIZE`
    /// as the peer has acknowledged it, which is [`INITIAL_TABLE_SIZE`] until
    /// it has. The table starts this large; a size update above it is an
    /// error.
    pub header_table_size: usize,
    /// Our `SETTINGS_MAX_HEADER_LIST_SIZE`: each field's name, value and 32
    /// bytes, summed over a block. 32 KiB, HTTP/1.1's section limit.
    pub max_header_list_size: usize,
}

impl Limits {
    /// The defaults of `docs/PROTOCOLS.md` §3.1.
    pub const DEFAULT: Limits = Limits {
        header_table_size: INITIAL_TABLE_SIZE,
        max_header_list_size: 32_768,
    };

    /// The ceilings compiled in: the header list's is `header_section`'s
    /// (`docs/CONFIG.md` §4); the table's is ferrgate's own choice, sixteen
    /// times the default.
    pub const CEILING: Limits = Limits {
        header_table_size: 65_536,
        max_header_list_size: 262_144,
    };

    /// Whether every limit is within its [`Limits::CEILING`].
    #[must_use]
    pub const fn within_ceilings(&self) -> bool {
        self.header_table_size <= Limits::CEILING.header_table_size
            && self.max_header_list_size <= Limits::CEILING.max_header_list_size
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self::DEFAULT
    }
}
