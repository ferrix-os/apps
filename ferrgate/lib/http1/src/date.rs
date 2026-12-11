//! `Date` (RFC 9110 §5.6.7): the IMF-fixdate a response carries, from the
//! wall clock in seconds since 1970, or [`HttpDate::NO_CLOCK`]: RFC 9110
//! §6.6.1 says an origin server without a clock it can trust to be
//! reasonably accurate MUST NOT send `Date`, and under `max` a unit has none
//! yet (its realtime read is refused; d11f-https-2), so ferrgate's processes
//! send none until the platform gives them a trusted clock.

use core::fmt;

/// An IMF-fixdate: `Sun, 06 Nov 1994 08:49:37 GMT`, 29 bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct HttpDate([u8; 29]);

/// The latest second written: 9999-12-31T23:59:59Z. A later clock is
/// written as it.
const LATEST: u64 = 253_402_300_799;

/// The days' names, from Sunday.
const DAYS: [&[u8; 3]; 7] = [b"Sun", b"Mon", b"Tue", b"Wed", b"Thu", b"Fri", b"Sat"];

/// The months' names.
const MONTHS: [&[u8; 3]; 12] = [
    b"Jan", b"Feb", b"Mar", b"Apr", b"May", b"Jun", b"Jul", b"Aug", b"Sep", b"Oct", b"Nov", b"Dec",
];

impl HttpDate {
    /// No clock: a response carries no `Date` (RFC 9110 §6.6.1).
    pub const NO_CLOCK: HttpDate = HttpDate([0; 29]);

    /// Whether this is a date, not [`HttpDate::NO_CLOCK`].
    #[must_use]
    pub const fn known(&self) -> bool {
        self.0[0] != 0
    }

    /// The date `seconds` after 1970-01-01T00:00:00Z.
    #[must_use]
    #[allow(
        clippy::arithmetic_side_effects,
        reason = "every value is bounded by LATEST: days below 2^22, years below 10^4"
    )]
    pub fn from_unix(seconds: u64) -> HttpDate {
        let seconds = seconds.min(LATEST);
        let days = seconds / 86_400;
        let of_day = seconds % 86_400;
        // 1970-01-01 was a Thursday.
        let weekday = (days + 4) % 7;
        // The civil date of a day count (Howard Hinnant's `civil_from_days`,
        // over the proleptic Gregorian calendar, from 0000-03-01).
        let z = days + 719_468;
        let era = z / 146_097;
        let day_of_era = z - era * 146_097;
        let year_of_era =
            (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let month_index = (5 * day_of_year + 2) / 153;
        let day = day_of_year - (153 * month_index + 2) / 5 + 1;
        let month = if month_index < 10 {
            month_index + 3
        } else {
            month_index - 9
        };
        let year = year_of_era + era * 400 + u64::from(month <= 2);
        let mut out = *b"Thu, 01 Jan 1970 00:00:00 GMT";
        let name = DAYS
            .get(usize::try_from(weekday).unwrap_or(0))
            .copied()
            .unwrap_or(b"Thu");
        let month_name = MONTHS
            .get(usize::try_from(month - 1).unwrap_or(0))
            .copied()
            .unwrap_or(b"Jan");
        put(&mut out, 0, name);
        put_number(&mut out, 5, day, 2);
        put(&mut out, 8, month_name);
        put_number(&mut out, 12, year, 4);
        put_number(&mut out, 17, of_day / 3600, 2);
        put_number(&mut out, 20, of_day % 3600 / 60, 2);
        put_number(&mut out, 23, of_day % 60, 2);
        HttpDate(out)
    }

    /// Its bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 29] {
        &self.0
    }
}

/// Write `bytes` into `out` at `at`.
fn put(out: &mut [u8; 29], at: usize, bytes: &[u8]) {
    for (offset, &byte) in bytes.iter().enumerate() {
        if let Some(slot) = out.get_mut(at.saturating_add(offset)) {
            *slot = byte;
        }
    }
}

/// Write `value` in `width` decimal digits into `out` at `at`.
fn put_number(out: &mut [u8; 29], at: usize, value: u64, width: usize) {
    let mut left = value;
    for offset in (0..width).rev() {
        let digit = u8::try_from(left.checked_rem(10).unwrap_or(0)).unwrap_or(0);
        if let Some(slot) = out.get_mut(at.saturating_add(offset)) {
            *slot = b'0'.saturating_add(digit);
        }
        left = left.checked_div(10).unwrap_or(0);
    }
}

impl fmt::Debug for HttpDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.known() {
            return f.write_str("no clock");
        }
        f.write_str(core::str::from_utf8(&self.0).unwrap_or("?"))
    }
}

impl fmt::Display for HttpDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}
