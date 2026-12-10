//! The lines `fg-super` writes on the debug log for itself and its children
//! until `lode` (`docs/PHASES.md` §2.1; Ferrix's NS-12): one record a line,
//! `ferrgate[<child>]: <event> <detail>`, printable ASCII only, so no field a
//! peer influenced can end a line, forge another, or carry a terminal escape
//! (`docs/SECURITY.md` §7.7: CR, LF and NUL never in a field). A line longer
//! than [`MAX`] is cut there.

use crate::Kind;

/// The longest line, in bytes.
pub const MAX: usize = 240;

/// What a byte becomes in a line: itself if printable ASCII, `?` if not.
const fn printable(byte: u8) -> u8 {
    if matches!(byte, 0x20..=0x7E) {
        byte
    } else {
        b'?'
    }
}

/// A line being written into a fixed buffer.
struct Writer<'a> {
    out: &'a mut [u8; MAX],
    at: usize,
}

impl Writer<'_> {
    /// Append `text`, each byte made printable, as much as fits.
    fn put(&mut self, text: &str) {
        for &byte in text.as_bytes() {
            let Some(slot) = self.out.get_mut(self.at) else {
                return;
            };
            *slot = printable(byte);
            self.at = self.at.saturating_add(1);
        }
    }
}

/// Write the line for `event` of `kind` (or of the supervisor itself, for
/// `None`) with `detail` into `out`, and answer its length.
pub fn write(kind: Option<Kind>, event: &str, detail: &str, out: &mut [u8; MAX]) -> usize {
    let mut writer = Writer { out, at: 0 };
    writer.put("ferrgate[");
    writer.put(kind.map_or("super", Kind::name));
    writer.put("]: ");
    writer.put(event);
    if !detail.is_empty() {
        writer.put(" ");
        writer.put(detail);
    }
    writer.at
}
