use super::*;

fn source(path: &str, content_type: &str, contents: &str) -> Source {
    Source {
        path: path.into(),
        content_type: content_type.into(),
        contents: contents.as_bytes().to_vec(),
    }
}

fn site() -> Vec<Source> {
    vec![
        source("style.css", "text/css; charset=utf-8", "body{}"),
        source("index.html", "text/html; charset=utf-8", "<h1>hi</h1>"),
        source("docs/index.html", "text/html; charset=utf-8", "<p>docs</p>"),
        source("docs/a b.txt", "text/plain; charset=utf-8", "spaced"),
        source(".well-known/security.txt", "text/plain", "Contact: x"),
        source("empty", "application/octet-stream", ""),
    ]
}

fn segments(path: &str) -> Vec<String> {
    path.split('/').map(String::from).collect()
}

#[test]
fn a_built_bundle_opens_and_finds_every_file() {
    let bytes = build(&site()).unwrap();
    let digest = ferrix_sha256::digest(&bytes);
    let bundle = Bundle::open(&bytes, &digest).unwrap();
    assert_eq!(bundle.len(), 6);
    assert!(!bundle.is_empty());
    for file in site() {
        let found = bundle.find(&segments(&file.path)).expect(&file.path);
        assert_eq!(found.path, file.path);
        assert_eq!(found.content_type, file.content_type);
        assert_eq!(found.contents, file.contents.as_slice());
        let digest = ferrix_sha256::digest(&file.contents);
        assert_eq!(found.etag, digest[..16]);
    }
    for missing in [
        "",
        "index",
        "docs",
        "docs/index.htm",
        "zzz",
        "a",
        "docs/index.html/x",
    ] {
        assert_eq!(bundle.find(&segments(missing)), None, "{missing}");
    }
    assert_eq!(bundle.find(&[]), None);
}

#[test]
fn a_wrong_digest_or_any_changed_byte_is_refused() {
    let bytes = build(&site()).unwrap();
    let digest = ferrix_sha256::digest(&bytes);
    let mut other = digest;
    other[0] ^= 1;
    assert_eq!(Bundle::open(&bytes, &other).unwrap_err(), Error::Digest);
    for at in [0, 9, 70, bytes.len() - 1] {
        let mut changed = bytes.clone();
        changed[at] ^= 0x40;
        assert_eq!(
            Bundle::open(&changed, &digest).unwrap_err(),
            Error::Digest,
            "{at}"
        );
    }
}

/// `bytes` with its digest taken after a change: what a bundle that lies
/// about itself but carries its own digest looks like.
fn opened_after(bytes: &[u8]) -> Result<usize, Error> {
    Bundle::open(bytes, &ferrix_sha256::digest(bytes)).map(|bundle| bundle.len())
}

#[test]
fn a_bundle_that_lies_about_itself_is_refused_field_by_field() {
    let bytes = build(&site()).unwrap();
    let mut short = bytes.clone();
    short.truncate(HEADER - 1);
    assert_eq!(opened_after(&short), Err(Error::Header));
    let mut magic = bytes.clone();
    magic[0] = b'X';
    assert_eq!(opened_after(&magic), Err(Error::Header));
    let mut version = bytes.clone();
    version[8] = 2;
    assert_eq!(opened_after(&version), Err(Error::Header));
    let mut count = bytes.clone();
    count[12..16].copy_from_slice(&7_u32.to_le_bytes());
    assert_eq!(opened_after(&count), Err(Error::Entry));
    let mut huge = bytes.clone();
    huge[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(opened_after(&huge), Err(Error::Region));
    let mut data = bytes.clone();
    data[48..56].copy_from_slice(&u64::MAX.to_le_bytes());
    assert_eq!(opened_after(&data), Err(Error::Region));
    // The first entry's data past its region.
    let mut entry = bytes.clone();
    entry[HEADER + 24..HEADER + 32].copy_from_slice(&1_000_000_u64.to_le_bytes());
    assert_eq!(opened_after(&entry), Err(Error::Entry));
    // The first entry's path offset past the strings.
    let mut path = bytes.clone();
    path[HEADER..HEADER + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(opened_after(&path), Err(Error::Entry));
    // Two entries swapped: out of order.
    let mut swapped = bytes.clone();
    let (first, second) = (HEADER, HEADER + ENTRY);
    let one = bytes[first..first + ENTRY].to_vec();
    let two = bytes[second..second + ENTRY].to_vec();
    swapped[first..first + ENTRY].copy_from_slice(&two);
    swapped[second..second + ENTRY].copy_from_slice(&one);
    assert_eq!(opened_after(&swapped), Err(Error::Order));
    assert_eq!(opened_after(&bytes), Ok(6));
}

#[test]
fn paths_inside_a_bundle_are_checked_segments() {
    for path in [
        "../x", "a/../b", "/a", "a/", "a//b", ".", "a\\b", "a\0b", "a\nb", "",
    ] {
        let files = [source(path, "text/plain", "x")];
        assert_eq!(build(&files), Err(Error::Path), "{path:?}");
    }
    // A bundle whose path was changed to `..` after it was built.
    let bytes = build(&[source("ab", "text/plain", "x")]).unwrap();
    let mut dots = bytes.clone();
    let at = bytes.windows(2).rposition(|pair| pair == b"ab").unwrap();
    dots[at..at + 2].copy_from_slice(b"..");
    assert_eq!(opened_after(&dots), Err(Error::Path));
}

#[test]
fn types_are_printable_and_paths_unique() {
    assert_eq!(
        build(&[source("a", "text/plain\r\nx: y", "x")]),
        Err(Error::Type)
    );
    assert_eq!(build(&[source("a", "", "x")]), Err(Error::Type));
    assert_eq!(
        build(&[
            source("a", "text/plain", "x"),
            source("a", "text/html", "y")
        ]),
        Err(Error::Order)
    );
}

#[test]
fn an_empty_bundle_is_a_bundle() {
    let bytes = build(&[]).unwrap();
    let bundle = Bundle::open(&bytes, &ferrix_sha256::digest(&bytes)).unwrap();
    assert!(bundle.is_empty());
    assert_eq!(bundle.find(&segments("index.html")), None);
}

#[test]
fn every_prefix_of_a_bundle_is_refused_never_a_panic() {
    let bytes = build(&site()).unwrap();
    for length in 0..bytes.len() {
        assert!(opened_after(&bytes[..length]).is_err(), "{length}");
    }
}

#[test]
fn a_bundle_in_whole_pages_has_its_own_length() {
    let sources = vec![Source {
        path: "index.html".into(),
        content_type: "text/html".into(),
        contents: b"<h1>x</h1>".to_vec(),
    }];
    let bytes = build(&sources).unwrap();
    let mut paged = bytes.clone();
    paged.resize(4096, 0);
    assert_eq!(length(&paged), Some(bytes.len()));
    assert_eq!(length(&bytes), Some(bytes.len()));
    assert_eq!(
        length(&bytes[..bytes.len().saturating_sub(1)]),
        None,
        "a length past the bytes"
    );
    assert_eq!(length(&[0; 4096]), None, "no header");
}
