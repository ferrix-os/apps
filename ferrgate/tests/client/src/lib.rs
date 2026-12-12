//! The test client's logic, host-tested: what it judges an answer by (its
//! status line, and whether the test site's page is in it), and its TLS 1.3
//! client ([`tls`]).

#![no_std]

extern crate alloc;

pub mod tls;

#[cfg(target_os = "none")]
pub mod native;

/// What the test site's page says.
pub const MARK: &[u8] = b"ferrgate served this page through fg-net, fg-http and fg-files";

/// An answer, judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Verdict<'a> {
    /// Its status line, or `no answer`.
    pub status: &'a str,
    /// Whether the page is in it.
    pub marked: bool,
}

impl Verdict<'_> {
    /// Whether it is the page, served.
    #[must_use]
    pub fn served(&self) -> bool {
        self.status == "HTTP/1.1 200 OK" && self.marked
    }
}

/// Judge `answer`.
#[must_use]
pub fn verdict(answer: &[u8]) -> Verdict<'_> {
    let status = answer
        .split(|&byte| byte == b'\r')
        .next()
        .filter(|line| !line.is_empty())
        .and_then(|line| core::str::from_utf8(line).ok())
        .unwrap_or("no answer");
    Verdict {
        status,
        marked: answer.windows(MARK.len()).any(|window| window == MARK),
    }
}

/// What the test upstream says it was asked, when ferrgate sent it the
/// client's `GET /app/hello` with the route's prefix stripped (its
/// `strip_prefix` middleware) and ferrgate's forwarding fields alone (the
/// client's own `X-Forwarded-For` dropped) over TLS.
pub const FORWARDED: &[u8] =
    b"upstream answered: GET /hello HTTP/1.1; x-forwarded-for 10.0.2.2; x-forwarded-proto https";

/// A proxied answer, judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Proxied<'a> {
    /// Its status line, or `no answer`.
    pub status: &'a str,
    /// Whether the upstream's body says what [`FORWARDED`] says.
    pub forwarded: bool,
    /// Whether the upstream's `Server` and `X-Powered-By` are gone.
    pub dropped: bool,
    /// Whether the route's `headers` middleware set `x-served-by`.
    pub marked: bool,
}

impl Proxied<'_> {
    /// Whether it is the upstream's answer, relayed as ferrgate must.
    #[must_use]
    pub fn relayed(&self) -> bool {
        self.status == "HTTP/1.1 200 OK" && self.forwarded && self.dropped && self.marked
    }
}

/// Judge a proxied `answer`.
#[must_use]
pub fn proxied(answer: &[u8]) -> Proxied<'_> {
    let head_end = answer
        .windows(4)
        .position(|four| four == b"\r\n\r\n")
        .unwrap_or(answer.len());
    let head = answer.get(..head_end).unwrap_or(&[]);
    let has = |name: &[u8]| {
        head.split(|&byte| byte == b'\n').any(|line| {
            line.get(..name.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(name))
        })
    };
    Proxied {
        status: verdict(answer).status,
        forwarded: answer
            .windows(FORWARDED.len())
            .any(|window| window == FORWARDED),
        dropped: !has(b"server:") && !has(b"x-powered-by:"),
        marked: has(b"x-served-by: ferrgate-test"),
    }
}

/// A response field's value in `answer`'s head, by its lower-case name.
#[must_use]
pub fn field<'a>(answer: &'a [u8], name: &[u8]) -> Option<&'a str> {
    let head_end = answer
        .windows(4)
        .position(|four| four == b"\r\n\r\n")
        .unwrap_or(answer.len());
    answer
        .get(..head_end)
        .unwrap_or(&[])
        .split(|&byte| byte == b'\n')
        .find_map(|line| {
            let colon = line.iter().position(|&byte| byte == b':')?;
            let (key, value) = line.split_at(colon);
            key.eq_ignore_ascii_case(name).then(|| {
                core::str::from_utf8(value.get(1..).unwrap_or(&[]))
                    .unwrap_or("")
                    .trim()
            })
        })
}

/// `bytes` in base64 (RFC 4648, with padding).
#[must_use]
pub fn base64(bytes: &[u8]) -> alloc::string::String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = alloc::string::String::new();
    for group in bytes.chunks(3) {
        let [a, b, c] = [0, 1, 2].map(|at| group.get(at).copied().unwrap_or(0));
        let bits = u32::from(a).wrapping_shl(16) | u32::from(b).wrapping_shl(8) | u32::from(c);
        for at in 0..4_u32 {
            let shift = 18_u32.wrapping_sub(at.wrapping_mul(6));
            let index = usize::try_from(bits.wrapping_shr(shift) & 63).unwrap_or(0);
            let used = usize::try_from(at).unwrap_or(0) <= group.len();
            out.push(if used {
                char::from(ALPHABET.get(index).copied().unwrap_or(b'A'))
            } else {
                '='
            });
        }
    }
    out
}

/// Whether `answer`'s `Date` agrees with the kernel's wall clock, read in
/// whole seconds just before (`before`) and just after (`after`) the
/// request (Ferrix's NATIVE-SERVICES.md §8, NS-11a; ledger 12243 W8): an
/// IMF-fixdate naming a second between the two when the kernel answered,
/// and no `Date` at all when it refused both reads.
#[must_use]
pub fn date_agrees(answer: &[u8], before: Option<u64>, after: Option<u64>) -> bool {
    use alloc::string::ToString as _;
    match (field(answer, b"date"), before, after) {
        (None, None, None) => true,
        (Some(text), Some(from), Some(to)) if to >= from && to - from < 60 => (from..=to)
            .any(|second| ferrgate_http1::HttpDate::from_unix(second).to_string() == text),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pem_block_decodes() {
        let text = "x\n-----BEGIN TEST-----\nAAEC/w==\n-----END TEST-----\n";
        assert_eq!(tls::pem(text), [0, 1, 2, 255]);
    }

    #[test]
    fn the_date_agrees_with_the_kernels_clock_or_is_absent_without_one() {
        // 784111777 is Sun, 06 Nov 1994 08:49:37 GMT (RFC 9110 §5.6.7).
        let dated = b"HTTP/1.1 200 OK\r\ndate: Sun, 06 Nov 1994 08:49:37 GMT\r\n\r\nDate: no";
        let undated =
            b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nDate: Sun, 06 Nov 1994 08:49:37 GMT";
        assert!(date_agrees(dated, Some(784_111_776), Some(784_111_777)));
        assert!(!date_agrees(dated, Some(784_111_778), Some(784_111_779)));
        assert!(!date_agrees(dated, None, None));
        assert!(date_agrees(undated, None, None));
        assert!(!date_agrees(undated, Some(784_111_777), Some(784_111_777)));
    }

    #[test]
    fn the_page_served_is_told_from_anything_else() {
        let mut page = b"HTTP/1.1 200 OK\r\ncontent-length: 70\r\n\r\n<h1>".to_vec();
        page.extend_from_slice(MARK);
        assert!(verdict(&page).served());
        assert!(!verdict(b"HTTP/1.1 404 Not Found\r\n\r\n").served());
        assert!(!verdict(b"HTTP/1.1 200 OK\r\n\r\nother").served());
        assert_eq!(verdict(b"").status, "no answer");
    }

    #[test]
    fn a_proxied_answer_is_judged_by_what_went_up_and_what_was_dropped() {
        let good = b"HTTP/1.1 200 OK\r\nx-served-by: ferrgate-test\r\ncontent-type: text/plain\r\n\r\nupstream answered: GET /hello HTTP/1.1; x-forwarded-for 10.0.2.2; x-forwarded-proto https\n";
        assert!(proxied(good).relayed());
        let spoofed = b"HTTP/1.1 200 OK\r\n\r\nupstream answered: GET /hello HTTP/1.1; x-forwarded-for 10.6.6.6, 10.0.2.2; x-forwarded-proto https\n";
        assert!(!proxied(spoofed).relayed());
        let leaked = b"HTTP/1.1 200 OK\r\nServer: test-upstream\r\n\r\nupstream answered: GET /hello HTTP/1.1; x-forwarded-for 10.0.2.2; x-forwarded-proto https\n";
        assert!(!proxied(leaked).relayed());
    }

    #[test]
    fn a_field_is_found_by_its_name_in_the_head_alone() {
        let answer = b"HTTP/1.1 308 Permanent Redirect\r\nLocation: https://ferrgate.test/a\r\n\r\nlocation: no";
        assert_eq!(field(answer, b"location"), Some("https://ferrgate.test/a"));
        assert_eq!(field(answer, b"server"), None);
    }

    #[test]
    fn base64_is_rfc_4648() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64(&[0xff, 0xfe, 0x00]), "//4A");
    }
}
