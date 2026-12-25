#![allow(
    clippy::arithmetic_side_effects,
    reason = "test fixtures: small known numbers"
)]

use ferrgate_bundle::{Source, build};

use super::*;

fn bundle_bytes() -> Vec<u8> {
    let files = [
        ("index.html", "text/html; charset=utf-8", "<h1>home</h1>"),
        ("docs/index.html", "text/html; charset=utf-8", "<p>docs</p>"),
        ("docs/guide.txt", "text/plain; charset=utf-8", "guide"),
        (".env", "text/plain", "SECRET=1"),
        (".well-known/security.txt", "text/plain", "Contact: x"),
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

fn segments(path: &str) -> Vec<String> {
    path.split('/')
        .filter(|segment| !segment.is_empty())
        .map(String::from)
        .collect()
}

fn fetch_with<'a>(
    bytes: &'a [u8],
    path: &str,
    directory: bool,
    if_none_match: Option<&[u8]>,
) -> Answer<'a> {
    let bundle = Bundle::open(bytes, &ferrix_sha256::digest(bytes)).unwrap();
    let segments = segments(path);
    answer(
        &bundle,
        &Fetch {
            segments: &segments,
            directory,
            hidden: false,
            if_none_match,
            accepts: Accepts::default(),
        },
    )
}

fn body<'a>(answer: Answer<'a>) -> &'a [u8] {
    match answer {
        Answer::Found { file, .. } => file.contents,
        other => panic!("not found: {other:?}"),
    }
}

#[test]
fn files_and_directory_indexes_are_found() {
    let bytes = bundle_bytes();
    assert_eq!(
        body(fetch_with(&bytes, "docs/guide.txt", false, None)),
        b"guide"
    );
    assert_eq!(body(fetch_with(&bytes, "", true, None)), b"<h1>home</h1>");
    assert_eq!(body(fetch_with(&bytes, "docs", true, None)), b"<p>docs</p>");
    assert_eq!(
        body(fetch_with(&bytes, "docs/index.html", false, None)),
        b"<p>docs</p>"
    );
    assert_eq!(fetch_with(&bytes, "docs", false, None), Answer::NotFound);
    assert_eq!(fetch_with(&bytes, "missing", false, None), Answer::NotFound);
    let Answer::Found { file, etag, .. } = fetch_with(&bytes, "index.html", false, None) else {
        panic!("index.html");
    };
    assert_eq!(file.content_type, "text/html; charset=utf-8");
    assert_eq!(etag[0], b'"');
    assert_eq!(etag[33], b'"');
    assert!(etag[1..33].iter().all(u8::is_ascii_hexdigit));
}

#[test]
fn hidden_names_are_not_found_but_well_known() {
    let bytes = bundle_bytes();
    assert_eq!(fetch_with(&bytes, ".env", false, None), Answer::NotFound);
    assert_eq!(
        body(fetch_with(&bytes, ".well-known/security.txt", false, None)),
        b"Contact: x"
    );
    let bundle = Bundle::open(&bytes, &ferrix_sha256::digest(&bytes)).unwrap();
    let path = segments(".env");
    let allowed = Fetch {
        segments: &path,
        directory: false,
        hidden: true,
        if_none_match: None,
        accepts: Accepts::default(),
    };
    assert_eq!(body(answer(&bundle, &allowed)), b"SECRET=1");
}

#[test]
fn segments_are_checked_again_whatever_fg_http_says() {
    let bytes = bundle_bytes();
    let bundle = Bundle::open(&bytes, &ferrix_sha256::digest(&bytes)).unwrap();
    for bad in [
        vec!["..".to_owned()],
        vec!["docs".into(), "".into()],
        vec!["a/b".into()],
    ] {
        let fetch = Fetch {
            segments: &bad,
            directory: false,
            hidden: true,
            if_none_match: None,
            accepts: Accepts::default(),
        };
        assert_eq!(answer(&bundle, &fetch), Answer::NotFound, "{bad:?}");
    }
}

#[test]
fn if_none_match_with_the_etag_is_not_modified() {
    let bytes = bundle_bytes();
    let Answer::Found { etag, .. } = fetch_with(&bytes, "index.html", false, None) else {
        panic!("index.html");
    };
    let not_modified = Answer::NotModified { etag };
    assert_eq!(
        fetch_with(&bytes, "index.html", false, Some(etag.as_slice())),
        not_modified
    );
    assert_eq!(
        fetch_with(&bytes, "index.html", false, Some(b"*".as_slice())),
        not_modified
    );
    let listed = [b"\"x\", W/".as_slice(), etag.as_slice()].concat();
    assert_eq!(
        fetch_with(&bytes, "index.html", false, Some(listed.as_slice())),
        not_modified
    );
    assert!(matches!(
        fetch_with(&bytes, "index.html", false, Some(b"\"other\"".as_slice())),
        Answer::Found { .. }
    ));
}

#[test]
fn etags_are_quoted_lower_hex() {
    let etag = quoted_etag(&[0x01, 0xAB, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xFF]);
    assert_eq!(&etag[..5], b"\"01ab");
    assert_eq!(&etag[31..], b"ff\"");
}

#[test]
fn a_client_gets_the_best_encoding_it_takes_and_the_plain_type() {
    let sources: Vec<Source> = [
        ("app.js", "text/javascript", "plain"),
        ("app.js.br", "application/octet-stream", "br"),
        ("app.js.gz", "application/octet-stream", "gz"),
        ("docs/index.html", "text/html; charset=utf-8", "docs"),
        ("docs/index.html.gz", "application/octet-stream", "gz docs"),
    ]
    .iter()
    .map(|(path, content_type, contents)| Source {
        path: (*path).into(),
        content_type: (*content_type).into(),
        contents: contents.as_bytes().to_vec(),
    })
    .collect();
    let bytes = build(&sources).unwrap();
    let bundle = Bundle::open(&bytes, &ferrix_sha256::digest(&bytes)).unwrap();
    let of = |path: &str, directory, accept: &[u8]| {
        let segments = segments(path);
        let found = answer(
            &bundle,
            &Fetch {
                segments: &segments,
                directory,
                hidden: false,
                if_none_match: None,
                accepts: Accepts::read(accept),
            },
        );
        let Answer::Found {
            file,
            content_type,
            encoding,
            ..
        } = found
        else {
            panic!("{path}");
        };
        (file.contents, content_type.to_owned(), encoding)
    };
    let script = of("app.js", false, b"").1;
    assert!(script.contains("javascript"));
    for (accept, contents, encoding) in [
        (
            &b"gzip, deflate, br, zstd"[..],
            &b"br"[..],
            Encoding::Brotli,
        ),
        (b"gzip", b"gz", Encoding::Gzip),
        (b"br;q=0, GZIP;q=0.5", b"gz", Encoding::Gzip),
        (b"br; q=0.0,gzip;q=0", b"plain", Encoding::Plain),
        (b"*", b"plain", Encoding::Plain),
        (b"brr,,;", b"plain", Encoding::Plain),
    ] {
        assert_eq!(
            of("app.js", false, accept),
            (contents, script.clone(), encoding)
        );
    }
    let (contents, content_type, encoding) = of("docs", true, b"gzip, br");
    assert_eq!((contents, encoding), (&b"gz docs"[..], Encoding::Gzip));
    assert_eq!(content_type, "text/html; charset=utf-8");
}

mod wire {
    use crate::wire::{CHUNK, Reading, Refused, answer, fetch, read_fetch};
    use crate::{Accepts, Encoding, Fetched, Files};
    use ferrgate_bundle::Bundle;

    #[test]
    fn a_fetch_reads_back_as_written() {
        let segments = vec!["docs".to_owned(), "a b.txt".to_owned()];
        let gzip = Accepts {
            brotli: false,
            gzip: true,
        };
        let bytes = fetch(&segments, true, false, Some(b"\"x\""), gzip).unwrap();
        let request = read_fetch(&bytes).unwrap();
        assert_eq!(request.segments, segments);
        assert!(request.directory && !request.hidden);
        assert_eq!(request.accepts, gzip);
        assert_eq!(request.if_none_match.as_deref(), Some(&b"\"x\""[..]));
        let none = read_fetch(&fetch(&[], false, true, None, Accepts::default()).unwrap()).unwrap();
        assert!(none.segments.is_empty() && none.hidden && none.if_none_match.is_none());
        for cut in 0..bytes.len() {
            assert_eq!(read_fetch(&bytes[..cut]), Err(Refused), "{cut}");
        }
        let mut long = bytes.clone();
        long.push(0);
        assert_eq!(read_fetch(&long), Err(Refused));
        let many: Vec<String> = (0..65).map(|_| "a".to_owned()).collect();
        assert_eq!(
            fetch(&many, false, false, None, Accepts::default()),
            Err(Refused)
        );
    }

    #[test]
    fn an_answer_crosses_in_a_head_and_chunks() {
        let contents: Vec<u8> = (0..(CHUNK * 2 + 7)).map(|at| (at % 251) as u8).collect();
        let found = Fetched::Found {
            content_type: "text/plain".to_owned(),
            etag: [b'"'; 34],
            encoding: Encoding::Brotli,
            contents: contents.clone(),
        };
        let messages = answer(&found);
        assert_eq!(messages.len(), 4);
        let mut reading = Reading::head(&messages[0]).unwrap();
        assert!(!reading.whole());
        for message in &messages[1..] {
            reading.chunk(message).unwrap();
        }
        assert!(reading.whole());
        assert_eq!(reading.done(), found);
        let missing = answer(&Fetched::NotFound);
        assert_eq!(
            Reading::head(&missing[0]).unwrap().done(),
            Fetched::NotFound
        );
    }

    #[test]
    fn a_hostile_answer_is_refused() {
        let messages = answer(&Fetched::Found {
            content_type: "text/plain".to_owned(),
            etag: [b'"'; 34],
            encoding: Encoding::Brotli,
            contents: b"abc".to_vec(),
        });
        let mut reading = Reading::head(&messages[0]).unwrap();
        assert_eq!(reading.chunk(b"\x42abcd"), Err(Refused), "past the length");
        assert_eq!(reading.chunk(b"\x41abc"), Err(Refused), "not a chunk");
        let mut big = messages[0].clone();
        big[37..41].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(Reading::head(&big), Err(Refused));
        let mut kind = messages[0].clone();
        kind[1] = 7;
        assert_eq!(Reading::head(&kind), Err(Refused));
        let half = Reading::head(&messages[0]).unwrap();
        assert_eq!(half.done(), Fetched::Unavailable);
    }

    #[test]
    fn the_bundle_is_a_files_source() {
        let bytes = super::bundle_bytes();
        let bundle = Bundle::open(&bytes, &ferrix_sha256::digest(&bytes)).unwrap();
        let segments = vec!["index.html".to_owned()];
        let fetched = bundle.fetch(&crate::Fetch {
            segments: &segments,
            directory: false,
            hidden: false,
            if_none_match: None,
            accepts: Accepts::default(),
        });
        assert!(
            matches!(fetched, Fetched::Found { ref contents, .. } if contents == b"<h1>home</h1>")
        );
    }
}

/// The test site's bundle as the build made it, and its digest.
const BUILT: &[u8; 32] = include_bytes!(concat!(env!("OUT_DIR"), "/site.sha256"));

#[test]
fn the_test_configurations_name_the_test_sites_bundle() {
    for text in [
        include_str!("../../../tests/serve.fgconf.toml"),
        include_str!("../../../tests/https.fgconf.toml"),
        include_str!("../../../tests/proxy.fgconf.toml"),
    ] {
        let plan = ferrgate_unit::config::read_plan(text.as_bytes()).unwrap();
        let (digest, _) = ferrgate_unit::config::static_files(&plan).unwrap();
        assert_eq!(
            &digest, BUILT,
            "a test configuration's digest is not the built bundle's"
        );
    }
}

#[test]
fn the_packaged_bundle_is_the_one_built_from_the_test_site() {
    let built: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/site.fgb"));
    let packaged: &[u8] = include_bytes!("../../../tests/site.fgb");
    assert_eq!(
        packaged, built,
        "tests/site.fgb is stale: rebuild it from tests/site"
    );
}
