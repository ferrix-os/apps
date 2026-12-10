//! The limits a listener's requests are held to, and how it reads them
//! (`docs/CONFIG.md` §4, `docs/PROTOCOLS.md` §2).

use crate::host::Authority;

/// The limits on one request. Each is checked as the bytes arrive, before
/// they are kept, so a peer's numbers never size an allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The longest method: 32 bytes.
    pub method: usize,
    /// The longest request target (`limits.request_target`): 8 KiB; 414
    /// beyond.
    pub request_target: usize,
    /// The longest field line (`limits.header_field`): 8 KiB; 431 beyond.
    pub header_field: usize,
    /// The header section's bytes in all (`limits.header_section`): 32 KiB;
    /// 431 beyond.
    pub header_section: usize,
    /// The most field lines (`limits.header_count`): 100; 431 beyond.
    pub header_count: usize,
    /// The largest body (`limits.body`): 1 MiB; 413 beyond.
    pub body: u64,
    /// The most bytes of one chunk's extensions: 128.
    pub chunk_extension: usize,
    /// The most trailer fields: 16.
    pub trailer_count: usize,
    /// The trailer section's bytes in all: 4 KiB.
    pub trailer_section: usize,
    /// The path's segments.
    pub path: ferrgate_pathrules::Limits,
}

impl Limits {
    /// The defaults of `docs/PROTOCOLS.md` §2.
    pub const DEFAULT: Limits = Limits {
        method: 32,
        request_target: 8192,
        header_field: 8192,
        header_section: 32768,
        header_count: 100,
        body: 1_048_576,
        chunk_extension: 128,
        trailer_count: 16,
        trailer_section: 4096,
        path: ferrgate_pathrules::Limits::DEFAULT,
    };

    /// The ceilings compiled in (`docs/CONFIG.md` §4): no configuration buys
    /// more, whatever number it names.
    pub const CEILING: Limits = Limits {
        method: 32,
        request_target: 64096,
        header_field: 64096,
        header_section: 262_144,
        header_count: 1000,
        body: 68_719_476_736,
        chunk_extension: 128,
        trailer_count: 16,
        trailer_section: 4096,
        path: ferrgate_pathrules::Limits {
            segments: 256,
            segment_bytes: 255,
        },
    };

    /// Whether every limit is within its [`Limits::CEILING`].
    #[must_use]
    pub const fn within_ceilings(&self) -> bool {
        let ceiling = Limits::CEILING;
        self.method <= ceiling.method
            && self.request_target <= ceiling.request_target
            && self.header_field <= ceiling.header_field
            && self.header_section <= ceiling.header_section
            && self.header_count <= ceiling.header_count
            && self.body <= ceiling.body
            && self.chunk_extension <= ceiling.chunk_extension
            && self.trailer_count <= ceiling.trailer_count
            && self.trailer_section <= ceiling.trailer_section
            && self.path.segments <= ceiling.path.segments
            && self.path.segment_bytes <= ceiling.path.segment_bytes
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// The scheme of a listener: what an absolute-form target must name.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Scheme {
    /// Cleartext.
    #[default]
    Http,
    /// TLS.
    Https,
}

impl Scheme {
    /// Its name, lower case.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Scheme::Http => "http",
            Scheme::Https => "https",
        }
    }

    /// Its default port.
    #[must_use]
    pub const fn default_port(self) -> u16 {
        match self {
            Scheme::Http => 80,
            Scheme::Https => 443,
        }
    }
}

/// What a field name with `_` or `.` gets (`headers.alias_names`): an
/// upstream framework may read `X_Auth_User` as `X-Auth-User`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AliasNames {
    /// The request is refused (the default).
    #[default]
    Reject,
    /// The field is dropped.
    Drop,
}

/// How a listener reads requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// The limits.
    pub limits: Limits,
    /// The listener's scheme.
    pub scheme: Scheme,
    /// Whether HTTP/1.0 is taken (on by default, D-19); 505 when not.
    pub http10: bool,
    /// The host an HTTP/1.0 request without `Host` is for; without one, such
    /// a request is refused.
    pub default_host: Option<Authority>,
    /// The port a `Host` field's port must be, when it has one: the
    /// listener's. `None` checks nothing.
    pub host_port: Option<u16>,
    /// What a field name with `_` or `.` gets.
    pub alias_names: AliasNames,
    /// What `//` in a path gets.
    pub slashes: ferrgate_pathrules::Slashes,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            limits: Limits::DEFAULT,
            scheme: Scheme::Http,
            http10: true,
            default_host: None,
            host_port: None,
            alias_names: AliasNames::Reject,
            slashes: ferrgate_pathrules::Slashes::Refuse,
        }
    }
}

impl Options {
    /// How the path is read.
    #[must_use]
    pub fn path(&self) -> ferrgate_pathrules::Options {
        ferrgate_pathrules::Options {
            limits: self.limits.path,
            slashes: self.slashes,
        }
    }
}
