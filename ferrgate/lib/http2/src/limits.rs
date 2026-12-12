//! The limits an HTTP/2 connection is held to, and the settings it sends
//! (`docs/PROTOCOLS.md` §3.1, §3.3, §3.4; `docs/CONFIG.md` §4).

use crate::budget::Budgets;
use crate::frame::{MAX_MAX_FRAME_SIZE, MAX_WINDOW, MIN_MAX_FRAME_SIZE, Settings};

/// The limits on one HTTP/2 connection. Those named after a setting are
/// ferrgate's values of it, sent in its SETTINGS ([`Limits::settings`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// `SETTINGS_HEADER_TABLE_SIZE`: 4,096, RFC 7541's default; the HPACK
    /// decoder's table is bounded by it.
    pub header_table_size: u32,
    /// `SETTINGS_MAX_CONCURRENT_STREAMS` (`limits.h2.concurrent_streams`):
    /// 100.
    pub max_concurrent_streams: u32,
    /// `SETTINGS_INITIAL_WINDOW_SIZE`: 64 KiB; memory per stream is bounded
    /// by it.
    pub initial_window_size: u32,
    /// `SETTINGS_MAX_FRAME_SIZE`: 16,384, the minimum. A longer frame is
    /// refused from its header, before any of it is read.
    pub max_frame_size: u32,
    /// `SETTINGS_MAX_HEADER_LIST_SIZE`: 32 KiB, HTTP/1.1's header section
    /// limit.
    pub max_header_list_size: u32,
    /// The most bytes of one field block, HEADERS and CONTINUATIONs
    /// together, counted at each frame's header: 32 KiB, the header list
    /// limit.
    pub max_header_block: u32,
    /// The most CONTINUATION frames after one HEADERS
    /// (`limits.h2.continuation_frames`): 8.
    pub continuation_frames: u32,
    /// The connection's receive window, raised to this and not beyond
    /// (`limits.h2.connection_window`): 1 MiB.
    pub connection_window: u32,
    /// The most PING replies queued: 16.
    pub ping_replies: u32,
    /// The most SETTINGS acknowledgements owed: 4.
    pub settings_unacked: u32,
    /// Whether `SETTINGS_ENABLE_CONNECT_PROTOCOL` = 1 is sent (RFC 8441):
    /// on routes with WebSocket or WebTransport.
    pub enable_connect_protocol: bool,
    /// The flood budgets.
    pub budgets: Budgets,
}

impl Limits {
    /// The defaults of `docs/PROTOCOLS.md` §3.1 and §3.4.
    pub const DEFAULT: Limits = Limits {
        header_table_size: 4096,
        max_concurrent_streams: 100,
        initial_window_size: 65_536,
        max_frame_size: MIN_MAX_FRAME_SIZE,
        max_header_list_size: 32_768,
        max_header_block: 32_768,
        continuation_frames: 8,
        connection_window: 1_048_576,
        ping_replies: 16,
        settings_unacked: 4,
        enable_connect_protocol: false,
        budgets: Budgets::DEFAULT,
    };

    /// The ceilings compiled in (`docs/CONFIG.md` §4): no configuration
    /// buys more. The header limits follow `header_section`'s ceiling, the
    /// windows the connection window's.
    pub const CEILING: Limits = Limits {
        header_table_size: 65_536,
        max_concurrent_streams: 1000,
        initial_window_size: 16_777_216,
        max_frame_size: MAX_MAX_FRAME_SIZE,
        max_header_list_size: 262_144,
        max_header_block: 262_144,
        continuation_frames: 64,
        connection_window: 16_777_216,
        ping_replies: 16,
        settings_unacked: 4,
        enable_connect_protocol: true,
        budgets: Budgets::DEFAULT,
    };

    /// Whether every limit is within its [`Limits::CEILING`] and every
    /// setting within RFC 9113 §6.5.2's range. The budgets are not bounded
    /// here: a smaller one is stricter, a larger one is the operator's call.
    #[must_use]
    pub const fn is_valid(&self) -> bool {
        let ceiling = Limits::CEILING;
        self.header_table_size <= ceiling.header_table_size
            && self.max_concurrent_streams <= ceiling.max_concurrent_streams
            && self.initial_window_size <= ceiling.initial_window_size
            && self.initial_window_size <= MAX_WINDOW
            && self.max_frame_size >= MIN_MAX_FRAME_SIZE
            && self.max_frame_size <= ceiling.max_frame_size
            && self.max_header_list_size <= ceiling.max_header_list_size
            && self.max_header_block <= ceiling.max_header_block
            && self.continuation_frames <= ceiling.continuation_frames
            && self.connection_window <= ceiling.connection_window
            && self.ping_replies <= ceiling.ping_replies
            && self.settings_unacked <= ceiling.settings_unacked
    }

    /// The SETTINGS ferrgate sends (`docs/PROTOCOLS.md` §3.1): push off,
    /// and `ENABLE_CONNECT_PROTOCOL` only when on.
    #[must_use]
    pub const fn settings(&self) -> Settings {
        Settings {
            header_table_size: Some(self.header_table_size),
            enable_push: Some(false),
            max_concurrent_streams: Some(self.max_concurrent_streams),
            initial_window_size: Some(self.initial_window_size),
            max_frame_size: Some(self.max_frame_size),
            max_header_list_size: Some(self.max_header_list_size),
            enable_connect_protocol: if self.enable_connect_protocol {
                Some(true)
            } else {
                None
            },
        }
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self::DEFAULT
    }
}
