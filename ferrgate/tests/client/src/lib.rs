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
}
