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
/// client's `GET /app/hello` with ferrgate's forwarding fields alone (the
/// client's own `X-Forwarded-For` dropped) over TLS.
pub const FORWARDED: &[u8] =
    b"upstream answered: GET /app/hello HTTP/1.1; x-forwarded-for 10.0.2.2; x-forwarded-proto https";

/// A proxied answer, judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Proxied<'a> {
    /// Its status line, or `no answer`.
    pub status: &'a str,
    /// Whether the upstream's body says what [`FORWARDED`] says.
    pub forwarded: bool,
    /// Whether the upstream's `Server` and `X-Powered-By` are gone.
    pub dropped: bool,
}

impl Proxied<'_> {
    /// Whether it is the upstream's answer, relayed as ferrgate must.
    #[must_use]
    pub fn relayed(&self) -> bool {
        self.status == "HTTP/1.1 200 OK" && self.forwarded && self.dropped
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
        let good = b"HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\n\r\nupstream answered: GET /app/hello HTTP/1.1; x-forwarded-for 10.0.2.2; x-forwarded-proto https\n";
        assert!(proxied(good).relayed());
        let spoofed = b"HTTP/1.1 200 OK\r\n\r\nupstream answered: GET /app/hello HTTP/1.1; x-forwarded-for 10.6.6.6, 10.0.2.2; x-forwarded-proto https\n";
        assert!(!proxied(spoofed).relayed());
        let leaked = b"HTTP/1.1 200 OK\r\nServer: test-upstream\r\n\r\nupstream answered: GET /app/hello HTTP/1.1; x-forwarded-for 10.0.2.2; x-forwarded-proto https\n";
        assert!(!proxied(leaked).relayed());
    }
}
