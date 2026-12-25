//! The self-test `fg-super` runs when started from a shell rather than as a
//! service row (the MVP's app test `start`, under `max`): a bundle built in
//! memory and checked by its digest, then requests answered by `fg-http`'s
//! connection code over `fg-files`' answers, as the MVP serves them, with
//! each answer checked. No network: that waits for Ferrix's NS-4a and NS-6a.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use ferrgate_bundle::{Bundle, Error, Source, build};
use ferrgate_http::{After, Connection, Site};
use ferrgate_http1::response::Policy;
use ferrgate_http1::{HttpDate, Options};

/// One check's name and verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// What it checks.
    pub name: &'static str,
    /// Whether it held.
    pub passed: bool,
}

/// The site the self-test serves.
const INDEX: &str = "<!doctype html>\n<title>ferrgate</title>\n<h1>ferrgate on Ferrix</h1>\n";

/// The bundle's files.
fn sources() -> Vec<Source> {
    let files = [
        ("index.html", "text/html; charset=utf-8", INDEX),
        (
            "style.css",
            "text/css; charset=utf-8",
            "h1 { font-weight: 600 }\n",
        ),
        (
            "docs/index.html",
            "text/html; charset=utf-8",
            "<p>docs</p>\n",
        ),
        (".env", "text/plain", "SECRET=not-served\n"),
    ];
    files
        .iter()
        .map(|(path, content_type, contents)| Source {
            path: String::from(*path),
            content_type: String::from(*content_type),
            contents: Vec::from(contents.as_bytes()),
        })
        .collect()
}

/// What a fresh connection answers `request` with.
fn exchange(site: &Site<'_>, request: &str) -> (String, After) {
    let mut connection = Connection::new(Options::default());
    let mut out = Vec::new();
    let after = connection.receive(request.as_bytes(), site, &HttpDate::from_unix(0), &mut out);
    (String::from_utf8_lossy(&out).into_owned(), after)
}

/// Whether a request of `path` with `fields` answers `status`, with `more`
/// true of the response.
fn answers(
    site: &Site<'_>,
    path: &str,
    fields: &str,
    status: &str,
    more: impl Fn(&str) -> bool,
) -> bool {
    let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n{fields}\r\n");
    let (out, _) = exchange(site, &request);
    out.starts_with(&format!("HTTP/1.1 {status} ")) && more(&out)
}

/// Run every check.
#[must_use]
pub fn run() -> Vec<Check> {
    let mut checks = Vec::new();
    let Ok(bytes) = build(&sources()) else {
        checks.push(Check {
            name: "bundle-build",
            passed: false,
        });
        return checks;
    };
    let digest = ferrix_sha256::digest(&bytes);
    let mut tampered = bytes.clone();
    if let Some(byte) = tampered.last_mut() {
        *byte ^= 1;
    }
    checks.push(Check {
        name: "bundle-digest-refuses-a-changed-byte",
        passed: Bundle::open(&tampered, &digest).err() == Some(Error::Digest),
    });
    let Ok(bundle) = Bundle::open(&bytes, &digest) else {
        checks.push(Check {
            name: "bundle-open",
            passed: false,
        });
        return checks;
    };
    let site = Site {
        files: &bundle,
        tls: false,
        policy: Policy::DEFAULT,
        hidden: false,
        routes: &[],
        peer: None,
        sni: None,
        redirect: false,
        limiter: None,
        log: None,
        connection: 0,
    };
    let index = answers(&site, "/", "", "200", |out| {
        out.ends_with(INDEX)
            && out.contains("\r\ncontent-type: text/html; charset=utf-8\r\n")
            && out.contains("\r\nx-content-type-options: nosniff\r\n")
            && !out.contains("\r\nserver:")
    });
    checks.push(Check {
        name: "get-index-from-the-bundle",
        passed: index,
    });
    let (out, _) = exchange(&site, "GET / HTTP/1.1\r\nHost: localhost\r\n\r\n");
    let etag = out
        .lines()
        .find_map(|line| line.strip_prefix("etag: "))
        .map(String::from)
        .unwrap_or_default();
    checks.push(Check {
        name: "if-none-match-is-304",
        passed: !etag.is_empty()
            && answers(
                &site,
                "/",
                &format!("If-None-Match: {etag}\r\n"),
                "304",
                |out| out.ends_with("\r\n\r\n"),
            ),
    });
    checks.push(Check {
        name: "directory-index",
        passed: answers(&site, "/docs/", "", "200", |out| {
            out.ends_with("<p>docs</p>\n")
        }),
    });
    checks.push(Check {
        name: "missing-is-404",
        passed: answers(&site, "/missing", "", "404", |_| true),
    });
    checks.push(Check {
        name: "hidden-is-404",
        passed: answers(&site, "/.env", "", "404", |out| !out.contains("SECRET")),
    });
    checks.push(Check {
        name: "dot-segment-is-400-and-closes",
        passed: answers(&site, "/docs/../.env", "", "400", |out| {
            out.contains("\r\nconnection: close\r\n") && !out.contains("SECRET")
        }),
    });
    let (smuggled, after) = exchange(
        &site,
        "POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 4\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
    );
    checks.push(Check {
        name: "cl-with-te-is-400-and-closes",
        passed: smuggled.starts_with("HTTP/1.1 400 ") && after == After::Close,
    });
    let tls = Site { tls: true, ..site };
    checks.push(Check {
        name: "tls-responses-get-hsts",
        passed: answers(&tls, "/", "", "200", |out| {
            out.contains("\r\nstrict-transport-security: max-age=31536000; includeSubDomains\r\n")
        }),
    });
    checks
}
