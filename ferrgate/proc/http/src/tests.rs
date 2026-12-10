use ferrgate_bundle::{Source, build};

use super::*;

const INDEX: &str = "<!doctype html><h1>ferrgate</h1>\n";

fn bundle_bytes() -> Vec<u8> {
    let files = [
        ("index.html", "text/html; charset=utf-8", INDEX),
        ("style.css", "text/css; charset=utf-8", "h1{}"),
        (".env", "text/plain", "SECRET=1"),
    ];
    let sources: Vec<Source> = files
        .iter()
        .map(|(path, content_type, contents)| Source {
            path: (*path).into(),
            content_type: (*content_type).into(),
            contents: contents.as_bytes().to_vec(),
        })
        .collect();
    build(&sources).unwrap()
}

fn site(bytes: &[u8], tls: bool) -> Site<'_> {
    Site {
        bundle: Bundle::open(bytes, &ferrix_sha256::digest(bytes)).unwrap(),
        tls,
        policy: Policy::DEFAULT,
        hidden: false,
    }
}

/// What a fresh connection answers `input` with, and whether it stays open.
fn exchange(input: &str, tls: bool) -> (String, After) {
    let bytes = bundle_bytes();
    let site = site(&bytes, tls);
    let mut connection = Connection::new(Options::default());
    let mut out = Vec::new();
    let after = connection.receive(input.as_bytes(), &site, &HttpDate::from_unix(0), &mut out);
    (String::from_utf8(out).unwrap(), after)
}

#[test]
fn a_file_is_served_with_its_type_etag_and_secure_headers() {
    let (out, after) = exchange("GET / HTTP/1.1\r\nHost: localhost\r\n\r\n", false);
    assert!(out.starts_with("HTTP/1.1 200 OK\r\n"), "{out}");
    assert!(out.contains("\r\ncontent-type: text/html; charset=utf-8\r\n"));
    assert!(out.contains("\r\netag: \""));
    assert!(out.contains("\r\nx-content-type-options: nosniff\r\n"));
    assert!(out.contains(&format!("\r\ncontent-length: {}\r\n", INDEX.len())));
    assert!(out.ends_with(&format!("\r\n\r\n{INDEX}")));
    assert!(!out.contains("strict-transport-security"));
    assert_eq!(after, After::Open);
    let (tls, _) = exchange("GET /index.html HTTP/1.1\r\nHost: localhost\r\n\r\n", true);
    for header in [
        "strict-transport-security: max-age=31536000; includeSubDomains",
        "content-security-policy: ",
        "permissions-policy: ",
        "cross-origin-opener-policy: same-origin",
    ] {
        assert!(tls.contains(header), "{header} in {tls}");
    }
    let (css, _) = exchange("GET /style.css HTTP/1.1\r\nHost: localhost\r\n\r\n", true);
    assert!(!css.contains("content-security-policy"));
}

#[test]
fn head_has_the_length_and_no_body() {
    let (out, _) = exchange("HEAD / HTTP/1.1\r\nHost: localhost\r\n\r\n", false);
    assert!(out.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(out.contains(&format!("\r\ncontent-length: {}\r\n", INDEX.len())));
    assert!(out.ends_with("\r\n\r\n"));
}

#[test]
fn the_etag_makes_a_304() {
    let (out, _) = exchange("GET / HTTP/1.1\r\nHost: localhost\r\n\r\n", false);
    let etag = out
        .lines()
        .find_map(|line| line.strip_prefix("etag: "))
        .unwrap()
        .to_owned();
    let (again, after) = exchange(
        &format!("GET / HTTP/1.1\r\nHost: localhost\r\nIf-None-Match: {etag}\r\n\r\n"),
        false,
    );
    assert!(
        again.starts_with("HTTP/1.1 304 Not Modified\r\n"),
        "{again}"
    );
    assert!(again.ends_with("\r\n\r\n"));
    assert!(!again.contains("content-length"));
    assert_eq!(after, After::Open);
}

#[test]
fn missing_and_hidden_files_are_404() {
    for path in ["/missing", "/.env", "/style.css/x"] {
        let (out, after) = exchange(&format!("GET {path} HTTP/1.1\r\nHost: a\r\n\r\n"), false);
        assert!(
            out.starts_with("HTTP/1.1 404 Not Found\r\n"),
            "{path}: {out}"
        );
        assert_eq!(after, After::Open);
    }
}

#[test]
fn refusals_are_answered_and_close() {
    for (input, status) in [
        ("GET /a/../index.html HTTP/1.1\r\nHost: a\r\n\r\n", "400"),
        (
            "GET / HTTP/1.1\r\nHost: a\r\nContent-Length: 1\r\nTransfer-Encoding: chunked\r\n\r\n",
            "400",
        ),
        ("GET / HTTP/1.1\nHost: a\r\n\r\n", "400"),
        ("GET / HTTP/2.0\r\nHost: a\r\n\r\n", "505"),
        (
            "GET / HTTP/1.1\r\nHost: a\r\nContent-Length: 4\r\n\r\nbody",
            "413",
        ),
    ] {
        let (out, after) = exchange(input, false);
        assert!(
            out.starts_with(&format!("HTTP/1.1 {status} ")),
            "{input:?}: {out}"
        );
        assert!(out.contains("\r\nconnection: close\r\n"));
        assert_eq!(after, After::Close);
    }
}

#[test]
fn other_methods_are_405_with_allow() {
    let (out, after) = exchange("DELETE / HTTP/1.1\r\nHost: a\r\n\r\n", false);
    assert!(out.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"));
    assert!(out.contains("\r\nallow: GET, HEAD\r\n"));
    assert_eq!(after, After::Open);
}

#[test]
fn pipelined_requests_are_answered_in_order_and_close_stops_reading() {
    let input = "GET /style.css HTTP/1.1\r\nHost: a\r\n\r\nGET / HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\nGET /style.css HTTP/1.1\r\nHost: a\r\n\r\n";
    let (out, after) = exchange(input, false);
    assert_eq!(out.matches("HTTP/1.1 200 OK\r\n").count(), 2);
    let css = out.find("h1{}").unwrap();
    let html = out.find("<h1>ferrgate</h1>").unwrap();
    assert!(css < html);
    assert!(out.contains("\r\nconnection: close\r\n"));
    assert_eq!(after, After::Close);
}

#[test]
fn http10_keeps_alive_only_when_asked() {
    let (out, after) = exchange("GET / HTTP/1.0\r\nHost: a\r\n\r\n", false);
    assert!(out.contains("\r\nconnection: close\r\n"));
    assert_eq!(after, After::Close);
    let (out, after) = exchange(
        "GET / HTTP/1.0\r\nHost: a\r\nConnection: keep-alive\r\n\r\n",
        false,
    );
    assert!(out.contains("\r\nconnection: keep-alive\r\n"));
    assert_eq!(after, After::Open);
}

#[test]
fn a_request_cut_anywhere_is_answered_the_same() {
    let input = b"GET /style.css HTTP/1.1\r\nHost: a\r\n\r\nGET / HTTP/1.1\r\nHost: a\r\n\r\n";
    let bytes = bundle_bytes();
    let site = site(&bytes, false);
    let date = HttpDate::from_unix(0);
    let mut whole = Vec::new();
    let _ = Connection::new(Options::default()).receive(input, &site, &date, &mut whole);
    for cut in 0..=input.len() {
        let mut connection = Connection::new(Options::default());
        let mut out = Vec::new();
        let _ = connection.receive(&input[..cut], &site, &date, &mut out);
        let _ = connection.receive(&input[cut..], &site, &date, &mut out);
        assert_eq!(out, whole, "cut at {cut}");
    }
}
