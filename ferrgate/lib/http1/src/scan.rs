//! Where a request head ends, read one byte at a time.
//!
//! The scanner sees every byte of a head before anything else does, left to
//! right, and holds the shape rules that need no parse: CRLF line ends only
//! (a bare LF or CR is refused where it stands), a request line within its
//! limit, each field line within its limit, the header section within its
//! limit, the field count within its limit. Because it decides one byte at
//! a time, from the bytes before it alone, how the input is cut into chunks
//! cannot change what it decides, and the head it delimits is never kept
//! past the limits.

use crate::limits::Limits;
use crate::refusal::Refusal;

/// What the scanner says of a byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scan {
    /// The head goes on.
    More,
    /// The byte ended the head: the empty line after the fields.
    Complete,
    /// The head breaks a rule at this byte.
    Refused(Refusal),
}

/// The state of a head being scanned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scanner {
    line_max: usize,
    field_max: usize,
    section_max: usize,
    count_max: usize,
    /// Bytes of the current line before its CR.
    line: usize,
    /// Bytes of the header section so far.
    section: usize,
    /// Field lines so far.
    fields: usize,
    /// Whether the request line is still being read.
    request_line: bool,
    /// Whether the last byte was a CR.
    cr: bool,
}

impl Scanner {
    /// A scanner for a head under `limits`. The request line may be as long
    /// as the longest method, the longest target and `HTTP/1.1` with their
    /// two spaces.
    #[must_use]
    pub const fn new(limits: &Limits) -> Scanner {
        Scanner {
            line_max: limits
                .method
                .saturating_add(limits.request_target)
                .saturating_add(10),
            field_max: limits.header_field,
            section_max: limits.header_section,
            count_max: limits.header_count,
            line: 0,
            section: 0,
            fields: 0,
            request_line: true,
            cr: false,
        }
    }

    /// Scan one byte.
    pub fn byte(&mut self, byte: u8) -> Scan {
        if self.cr {
            self.cr = false;
            if byte != b'\n' {
                return Scan::Refused(Refusal::BareCr);
            }
            if self.request_line {
                if self.line == 0 {
                    return Scan::Refused(Refusal::EmptyRequestLine);
                }
                self.request_line = false;
                self.line = 0;
                return Scan::More;
            }
            if let Some(refusal) = self.count_section() {
                return Scan::Refused(refusal);
            }
            if self.line == 0 {
                return Scan::Complete;
            }
            self.fields = self.fields.saturating_add(1);
            if self.fields > self.count_max {
                return Scan::Refused(Refusal::TooManyFields);
            }
            self.line = 0;
            return Scan::More;
        }
        match byte {
            b'\r' => {
                self.cr = true;
                if !self.request_line
                    && let Some(refusal) = self.count_section()
                {
                    return Scan::Refused(refusal);
                }
                Scan::More
            }
            b'\n' => Scan::Refused(Refusal::BareLf),
            _ => {
                self.line = self.line.saturating_add(1);
                if self.request_line {
                    if self.line > self.line_max {
                        return Scan::Refused(Refusal::RequestLineTooLong);
                    }
                    return Scan::More;
                }
                if let Some(refusal) = self.count_section() {
                    return Scan::Refused(refusal);
                }
                if self.line > self.field_max {
                    return Scan::Refused(Refusal::FieldTooLong);
                }
                Scan::More
            }
        }
    }

    /// Count one byte of the header section against its limit.
    fn count_section(&mut self) -> Option<Refusal> {
        self.section = self.section.saturating_add(1);
        (self.section > self.section_max).then_some(Refusal::SectionTooLarge)
    }

    /// The most bytes a head can hold before the scanner refuses it: the
    /// request line with its CRLF, and the section.
    #[must_use]
    pub const fn most(&self) -> usize {
        self.line_max
            .saturating_add(2)
            .saturating_add(self.section_max)
    }
}
