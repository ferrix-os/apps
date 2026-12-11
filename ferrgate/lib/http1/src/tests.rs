//! The rules of `docs/PROTOCOLS.md` §2, one test each, and the properties of
//! [`crate::check`] over a corpus cut every way.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test fixtures: small known numbers"
)]

use crate::check::{Item, chunking_holds, cut, transcript, upstream_round_trip};
use crate::date::HttpDate;
use crate::head::{Form, Framing, Method, Version};
use crate::host::Authority;
use crate::limits::{AliasNames, Limits, Options, Scheme};
use crate::parser::{Event, RequestParser};
use crate::refusal::Refusal;
use crate::response::{self, Body, Context, Origin, Persist, Policy, Response};
use ferrgate_pathrules::Refusal as PathRefusal;

fn options() -> Options {
    Options::default()
}

/// What the whole input gives.
fn run(input: &str) -> Vec<Item> {
    transcript(&options(), [input.as_bytes()])
}

/// The one refusal of an input whose head is refused.
fn refused(input: &str) -> Refusal {
    refused_with(&options(), input)
}

fn refused_with(options: &Options, input: &str) -> Refusal {
    let items = transcript(options, [input.as_bytes()]);
    match items.last() {
        Some(Item::Refused(refusal)) => *refusal,
        other => panic!("{input:?} was not refused: {other:?} in {items:?}"),
    }
}

/// The head of an accepted request.
fn head(input: &str) -> crate::head::RequestHead {
    head_with(&options(), input)
}

fn head_with(options: &Options, input: &str) -> crate::head::RequestHead {
    let items = transcript(options, [input.as_bytes()]);
    match items.first() {
        Some(Item::Head(head)) => head.clone(),
        other => panic!("{input:?} gave no head: {other:?} in {items:?}"),
    }
}

const GET: &str = "GET /index.html HTTP/1.1\r\nHost: example.org\r\n\r\n";

#[test]
fn a_plain_request_is_read_into_its_canonical_form() {
    let head = head(
        "GET /a/%62/c?x=1&y=%20 HTTP/1.1\r\nHost: Example.ORG.\r\nUser-Agent:  curl/8  \r\nAccept: */*\r\n\r\n",
    );
    assert_eq!(head.method, Method::Get);
    assert_eq!(head.version, Version::Http11);
    assert_eq!(head.form, Form::Origin);
    assert_eq!(head.path.as_ref().unwrap().segments(), ["a", "b", "c"]);
    assert_eq!(head.query.as_deref(), Some("x=1&y=%20"));
    assert_eq!(
        head.authority,
        Authority {
            host: "example.org".into(),
            port: None
        }
    );
    assert_eq!(head.field("user-agent"), Some(&b"curl/8"[..]));
    assert_eq!(head.field("accept"), Some(&b"*/*"[..]));
    assert_eq!(head.framing, Framing::None);
    assert!(head.persist);
    assert_eq!(run(GET).len(), 2);
    assert_eq!(run(GET).last(), Some(&Item::End));
}

#[test]
fn line_ends_are_crlf_only() {
    assert_eq!(refused("GET / HTTP/1.1\nHost: a\r\n\r\n"), Refusal::BareLf);
    assert_eq!(refused("GET / HTTP/1.1\r\nHost: a\n\r\n"), Refusal::BareLf);
    assert_eq!(refused("GET / HTTP/1.1\r\nHost: a\r\n\n"), Refusal::BareLf);
    assert_eq!(refused("GET / HTTP/1.1\rHost: a\r\n\r\n"), Refusal::BareCr);
    assert_eq!(
        refused("GET / HTTP/1.1\r\nHost: a\rb\r\n\r\n"),
        Refusal::BareCr
    );
    assert_eq!(
        refused("\r\nGET / HTTP/1.1\r\n\r\n"),
        Refusal::EmptyRequestLine
    );
}

#[test]
fn the_request_line_takes_single_spaces_only() {
    for line in [
        "GET  / HTTP/1.1",
        "GET / HTTP/1.1 ",
        " GET / HTTP/1.1",
        "GET /",
        "GET",
        "GET\t/ HTTP/1.1",
        "GET / HTTP/1.1 x",
    ] {
        let input = format!("{line}\r\nHost: a\r\n\r\n");
        let refusal = refused(&input);
        assert!(
            matches!(
                refusal,
                Refusal::BadRequestLine | Refusal::BadVersion | Refusal::BadMethod
            ),
            "{line:?}: {refusal:?}"
        );
    }
}

#[test]
fn methods_are_tokens_and_trace_and_connect_are_not_implemented() {
    assert_eq!(
        refused("TRACE / HTTP/1.1\r\nHost: a\r\n\r\n"),
        Refusal::MethodNotImplemented
    );
    assert_eq!(refused("TRACE / HTTP/1.1\r\nHost: a\r\n\r\n").status(), 501);
    assert_eq!(
        refused("CONNECT a:443 HTTP/1.1\r\nHost: a\r\n\r\n"),
        Refusal::MethodNotImplemented
    );
    assert_eq!(
        refused("G(T / HTTP/1.1\r\nHost: a\r\n\r\n"),
        Refusal::BadMethod
    );
    let long = format!("{} / HTTP/1.1\r\nHost: a\r\n\r\n", "A".repeat(33));
    assert_eq!(refused(&long), Refusal::BadMethod);
    let head = head("PURGE / HTTP/1.1\r\nHost: a\r\n\r\n");
    assert_eq!(head.method, Method::Other("PURGE".into()));
    // Methods are case-sensitive: `get` is another method, not GET.
    assert_eq!(
        head_with(&options(), "get / HTTP/1.1\r\nHost: a\r\n\r\n").method,
        Method::Other("get".into())
    );
}

#[test]
fn versions_are_1_1_and_1_0_only() {
    assert_eq!(
        refused("GET / HTTP/2.0\r\nHost: a\r\n\r\n"),
        Refusal::VersionNotSupported
    );
    assert_eq!(refused("GET / HTTP/2.0\r\nHost: a\r\n\r\n").status(), 505);
    assert_eq!(
        refused("GET / HTTP/0.9\r\nHost: a\r\n\r\n"),
        Refusal::VersionNotSupported
    );
    assert_eq!(
        refused("GET / http/1.1\r\nHost: a\r\n\r\n"),
        Refusal::BadVersion
    );
    assert_eq!(
        refused("GET / HTTP/1.10\r\nHost: a\r\n\r\n"),
        Refusal::BadVersion
    );
    assert_eq!(
        refused("GET / HTTP/1\r\nHost: a\r\n\r\n"),
        Refusal::BadVersion
    );
    let no_10 = Options {
        http10: false,
        ..options()
    };
    assert_eq!(
        refused_with(&no_10, "GET / HTTP/1.0\r\nHost: a\r\n\r\n"),
        Refusal::VersionNotSupported
    );
    assert_eq!(
        head("GET / HTTP/1.0\r\nHost: a\r\n\r\n").version,
        Version::Http10
    );
}

#[test]
fn targets_are_origin_absolute_of_the_scheme_or_asterisk_with_options() {
    assert_eq!(
        refused("GET * HTTP/1.1\r\nHost: a\r\n\r\n"),
        Refusal::AsteriskNotOptions
    );
    let star = head("OPTIONS * HTTP/1.1\r\nHost: a\r\n\r\n");
    assert_eq!(star.form, Form::Asterisk);
    assert_eq!(star.path, None);
    // Authority-form and rootless targets.
    assert_eq!(
        refused("GET a:443 HTTP/1.1\r\nHost: a\r\n\r\n"),
        Refusal::BadTarget
    );
    assert_eq!(
        refused("GET http:example.com/x HTTP/1.1\r\nHost: example.com\r\n\r\n"),
        Refusal::BadTarget
    );
    assert_eq!(
        refused("GET x HTTP/1.1\r\nHost: a\r\n\r\n"),
        Refusal::BadTarget
    );
    // Absolute-form: the listener's scheme, the Host's authority.
    let absolute = head("GET HTTP://Example.org/a?q HTTP/1.1\r\nHost: example.org\r\n\r\n");
    assert_eq!(absolute.form, Form::Absolute);
    assert_eq!(absolute.path.unwrap().encode(), "/a");
    assert_eq!(absolute.query.as_deref(), Some("q"));
    assert_eq!(
        head("GET http://a:80 HTTP/1.1\r\nHost: a\r\n\r\n").path,
        Some(ferrgate_pathrules::CanonicalPath::root())
    );
    assert_eq!(
        refused("GET http://b/ HTTP/1.1\r\nHost: a\r\n\r\n"),
        Refusal::HostMismatch
    );
    assert_eq!(
        refused("GET http://a:8080/ HTTP/1.1\r\nHost: a\r\n\r\n"),
        Refusal::HostMismatch
    );
    assert_eq!(
        refused("GET https://a/ HTTP/1.1\r\nHost: a\r\n\r\n"),
        Refusal::SchemeMismatch
    );
    assert_eq!(
        refused("GET http://u@a/ HTTP/1.1\r\nHost: a\r\n\r\n"),
        Refusal::BadTarget
    );
    let tls = Options {
        scheme: Scheme::Https,
        ..options()
    };
    assert_eq!(
        head_with(&tls, "GET https://a/ HTTP/1.1\r\nHost: a:443\r\n\r\n").form,
        Form::Absolute
    );
}

#[test]
fn the_target_has_a_limit_and_414_beyond() {
    let limits = Limits {
        request_target: 64,
        ..Limits::DEFAULT
    };
    let short = Options {
        limits,
        ..options()
    };
    let at = format!("GET /{} HTTP/1.1\r\nHost: a\r\n\r\n", "a".repeat(63));
    assert!(matches!(
        transcript(&short, [at.as_bytes()]).first(),
        Some(Item::Head(_))
    ));
    let over = format!("GET /{} HTTP/1.1\r\nHost: a\r\n\r\n", "a".repeat(64));
    assert_eq!(refused_with(&short, &over), Refusal::TargetTooLong);
    assert_eq!(refused_with(&short, &over).status(), 414);
    // A line past every limit is refused before its end arrives.
    let endless = format!("GET /{}", "a".repeat(200));
    assert_eq!(refused_with(&short, &endless), Refusal::RequestLineTooLong);
}

#[test]
fn the_path_rules_hold_in_requests() {
    for (target, path) in [
        ("/a/../b", PathRefusal::DotSegment),
        ("/a/%2e%2E/b", PathRefusal::DotSegment),
        ("/a/..;x/b", PathRefusal::DotSegment),
        ("/a%2Fb", PathRefusal::EncodedSeparator),
        ("/a%5cb", PathRefusal::EncodedSeparator),
        ("/a%00b", PathRefusal::EncodedSeparator),
        ("/a//b", PathRefusal::EmptySegment),
        ("/a\\b", PathRefusal::RawByte),
        ("/a%zz", PathRefusal::BadPercent),
        ("/a%0d%0aX:1", PathRefusal::EncodedControl),
    ] {
        let input = format!("GET {target} HTTP/1.1\r\nHost: a\r\n\r\n");
        assert_eq!(refused(&input), Refusal::Path(path), "{target}");
    }
    assert_eq!(
        refused("GET /?a#b HTTP/1.1\r\nHost: a\r\n\r\n"),
        Refusal::BadQuery
    );
    assert_eq!(
        refused("GET /?a\x7f HTTP/1.1\r\nHost: a\r\n\r\n"),
        Refusal::BadQuery
    );
    let merging = Options {
        slashes: ferrgate_pathrules::Slashes::Merge,
        ..options()
    };
    assert_eq!(
        head_with(&merging, "GET /a//b HTTP/1.1\r\nHost: a\r\n\r\n")
            .path
            .unwrap()
            .encode(),
        "/a/b"
    );
}

#[test]
fn field_lines_are_strict() {
    assert_eq!(
        refused("GET / HTTP/1.1\r\nHost: a\r\n x: y\r\n\r\n"),
        Refusal::ObsFold
    );
    assert_eq!(
        refused("GET / HTTP/1.1\r\nHost: a\r\n\tx: y\r\n\r\n"),
        Refusal::ObsFold
    );
    assert_eq!(
        refused("GET / HTTP/1.1\r\nHost : a\r\n\r\n"),
        Refusal::BadFieldName
    );
    assert_eq!(
        refused("GET / HTTP/1.1\r\nHost\t: a\r\n\r\n"),
        Refusal::BadFieldName
    );
    assert_eq!(
        refused("GET / HTTP/1.1\r\nHost: a\r\n: y\r\n\r\n"),
        Refusal::BadFieldName
    );
    assert_eq!(
        refused("GET / HTTP/1.1\r\nHost: a\r\nno colon\r\n\r\n"),
        Refusal::BadFieldName
    );
    assert_eq!(
        refused("GET / HTTP/1.1\r\nHost: a\r\nx: a\x00b\r\n\r\n"),
        Refusal::BadFieldValue
    );
    assert_eq!(
        refused("GET / HTTP/1.1\r\nHost: a\r\nx: a\x01b\r\n\r\n"),
        Refusal::BadFieldValue
    );
    assert_eq!(
        refused("GET / HTTP/1.1\r\nHost: a\r\nx: a\x7fb\r\n\r\n"),
        Refusal::BadFieldValue
    );
    // obs-text is a value's byte.
    let head = head("GET / HTTP/1.1\r\nHost: a\r\nx: caf\u{e9}\r\n\r\n");
    assert_eq!(head.field("x"), Some("caf\u{e9}".as_bytes()));
    // An empty value is a value.
    assert_eq!(
        head_with(&options(), "GET / HTTP/1.1\r\nHost: a\r\nx:\r\n\r\n").field("x"),
        Some(&b""[..])
    );
}

#[test]
fn alias_names_are_refused_or_dropped() {
    assert_eq!(
        refused("GET / HTTP/1.1\r\nHost: a\r\nX_Auth_User: u\r\n\r\n"),
        Refusal::AliasName
    );
    assert_eq!(
        refused("GET / HTTP/1.1\r\nHost: a\r\nX.Auth: u\r\n\r\n"),
        Refusal::AliasName
    );
    let dropping = Options {
        alias_names: AliasNames::Drop,
        ..options()
    };
    let head = head_with(
        &dropping,
        "GET / HTTP/1.1\r\nHost: a\r\nX_Auth_User: u\r\nX-B: v\r\n\r\n",
    );
    assert_eq!(head.field("x_auth_user"), None);
    assert_eq!(head.field("x-b"), Some(&b"v"[..]));
}

#[test]
fn header_limits_hold_with_431() {
    let limits = Limits {
        header_field: 32,
        header_section: 96,
        header_count: 3,
        ..Limits::DEFAULT
    };
    let small = Options {
        limits,
        ..options()
    };
    let long_field = format!("GET / HTTP/1.1\r\nHost: a\r\nx: {}\r\n\r\n", "v".repeat(30));
    assert_eq!(refused_with(&small, &long_field), Refusal::FieldTooLong);
    let many = "GET / HTTP/1.1\r\nHost: a\r\nb: 1\r\nc: 1\r\nd: 1\r\n\r\n";
    assert_eq!(refused_with(&small, many), Refusal::TooManyFields);
    let three = "GET / HTTP/1.1\r\nHost: a\r\nb: 1\r\nc: 1\r\n\r\n";
    assert!(matches!(
        transcript(&small, [three.as_bytes()]).first(),
        Some(Item::Head(_))
    ));
    let mut big = String::from("GET / HTTP/1.1\r\n");
    for name in [
        "aaaaaaaaaaaaaaaaaaaa",
        "bbbbbbbbbbbbbbbbbbbb",
        "cccccccccccccccccccc",
    ] {
        big.push_str(&format!("{name}: 0123456789\r\n"));
    }
    big.push_str("\r\n");
    assert_eq!(refused_with(&small, &big), Refusal::SectionTooLarge);
    for refusal in [
        Refusal::FieldTooLong,
        Refusal::TooManyFields,
        Refusal::SectionTooLarge,
    ] {
        assert_eq!(refusal.status(), 431);
    }
    // A section that never ends is refused at its limit, not kept.
    let endless = format!("GET / HTTP/1.1\r\n{}", "x: y\r\n".repeat(1000));
    assert!(matches!(
        refused_with(&small, &endless),
        Refusal::TooManyFields | Refusal::SectionTooLarge
    ));
}

#[test]
fn host_is_required_once_and_checked() {
    assert_eq!(refused("GET / HTTP/1.1\r\n\r\n"), Refusal::MissingHost);
    assert_eq!(
        refused("GET / HTTP/1.1\r\nHost: a\r\nHost: a\r\n\r\n"),
        Refusal::DuplicateHost
    );
    for host in [
        "",
        "a b",
        "u@a",
        "a..b",
        "-a",
        "a-",
        "a:",
        "a:x",
        "a:65536",
        "[::1",
        "[zz]",
        "caf\u{e9}",
    ] {
        let input = format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n");
        assert_eq!(refused(&input), Refusal::BadHost, "{host:?}");
    }
    assert_eq!(
        head("GET / HTTP/1.1\r\nHost: [::1]:8080\r\n\r\n")
            .authority
            .to_string(),
        "[::1]:8080"
    );
    assert_eq!(
        head("GET / HTTP/1.1\r\nHost: 192.0.2.1\r\n\r\n")
            .authority
            .host,
        "192.0.2.1"
    );
    assert_eq!(
        head("GET / HTTP/1.1\r\nHost: xn--caf-dma.example\r\n\r\n")
            .authority
            .host,
        "xn--caf-dma.example"
    );
    // HTTP/1.0 without Host: the listener's default host, or a refusal.
    assert_eq!(refused("GET / HTTP/1.0\r\n\r\n"), Refusal::MissingHost);
    let defaulted = Options {
        default_host: Some(Authority {
            host: "site.example".into(),
            port: None,
        }),
        ..options()
    };
    assert_eq!(
        head_with(&defaulted, "GET / HTTP/1.0\r\n\r\n")
            .authority
            .host,
        "site.example"
    );
    // The port, when the listener says which.
    let on_80 = Options {
        host_port: Some(80),
        ..options()
    };
    assert_eq!(
        refused_with(&on_80, "GET / HTTP/1.1\r\nHost: a:81\r\n\r\n"),
        Refusal::HostPort
    );
    assert!(head_with(&on_80, "GET / HTTP/1.1\r\nHost: a:80\r\n\r\n").persist);
}

#[test]
fn smuggling_framings_are_refused() {
    let cases = [
        (
            "Content-Length: 5\r\nTransfer-Encoding: chunked",
            Refusal::ContentLengthWithTransferEncoding,
        ),
        (
            "Transfer-Encoding: chunked\r\nContent-Length: 5",
            Refusal::ContentLengthWithTransferEncoding,
        ),
        (
            "Content-Length: 5\r\nContent-Length: 5",
            Refusal::DuplicateContentLength,
        ),
        ("Content-Length: 5, 5", Refusal::BadContentLength),
        ("Content-Length: +5", Refusal::BadContentLength),
        ("Content-Length: -5", Refusal::BadContentLength),
        ("Content-Length: 0x5", Refusal::BadContentLength),
        (
            "Content-Length: 1234567890123456789",
            Refusal::BadContentLength,
        ),
        ("Content-Length:", Refusal::BadContentLength),
        (
            "Transfer-Encoding: gzip, chunked",
            Refusal::BadTransferEncoding,
        ),
        (
            "Transfer-Encoding: chunked, chunked",
            Refusal::BadTransferEncoding,
        ),
        (
            "Transfer-Encoding: chunked\r\nTransfer-Encoding: chunked",
            Refusal::BadTransferEncoding,
        ),
        ("Transfer-Encoding: Chunked", Refusal::BadTransferEncoding),
        ("Transfer-Encoding: CHUNKED", Refusal::BadTransferEncoding),
        (
            "Transfer-Encoding: chunked;q=1",
            Refusal::BadTransferEncoding,
        ),
        (
            "Transfer-Encoding: \"chunked\"",
            Refusal::BadTransferEncoding,
        ),
        ("Transfer-Encoding: gzip", Refusal::UnknownTransferCoding),
        (
            "Transfer-Encoding: identity",
            Refusal::UnknownTransferCoding,
        ),
    ];
    for (fields, refusal) in cases {
        let input = format!("POST / HTTP/1.1\r\nHost: a\r\n{fields}\r\n\r\n");
        assert_eq!(refused(&input), refusal, "{fields:?}");
    }
    assert_eq!(Refusal::UnknownTransferCoding.status(), 501);
    assert_eq!(
        refused("POST / HTTP/1.0\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n"),
        Refusal::TransferEncodingOnHttp10
    );
    // Surrounding whitespace is the field's, not the value's (RFC 9110 §5.5).
    let head = head("POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding:  chunked \r\n\r\n");
    assert_eq!(head.framing, Framing::Chunked);
    assert_eq!(head.field("transfer-encoding"), None);
}

#[test]
fn bodies_by_length_are_passed_through_and_capped() {
    let items = run(
        "POST /x HTTP/1.1\r\nHost: a\r\nContent-Length: 5\r\n\r\nhelloGET / HTTP/1.1\r\nHost: a\r\n\r\n",
    );
    assert!(matches!(&items[0], Item::Head(head) if head.framing == Framing::Length(5)));
    assert_eq!(items[1], Item::Body(b"hello".to_vec()));
    assert_eq!(items[2], Item::End);
    assert!(matches!(&items[3], Item::Head(head) if head.method == Method::Get));
    assert_eq!(items[4], Item::End);
    assert_eq!(items.len(), 5);
    let over = format!(
        "POST / HTTP/1.1\r\nHost: a\r\nContent-Length: {}\r\n\r\n",
        1_048_577
    );
    assert_eq!(refused(&over), Refusal::BodyTooLarge);
    assert_eq!(Refusal::BodyTooLarge.status(), 413);
    let at = format!(
        "POST / HTTP/1.1\r\nHost: a\r\nContent-Length: {}\r\n\r\n",
        1_048_576
    );
    assert!(matches!(run(&at).first(), Some(Item::Head(_))));
}

#[test]
fn chunked_bodies_decode_strictly() {
    let items = run(
        "POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6;ext=1;q=\"a b\\\"\"\r\n world\r\n0\r\nx-t: 1\r\n\r\n",
    );
    assert_eq!(items[1], Item::Body(b"hello world".to_vec()));
    assert_eq!(items[2], Item::End);
    assert_eq!(items.len(), 3);
    let bad = [
        ("x\r\n", Refusal::BadChunkSize),
        ("\r\n", Refusal::BadChunkSize),
        ("0x5\r\nhello\r\n0\r\n\r\n", Refusal::BadChunkSize),
        ("+5\r\nhello\r\n0\r\n\r\n", Refusal::BadChunkSize),
        ("5 \r\nhello\r\n0\r\n\r\n", Refusal::BadChunkSize),
        (" 5\r\nhello\r\n0\r\n\r\n", Refusal::BadChunkSize),
        (
            "00000000000000005\r\nhello\r\n0\r\n\r\n",
            Refusal::BadChunkSize,
        ),
        ("5\nhello\r\n0\r\n\r\n", Refusal::BareLf),
        ("5\r\nhello\n0\r\n\r\n", Refusal::BareLf),
        ("5\r\nhelloX\r\n0\r\n\r\n", Refusal::BadChunkData),
        ("5\r\nhello\rX0\r\n\r\n", Refusal::BareCr),
        ("5; a=1\r\nhello\r\n0\r\n\r\n", Refusal::BadChunkExtension),
        ("5;a =1\r\nhello\r\n0\r\n\r\n", Refusal::BadChunkExtension),
        ("5;\r\nhello\r\n0\r\n\r\n", Refusal::BadChunkExtension),
        ("5;a=\r\nhello\r\n0\r\n\r\n", Refusal::BadChunkExtension),
        ("5;a=\"b\r\nhello\r\n0\r\n\r\n", Refusal::BadChunkExtension),
        ("0\r\n x: 1\r\n\r\n", Refusal::ObsFold),
        ("0\r\nx : 1\r\n\r\n", Refusal::BadTrailer),
        ("0\r\nx: a\x00\r\n\r\n", Refusal::BadTrailer),
        ("0\r\nx: 1\n\r\n", Refusal::BareLf),
        ("0\r\n\n", Refusal::BareLf),
    ];
    for (body, refusal) in bad {
        let input =
            format!("POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n{body}");
        assert_eq!(refused(&input), refusal, "{body:?}");
    }
    // Sixteen digits are a size; leading zeros are digits.
    let sixteen = "POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n0000000000000003\r\nabc\r\n0\r\n\r\n";
    assert_eq!(run(sixteen)[1], Item::Body(b"abc".to_vec()));
}

#[test]
fn chunked_limits_hold() {
    let limits = Limits {
        body: 8,
        chunk_extension: 8,
        trailer_count: 2,
        trailer_section: 32,
        ..Limits::DEFAULT
    };
    let small = Options {
        limits,
        ..options()
    };
    let start = "POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n";
    let body = |rest: &str| format!("{start}{rest}");
    assert_eq!(
        refused_with(&small, &body("5\r\nhello\r\n4\r\n")),
        Refusal::BodyTooLarge
    );
    assert_eq!(
        refused_with(&small, &body("ffffffffffffffff\r\n")),
        Refusal::BodyTooLarge
    );
    assert!(
        transcript(
            &small,
            [body("5\r\nhello\r\n3\r\nabc\r\n0\r\n\r\n").as_bytes()]
        )
        .contains(&Item::End)
    );
    assert_eq!(
        refused_with(&small, &body("1;abcdefgh\r\n")),
        Refusal::ChunkExtensionTooLong
    );
    assert!(
        transcript(&small, [body("1;abcdefg\r\nx\r\n0\r\n\r\n").as_bytes()]).contains(&Item::End)
    );
    assert_eq!(
        refused_with(&small, &body("0\r\na: 1\r\nb: 1\r\nc: 1\r\n\r\n")),
        Refusal::TrailerTooLarge
    );
    assert_eq!(
        refused_with(
            &small,
            &body(&format!("0\r\na: {}\r\n\r\n", "x".repeat(40)))
        ),
        Refusal::TrailerTooLarge
    );
}

#[test]
fn connection_lists_are_removed_and_protected_names_refused() {
    let head = head(
        "GET / HTTP/1.1\r\nHost: a\r\nConnection: x-secret, Keep-Alive\r\nX-Secret: s\r\nKeep-Alive: 5\r\nUpgrade: h2c\r\nHTTP2-Settings: AAA\r\nTE: trailers\r\nProxy-Connection: x\r\nX-Kept: k\r\n\r\n",
    );
    assert_eq!(head.fields.len(), 1, "{:?}", head.fields);
    assert_eq!(head.field("x-kept"), Some(&b"k"[..]));
    assert!(head.te_trailers);
    for name in [
        "x-forwarded-for",
        "X-Forwarded-Host",
        "forwarded",
        "host",
        "content-length",
        "transfer-encoding",
        "x-real-ip",
    ] {
        let input = format!("GET / HTTP/1.1\r\nHost: a\r\nConnection: {name}\r\n\r\n");
        assert_eq!(refused(&input), Refusal::ConnectionListsProtected, "{name}");
    }
    assert_eq!(
        refused("GET / HTTP/1.1\r\nHost: a\r\nConnection: a b\r\n\r\n"),
        Refusal::BadConnection
    );
}

#[test]
fn persistence_follows_the_version_and_connection() {
    assert!(head(GET).persist);
    assert!(!head("GET / HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n").persist);
    assert!(!head("GET / HTTP/1.0\r\nHost: a\r\n\r\n").persist);
    assert!(head("GET / HTTP/1.0\r\nHost: a\r\nConnection: keep-alive\r\n\r\n").persist);
    assert!(!head("GET / HTTP/1.0\r\nHost: a\r\nConnection: keep-alive, close\r\n\r\n").persist);
}

#[test]
fn expect_takes_100_continue_only() {
    assert!(
        head("PUT / HTTP/1.1\r\nHost: a\r\nExpect: 100-Continue\r\nContent-Length: 1\r\n\r\n")
            .expect_continue
    );
    assert_eq!(
        refused("PUT / HTTP/1.1\r\nHost: a\r\nExpect: x\r\n\r\n"),
        Refusal::ExpectationFailed
    );
    assert_eq!(Refusal::ExpectationFailed.status(), 417);
    assert!(!head("PUT / HTTP/1.0\r\nHost: a\r\nExpect: x\r\n\r\n").expect_continue);
}

#[test]
fn nothing_is_read_after_a_refusal() {
    let mut parser = RequestParser::new(options());
    let input = b"GET /a/../b HTTP/1.1\r\nHost: a\r\n\r\nGET / HTTP/1.1\r\nHost: a\r\n\r\n";
    let (taken, event) = parser.advance(input);
    assert!(matches!(event, Event::Refused(Refusal::Path(_))));
    let rest = &input[taken..];
    assert_eq!(
        parser.advance(rest),
        (0, Event::Refused(Refusal::Path(PathRefusal::DotSegment)))
    );
    assert_eq!(
        parser.advance(b"more"),
        (0, Event::Refused(Refusal::Path(PathRefusal::DotSegment)))
    );
}

#[test]
fn a_head_is_never_kept_past_its_limits() {
    let mut parser = RequestParser::new(options());
    let line = format!("GET /{}", "a".repeat(100_000));
    let (taken, event) = parser.advance(line.as_bytes());
    assert_eq!(event, Event::Refused(Refusal::RequestLineTooLong));
    assert!(taken <= Limits::DEFAULT.method + Limits::DEFAULT.request_target + 11);
}

#[test]
fn every_rejection_has_a_status_and_a_code() {
    for refusal in [
        Refusal::BareLf,
        Refusal::RequestLineTooLong,
        Refusal::Path(PathRefusal::DotSegment),
        Refusal::Exhausted,
    ] {
        assert!(!refusal.code().is_empty());
        assert!((400..600).contains(&refusal.status()));
    }
    assert_eq!(
        Refusal::Path(PathRefusal::DotSegment).code(),
        "path-dot-segment"
    );
    assert_eq!(Refusal::Exhausted.status(), 503);
}

#[test]
fn limits_are_held_to_their_ceilings() {
    assert!(Limits::DEFAULT.within_ceilings());
    assert!(Limits::CEILING.within_ceilings());
    let over = Limits {
        header_section: Limits::CEILING.header_section + 1,
        ..Limits::DEFAULT
    };
    assert!(!over.within_ceilings());
}

/// The corpus the properties run over: accepted requests, pipelines,
/// bodies of both framings, and refusals of every kind.
fn corpus() -> Vec<Vec<u8>> {
    let texts = [
        GET,
        "GET /a/b?c=d HTTP/1.1\r\nHost: a\r\nX: 1\r\n\r\nGET /e HTTP/1.1\r\nHost: a\r\n\r\n",
        "POST /x HTTP/1.1\r\nHost: a\r\nContent-Length: 11\r\n\r\nhello worldGET / HTTP/1.1\r\nHost: a\r\n\r\n",
        "POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n5;e=\"q\\\"\"\r\nhello\r\nA\r\n0123456789\r\n0\r\nt: 1\r\n\r\nGET / HTTP/1.1\r\nHost: a\r\n\r\n",
        "OPTIONS * HTTP/1.1\r\nHost: a\r\n\r\n",
        "GET http://a/x HTTP/1.1\r\nHost: a\r\nConnection: close, x-y\r\nX-Y: 1\r\n\r\n",
        "GET / HTTP/1.0\r\nHost: a\r\nConnection: keep-alive\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: a\r\n\r\nGET /../x HTTP/1.1\r\nHost: a\r\n\r\n",
        "GET / HTTP/1.1\nHost: a\r\n\r\n",
        "GET / HTTP/1.1\r\nHost: a\rX\r\n\r\n",
        "POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 3\r\nTransfer-Encoding: chunked\r\n\r\nabc",
        "POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhel",
        "POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhelloX",
        "POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\n\r",
        "GET / HTTP/1.1\r\nHost: a\r\n x\r\n\r\n",
        "\r\n",
        "",
        "G",
    ];
    texts.iter().map(|text| text.as_bytes().to_vec()).collect()
}

/// A small xorshift, so the cuts are the same on every run.
struct Cuts(u64);

impl Cuts {
    fn next(&mut self, below: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % u64::try_from(below.max(1)).unwrap()).unwrap()
    }
}

#[test]
fn any_cutting_gives_the_same_transcript() {
    let options = options();
    let mut cuts = Cuts(0x9E37_79B9_7F4A_7C15);
    for input in corpus() {
        // Every single cut.
        for point in 0..=input.len() {
            assert!(
                chunking_holds(&options, &input, &[point]),
                "{:?} at {point}",
                String::from_utf8_lossy(&input)
            );
        }
        // Random sets of cuts.
        for _ in 0..64 {
            let count = cuts.next(8);
            let points: Vec<usize> = (0..count).map(|_| cuts.next(input.len() + 1)).collect();
            assert!(
                chunking_holds(&options, &input, &points),
                "{:?} at {points:?}",
                String::from_utf8_lossy(&input)
            );
        }
    }
}

#[test]
fn cut_covers_the_input_exactly() {
    let input = b"abcdef";
    let three: [&[u8]; 3] = [b"a", b"bc", b"def"];
    assert_eq!(cut(input, &[3, 1, 3, 0, 6, 9]), three);
    let whole: [&[u8]; 1] = [b"abcdef"];
    assert_eq!(cut(input, &[]), whole);
    let empty: [&[u8]; 1] = [b""];
    assert_eq!(cut(b"", &[0]), empty);
}

#[test]
fn accepted_heads_read_back_the_same_from_their_upstream_form() {
    for input in corpus() {
        assert!(
            upstream_round_trip(&options(), &input),
            "{:?}",
            String::from_utf8_lossy(&input)
        );
    }
    let dropping = Options {
        alias_names: AliasNames::Drop,
        ..options()
    };
    assert!(upstream_round_trip(&dropping, b"GET /a%20b/caf%C3%A9?q=%41 HTTP/1.1\r\nHost: A.example:8080\r\nX_Y: 1\r\nZ: caf\xe9\r\n\r\n"));
}

#[test]
fn the_upstream_form_is_ferrgates_own() {
    let head = head(
        "GET /a/%62%20?q=1 HTTP/1.1\r\nHost: a\r\nConnection: x\r\nX: drop\r\nY: keep\r\n\r\n",
    );
    let extra = [crate::head::Field {
        name: "x-forwarded-for".into(),
        value: b"192.0.2.1".to_vec(),
    }];
    let mut out = Vec::new();
    crate::upstream::write_head(&head, "backend", &extra, Framing::Length(3), &mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "GET /a/b%20?q=1 HTTP/1.1\r\nhost: backend\r\ny: keep\r\nx-forwarded-for: 192.0.2.1\r\ncontent-length: 3\r\n\r\n"
    );
    let bad = [crate::head::Field {
        name: "x".into(),
        value: b"a\r\nb".to_vec(),
    }];
    assert_eq!(
        crate::upstream::write_head(&head, "backend", &bad, Framing::None, &mut Vec::new()),
        Err(Refusal::BadFieldValue)
    );
    assert_eq!(
        crate::upstream::write_head(&head, "a\r\nb", &[], Framing::None, &mut Vec::new()),
        Err(Refusal::BadHost)
    );
}

#[test]
fn dates_are_imf_fixdates() {
    for (seconds, text) in [
        (0, "Thu, 01 Jan 1970 00:00:00 GMT"),
        (784_111_777, "Sun, 06 Nov 1994 08:49:37 GMT"),
        (951_782_400, "Tue, 29 Feb 2000 00:00:00 GMT"),
        (1_765_411_200, "Thu, 11 Dec 2025 00:00:00 GMT"),
        (253_402_300_799, "Fri, 31 Dec 9999 23:59:59 GMT"),
        (u64::MAX, "Fri, 31 Dec 9999 23:59:59 GMT"),
    ] {
        assert_eq!(HttpDate::from_unix(seconds).to_string(), text, "{seconds}");
    }
}

fn date() -> HttpDate {
    HttpDate::from_unix(784_111_777)
}

#[test]
fn a_response_without_a_clock_carries_no_date() {
    let mut out = Vec::new();
    Response::new(204)
        .write(
            &HttpDate::NO_CLOCK,
            Body::None,
            Persist::KeepAlive,
            &mut out,
        )
        .unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(!text.to_ascii_lowercase().contains("date:"), "{text}");
    assert!(!HttpDate::NO_CLOCK.known() && HttpDate::from_unix(0).known());
}

fn written(response: &Response, body: Body, persist: Persist) -> String {
    let mut out = Vec::new();
    response.write(&date(), body, persist, &mut out).unwrap();
    String::from_utf8(out).unwrap()
}

#[test]
fn tls_responses_get_the_secure_headers() {
    let mut response = Response::new(200);
    response.add("Content-Type", b"text/html").unwrap();
    response.add("Server", b"upstream/1.0").unwrap();
    response
        .secure(
            &Policy::DEFAULT,
            Context {
                tls: true,
                origin: Origin::Static,
                html: true,
            },
        )
        .unwrap();
    let text = written(&response, Body::Length(5), Persist::KeepAlive);
    assert_eq!(
        text,
        "HTTP/1.1 200 OK\r\n\
         date: Sun, 06 Nov 1994 08:49:37 GMT\r\n\
         content-type: text/html\r\n\
         x-content-type-options: nosniff\r\n\
         strict-transport-security: max-age=31536000; includeSubDomains\r\n\
         x-frame-options: DENY\r\n\
         referrer-policy: strict-origin-when-cross-origin\r\n\
         content-security-policy: default-src 'self'; frame-ancestors 'none'; base-uri 'none'; object-src 'none'\r\n\
         permissions-policy: camera=(), microphone=(), geolocation=()\r\n\
         cross-origin-opener-policy: same-origin\r\n\
         cross-origin-resource-policy: same-site\r\n\
         content-length: 5\r\n\
         \r\n"
    );
    assert!(!text.contains("server:"));
}

#[test]
fn cleartext_and_proxied_responses_get_what_is_theirs() {
    let mut clear = Response::new(301);
    clear
        .secure(
            &Policy::DEFAULT,
            Context {
                tls: false,
                origin: Origin::Own,
                html: false,
            },
        )
        .unwrap();
    let text = written(&clear, Body::Length(0), Persist::Close);
    assert!(text.contains("x-content-type-options: nosniff\r\n"));
    assert!(!text.contains("strict-transport-security"));
    assert!(text.ends_with("content-length: 0\r\nconnection: close\r\n\r\n"));
    // A proxied response keeps the upstream's own CSP and frame policy and
    // gets no static-route headers; an HTML page of its own gets no CSP of
    // ferrgate's.
    let mut proxied = Response::new(200);
    proxied.add("X-Frame-Options", b"SAMEORIGIN").unwrap();
    proxied.add("X-Powered-By", b"php").unwrap();
    proxied
        .secure(
            &Policy::DEFAULT,
            Context {
                tls: true,
                origin: Origin::Proxied,
                html: true,
            },
        )
        .unwrap();
    let text = written(&proxied, Body::Chunked, Persist::KeepAlive10);
    assert!(text.contains("x-frame-options: SAMEORIGIN\r\n"));
    assert_eq!(text.matches("x-frame-options").count(), 1);
    assert!(!text.contains("content-security-policy"));
    assert!(!text.contains("permissions-policy"));
    assert!(!text.contains("x-powered-by"));
    assert!(text.contains("transfer-encoding: chunked\r\nconnection: keep-alive\r\n\r\n"));
}

#[test]
fn nothing_added_to_a_response_can_split_its_head() {
    let mut response = Response::new(200);
    assert_eq!(response.add("x", b"a\r\nb: c"), Err(Refusal::BadFieldValue));
    assert_eq!(response.add("x\r\nb", b"c"), Err(Refusal::BadFieldName));
    assert_eq!(response.add("", b"c"), Err(Refusal::BadFieldName));
    assert!(response.fields.is_empty());
}

#[test]
fn error_responses_are_ferrgates_own_minimal_pages() {
    let mut out = Vec::new();
    response::error_response(
        404,
        true,
        &Policy::DEFAULT,
        &date(),
        Persist::Close,
        false,
        &mut out,
    )
    .unwrap();
    let text = String::from_utf8(out).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 404 Not Found\r\n"));
    assert!(head.contains("content-security-policy: "));
    assert!(head.contains("strict-transport-security: "));
    assert!(head.contains("connection: close"));
    assert!(head.contains(&format!("content-length: {}", body.len())));
    assert!(body.contains("<title>404 Not Found</title>"));
    let mut only_head = Vec::new();
    response::error_response(
        400,
        false,
        &Policy::DEFAULT,
        &date(),
        Persist::Close,
        true,
        &mut only_head,
    )
    .unwrap();
    assert!(String::from_utf8(only_head).unwrap().ends_with("\r\n\r\n"));
    assert_eq!(response::reason(431), "Request Header Fields Too Large");
    // RFC 9110 §15's phrases, every status it defines.
    for status in [
        100, 101, 200, 201, 202, 203, 204, 205, 206, 300, 301, 302, 303, 304, 305, 307, 308, 400,
        401, 402, 403, 404, 405, 406, 407, 408, 409, 410, 411, 412, 413, 414, 415, 416, 417, 421,
        422, 426, 500, 501, 502, 503, 504, 505,
    ] {
        assert_ne!(response::reason(status), "Unknown", "{status}");
    }
    assert_eq!(response::reason(201), "Created");
}
