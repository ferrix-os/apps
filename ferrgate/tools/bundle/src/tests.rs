use std::path::PathBuf;

use ferrgate_bundle::Bundle;

use super::*;

/// A fresh directory of this test's own.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ferrgate-bundle-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_directory_becomes_a_bundle_that_opens_with_the_printed_digest() {
    let dir = scratch("site");
    fs::create_dir_all(dir.join("docs/img")).unwrap();
    fs::create_dir_all(dir.join(".well-known")).unwrap();
    fs::write(dir.join("index.html"), "<h1>hi</h1>").unwrap();
    fs::write(dir.join("docs/guide.TXT"), "guide").unwrap();
    fs::write(dir.join("docs/img/logo.svg"), "<svg/>").unwrap();
    fs::write(dir.join(".well-known/security.txt"), "Contact: x").unwrap();
    let out = dir.with_extension("fgb");
    let line = run(&dir, &out).unwrap();
    let bytes = fs::read(&out).unwrap();
    let digest = ferrix_sha256::digest(&bytes);
    assert!(
        line.starts_with(&format!("digest = \"{}\"  # 4 files", hex(&digest))),
        "{line}"
    );
    let bundle = Bundle::open(&bytes, &digest).unwrap();
    let find = |path: &str| bundle.find(&path.split('/').map(String::from).collect::<Vec<_>>());
    assert_eq!(
        find("index.html").unwrap().content_type,
        "text/html; charset=utf-8"
    );
    assert_eq!(
        find("docs/guide.TXT").unwrap().content_type,
        "text/plain; charset=utf-8"
    );
    assert_eq!(find("docs/img/logo.svg").unwrap().contents, b"<svg/>");
    assert!(find(".well-known/security.txt").is_some());
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_file(&out);
}

#[cfg(unix)]
#[test]
fn what_cannot_go_in_is_refused_with_its_path() {
    let dir = scratch("link");
    fs::write(dir.join("a.txt"), "a").unwrap();
    std::os::unix::fs::symlink("a.txt", dir.join("b.txt")).unwrap();
    let error = collect(&dir).unwrap_err();
    assert!(
        error.contains("b.txt") && error.contains("symbolic link"),
        "{error}"
    );
    let _ = fs::remove_dir_all(&dir);
    let dir = scratch("name");
    fs::write(dir.join("a\\b"), "x").unwrap();
    let error = collect(&dir).unwrap_err();
    assert!(error.contains("path-encoded-separator"), "{error}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn content_types_follow_the_extension() {
    assert_eq!(content_type("a/b.css"), "text/css; charset=utf-8");
    assert_eq!(content_type("x.WOFF2"), "font/woff2");
    assert_eq!(content_type("noextension"), "application/octet-stream");
    assert_eq!(content_type("archive.tar.gz"), "application/octet-stream");
}

#[test]
fn digests_print_as_lower_hex() {
    let mut digest = [0_u8; 32];
    digest[0] = 0xAB;
    digest[31] = 0x01;
    let text = hex(&digest);
    assert_eq!(text.len(), 64);
    assert!(text.starts_with("ab00"));
    assert!(text.ends_with("01"));
}
