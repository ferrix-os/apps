//! The machine's log, on its way to the bucket: what the kernel, its programs
//! and the Linux side print, as the kernel's log has it. This unit reads it
//! (its service's `reads-log`), and the Linux side cannot reach what it holds,
//! so what was once printed is not taken back.

use alloc::string::String;
use core::fmt::Write as _;

use ferrgate_unit::LogRing;

/// The most of a line that is kept, bytes.
pub const MOST_LINE: usize = 1_000;
/// What waits for the bucket at most, bytes and lines.
const MOST: usize = 524_288;
const MOST_LINES: usize = 8_192;
/// The bucket gets it this often, milliseconds, or when it is this long.
const EVERY: u64 = 300_000;
const LONG: usize = 131_072;
/// A line that prompts is stored this long after, so that what follows it
/// comes along.
const PROMPTLY: u64 = 5_000;

/// The lines that wait, and when they go.
pub struct Journal {
    ring: LogRing<MOST, MOST_LINES>,
    /// The next line's number in the kernel's log.
    pub next: u64,
    due: u64,
    prompt: Option<String>,
}

impl Journal {
    /// Nothing read yet at `t`, milliseconds.
    #[must_use]
    pub fn new(prompt: Option<String>, t: u64) -> Self {
        Self {
            ring: LogRing::default(),
            next: 0,
            due: t.saturating_add(PROMPTLY),
            prompt,
        }
    }

    /// Take line `seq`, which began `age` microseconds ago; `kernels` when the
    /// kernel vouches for who wrote it. `clock` is the time now, seconds.
    pub fn take(&mut self, seq: u64, (clock, age): (u64, u64), kernels: bool, text: &[u8], t: u64) {
        let lost = seq.saturating_sub(self.next);
        self.next = seq.saturating_add(1);
        let text = text.strip_suffix(b"\n").unwrap_or(text);
        let mut line = String::new();
        let at = clock.saturating_mul(1000).saturating_sub(age / 1000);
        let _ = write!(line, r#"{{"ms":{at},"seq":{seq}"#);
        if lost != 0 {
            let _ = write!(line, r#","lost":{lost}"#);
        }
        if kernels {
            line.push_str(r#","kernel":true"#);
        }
        line.push_str(r#","text":""#);
        for &byte in text.iter().take(MOST_LINE) {
            match byte {
                b'"' | b'\\' => {
                    line.push('\\');
                    line.push(char::from(byte));
                }
                b' '..=b'~' => line.push(char::from(byte)),
                _ => {
                    let _ = write!(line, "\\u{byte:04x}");
                }
            }
        }
        line.push('"');
        if text.len() > MOST_LINE {
            line.push_str(r#","cut":true"#);
        }
        line.push_str("}\n");
        self.ring.push(line.as_bytes(), t / 1000);
        let prompts = self.prompt.as_ref().is_some_and(|prompt| {
            text.windows(prompt.len().max(1))
                .any(|part| part == prompt.as_bytes())
        });
        if prompts {
            self.due = self.due.min(t.saturating_add(PROMPTLY));
        }
    }

    /// Whether to store what there is.
    #[must_use]
    pub fn due(&self, t: u64) -> bool {
        self.ring.queued() != 0
            && (t >= self.due
                || (self.ring.queued() >= LONG && self.due <= t.saturating_add(EVERY - 60_000)))
    }

    /// What there is.
    pub fn lines(&mut self) -> &[u8] {
        self.ring.lines()
    }

    /// An attempt to store it ended at `t`.
    pub fn stored(&mut self, kept: bool, t: u64) {
        self.due = t.saturating_add(EVERY);
        if kept {
            self.ring.delivered();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_json_whatever_it_holds_and_says_what_was_lost_before_it() {
        let mut journal = Journal::new(None, 0);
        journal.take(0, (100, 2_500_000), true, b"  [6] up\n", 0);
        journal.take(3, (100, 0), false, b"\"\\\x1b\xff{", 0);
        let lines = core::str::from_utf8(journal.lines()).unwrap();
        assert_eq!(
            lines,
            "{\"ms\":97500,\"seq\":0,\"kernel\":true,\"text\":\"  [6] up\"}\n\
             {\"ms\":100000,\"seq\":3,\"lost\":2,\"text\":\"\\\"\\\\\\u001b\\u00ff{\"}\n"
        );
        journal.take(4, (100, 0), false, &[b'a'; MOST_LINE + 1], 0);
        assert!(journal.lines().ends_with(b"a\",\"cut\":true}\n"));
    }

    #[test]
    fn it_goes_every_five_minutes_and_soon_after_a_line_that_prompts() {
        let mut journal = Journal::new(Some("login accepted".into()), 0);
        assert!(!journal.due(PROMPTLY), "nothing to store");
        journal.take(0, (1, 0), true, b"boot", 0);
        assert!(journal.due(PROMPTLY));
        journal.stored(false, PROMPTLY);
        assert!(!journal.due(PROMPTLY + 1) && journal.due(PROMPTLY + EVERY));
        assert_eq!(journal.next, 1);
        journal.take(1, (1, 0), false, b"sshd: login accepted peer=x", 20_000);
        assert!(!journal.due(20_000) && journal.due(20_000 + PROMPTLY));
        journal.stored(true, 30_000);
        assert!(!journal.due(u64::MAX));
    }
}
