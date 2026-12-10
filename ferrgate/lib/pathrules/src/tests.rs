use super::*;

fn parse(raw: &str) -> Result<CanonicalPath, Refusal> {
    CanonicalPath::parse(raw.as_bytes(), &Options::default())
}

fn merged(raw: &str) -> Result<CanonicalPath, Refusal> {
    let options = Options {
        slashes: Slashes::Merge,
        ..Options::default()
    };
    CanonicalPath::parse(raw.as_bytes(), &options)
}

fn segments(raw: &str) -> Vec<String> {
    parse(raw).expect("a canonical path").segments().to_vec()
}

#[test]
fn plain_paths_decode_into_segments() {
    assert_eq!(segments("/"), Vec::<String>::new());
    assert_eq!(segments("/a"), ["a"]);
    assert_eq!(segments("/a/b/c.html"), ["a", "b", "c.html"]);
    assert_eq!(segments("/a/b/"), ["a", "b"]);
    assert!(parse("/a/b/").unwrap().ends_with_slash());
    assert!(!parse("/a/b").unwrap().ends_with_slash());
    assert!(parse("/").unwrap().is_root());
    assert_eq!(parse("/").unwrap(), CanonicalPath::root());
}

#[test]
fn unreserved_bytes_encoded_are_decoded_once() {
    assert_eq!(segments("/%41%62c"), ["Abc"]);
    assert_eq!(segments("/%7e%2D"), ["~-"]);
    assert_eq!(segments("/caf%C3%A9"), ["café"]);
    // Decoded once: `%2541` would be `%41` after one decoding, and a second
    // reader's `A`; `%25` itself is refused.
    assert_eq!(parse("/%2541"), Err(Refusal::EncodedSeparator));
}

#[test]
fn a_path_must_be_absolute() {
    assert_eq!(parse(""), Err(Refusal::NotAbsolute));
    assert_eq!(parse("a/b"), Err(Refusal::NotAbsolute));
    assert_eq!(parse("*"), Err(Refusal::NotAbsolute));
}

#[test]
fn bad_percent_encodings_are_refused() {
    for raw in ["/%", "/%4", "/%zz", "/a%2", "/%g0", "/%%41"] {
        assert_eq!(parse(raw), Err(Refusal::BadPercent), "{raw}");
    }
}

#[test]
fn encoded_separators_are_refused() {
    for raw in [
        "/a%2Fb", "/a%2fb", "/a%5Cb", "/a%00b", "/a%3Bb", "/a%25b", "/a%3Fb", "/a%23b",
    ] {
        assert_eq!(parse(raw), Err(Refusal::EncodedSeparator), "{raw}");
    }
}

#[test]
fn encoded_control_bytes_are_refused() {
    for raw in ["/a%0Db", "/a%0ab", "/%09", "/%7F", "/%1b"] {
        assert_eq!(parse(raw), Err(Refusal::EncodedControl), "{raw}");
    }
}

#[test]
fn raw_bytes_outside_pchar_are_refused() {
    for raw in [
        "/a\\b",
        "/a b",
        "/a\tb",
        "/a\u{7f}b",
        "/a\"b",
        "/a<b",
        "/a>b",
        "/a^b",
        "/a`b",
        "/a{b",
        "/a|b",
        "/a}b",
        "/a#b",
        "/a?b",
        "/caf\u{e9}",
    ] {
        assert_eq!(parse(raw), Err(Refusal::RawByte), "{raw:?}");
    }
    assert_eq!(
        CanonicalPath::parse(b"/a\x00b", &Options::default()),
        Err(Refusal::RawByte)
    );
}

#[test]
fn sub_delims_colon_and_at_stand_raw() {
    assert_eq!(segments("/a!$&'()*+,;=:@b"), ["a!$&'()*+,;=:@b"]);
}

#[test]
fn dot_segments_are_refused_raw_encoded_or_before_a_semicolon() {
    for raw in [
        "/.", "/..", "/a/./b", "/a/../b", "/a/..", "/%2e", "/%2E%2e", "/.%2e/x", "/..;x/b", "/.;x",
        "/a/..;/b",
    ] {
        assert_eq!(parse(raw), Err(Refusal::DotSegment), "{raw}");
    }
    // A name that only begins with dots is a name.
    assert_eq!(segments("/...x/.a/..b"), ["...x", ".a", "..b"]);
    assert_eq!(segments("/a;..;b"), ["a;..;b"]);
}

#[test]
fn empty_segments_are_refused_or_merged() {
    for raw in ["//", "//a", "/a//b", "/a///"] {
        assert_eq!(parse(raw), Err(Refusal::EmptySegment), "{raw}");
    }
    assert_eq!(merged("/a//b").unwrap().segments(), ["a", "b"]);
    assert_eq!(merged("//").unwrap(), CanonicalPath::root());
    assert!(merged("/a//").unwrap().ends_with_slash());
}

#[test]
fn limits_hold() {
    let options = Options {
        limits: Limits {
            segments: 3,
            segment_bytes: 4,
        },
        slashes: Slashes::Refuse,
    };
    let path = |raw: &str| CanonicalPath::parse(raw.as_bytes(), &options);
    assert!(path("/a/b/c").is_ok());
    assert!(path("/a/b/c/").is_ok());
    assert_eq!(path("/a/b/c/d"), Err(Refusal::TooManySegments));
    assert!(path("/abcd").is_ok());
    assert_eq!(path("/abcde"), Err(Refusal::SegmentTooLong));
    assert!(path("/%41%42%43%44").is_ok());
    assert_eq!(path("/%41%42%43%44%45"), Err(Refusal::SegmentTooLong));
    assert_eq!(path("/aaaaaaaaaaaaa"), Err(Refusal::SegmentTooLong));
}

#[test]
fn segments_must_decode_to_utf8() {
    assert_eq!(parse("/%FF"), Err(Refusal::NotUtf8));
    assert_eq!(parse("/%C3"), Err(Refusal::NotUtf8));
}

#[test]
fn encoding_is_one_way_and_reads_back_the_same() {
    for raw in [
        "/",
        "/a",
        "/a/b/",
        "/caf%C3%A9/x",
        "/a%20b",
        "/%41",
        "/a!$&'()*+,;=:@b",
        "/~user/-_./x",
    ] {
        let path = parse(raw).unwrap();
        let encoded = path.encode();
        assert_eq!(parse(&encoded).as_ref(), Ok(&path), "{raw} as {encoded}");
        assert_eq!(parse(&encoded).unwrap().encode(), encoded);
    }
    assert_eq!(parse("/%41%62").unwrap().encode(), "/Ab");
    assert_eq!(parse("/a%20b").unwrap().encode(), "/a%20b");
    assert_eq!(parse("/caf%c3%a9").unwrap().encode(), "/caf%C3%A9");
}

#[test]
fn prefixes_are_stripped_by_segment() {
    let path = parse("/api/v1/x").unwrap();
    assert_eq!(path.strip_prefix(&["api"]).unwrap().segments(), ["v1", "x"]);
    assert_eq!(path.strip_prefix(&["api", "v1"]).unwrap().encode(), "/x");
    assert_eq!(
        path.strip_prefix(&["api", "v1", "x"]).unwrap(),
        CanonicalPath::root()
    );
    assert!(path.strip_prefix(&["ap"]).is_none());
    assert!(path.strip_prefix(&["api", "v1", "x", "y"]).is_none());
    assert!(parse("/apix").unwrap().strip_prefix(&["api"]).is_none());
    assert_eq!(path.strip_prefix::<&str>(&[]).unwrap(), path);
    assert!(
        parse("/api/v1/")
            .unwrap()
            .strip_prefix(&["api"])
            .unwrap()
            .ends_with_slash()
    );
}

#[test]
fn hidden_names_are_found_except_well_known() {
    assert!(parse("/.git/config").unwrap().has_hidden(true));
    assert!(parse("/a/.env").unwrap().has_hidden(true));
    assert!(
        !parse("/.well-known/acme-challenge/x")
            .unwrap()
            .has_hidden(true)
    );
    assert!(
        parse("/.well-known/acme-challenge/x")
            .unwrap()
            .has_hidden(false)
    );
    assert!(parse("/.well-known/.x").unwrap().has_hidden(true));
    assert!(parse("/a/.well-known").unwrap().has_hidden(true));
    assert!(!parse("/a/b.c").unwrap().has_hidden(true));
}

#[test]
fn segments_are_checked_again_on_their_own() {
    let limits = Limits::DEFAULT;
    assert_eq!(check_segment("index.html", &limits), Ok(()));
    assert_eq!(check_segment("a;b", &limits), Ok(()));
    assert_eq!(check_segment("", &limits), Err(Refusal::EmptySegment));
    assert_eq!(check_segment(".", &limits), Err(Refusal::DotSegment));
    assert_eq!(check_segment("..", &limits), Err(Refusal::DotSegment));
    assert_eq!(check_segment("..;x", &limits), Err(Refusal::DotSegment));
    assert_eq!(
        check_segment("a/b", &limits),
        Err(Refusal::EncodedSeparator)
    );
    assert_eq!(
        check_segment("a\\b", &limits),
        Err(Refusal::EncodedSeparator)
    );
    assert_eq!(
        check_segment("a\0b", &limits),
        Err(Refusal::EncodedSeparator)
    );
    assert_eq!(check_segment("a\nb", &limits), Err(Refusal::EncodedControl));
    assert_eq!(
        check_segment(&"x".repeat(256), &limits),
        Err(Refusal::SegmentTooLong)
    );
}

#[test]
fn every_segment_parse_returns_passes_the_segment_check() {
    for raw in ["/a/b%20c/d;e/%C3%A9", "/x/.y/...", "/~/@/:"] {
        for segment in parse(raw).unwrap().segments() {
            assert_eq!(
                check_segment(segment, &Limits::DEFAULT),
                Ok(()),
                "{segment}"
            );
        }
    }
}

#[test]
fn query_bytes_are_visible_ascii_without_a_fragment() {
    assert!(b"a=1&b=%20;c=/?".iter().all(|&byte| is_query_byte(byte)));
    for byte in [b' ', b'\t', b'\r', b'\n', 0, 0x7F, 0x80, 0xFF, b'#'] {
        assert!(!is_query_byte(byte), "{byte:#x}");
    }
}
