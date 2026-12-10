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
    let Answer::Found { file, etag } = fetch_with(&bytes, "index.html", false, None) else {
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
