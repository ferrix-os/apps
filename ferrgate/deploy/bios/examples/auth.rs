//! Run with cargo test --example auth. Only synthetic keys are used here.
#![cfg_attr(not(test), allow(dead_code))]
#[cfg(not(test))]
fn main() {}
const METRICS: &[u8] = &[1; 32];
const BOOT: &[u8] = &[2; 32];
const ACTIVATE: &[u8] = &[3; 32];
const ACME: &[u8] = &[4; 32];
extern crate alloc;
#[path = "../src/auth.rs"]
mod auth;

#[test]
fn provisioning_is_bound_to_boot_and_purpose() {
    let public = [1; 32];
    let nonce = format!("B{}", "0".repeat(32));
    let tag = auth::reply(nonce.as_bytes(), Some(&public)).unwrap();
    assert_eq!(
        tag,
        decode("8577b35322b47ff1b3547fbca581992b76e7cee3d78f22e521c9e7258099f504")
    );
    assert!(auth::reply(nonce.as_bytes(), None).is_none());
    let mut frame = format!(
        "A{}{}",
        "ab".repeat(96),
        "ca25b6608829d52c6d6857b764417604a264770e40ee53cc6f8490c3dfd750ca"
    )
    .into_bytes();
    assert_eq!(auth::authorized(&frame, &public), Some([0xab; 96]));
    assert!(auth::authorized(&frame, &[2; 32]).is_none());
    assert!(auth::authorized(&[0xab; 96], &public).is_none());
    assert!(auth::authorized(&frame[..256], &public).is_none());
    frame[193..]
        .copy_from_slice(b"06f87a8cf1cd3f9799e7a39fc3eab53575b780949eaa7827a7a8cf0757d1fba5");
    assert!(auth::authorized(&frame, &public).is_none());
    frame[193..]
        .copy_from_slice(b"ca25b6608829d52c6d6857b764417604a264770e40ee53cc6f8490c3dfd750ca");
    frame[1] = b'c';
    assert!(auth::authorized(&frame, &public).is_none());
}
fn decode(s: &str) -> Vec<u8> {
    s.as_bytes()
        .chunks_exact(2)
        .map(|p| u8::from_str_radix(core::str::from_utf8(p).unwrap(), 16).unwrap())
        .collect()
}
#[test]
fn telemetry_and_acme_vectors() {
    let mut sample = format!("M{}", "0".repeat(32)).into_bytes();
    sample.extend_from_slice(&ferrix_sha256::digest(b"{}"));
    assert_eq!(
        auth::reply(&sample, None),
        Some(decode(
            "51274b76f58b647753c7c69c08a5a81e515715eb1a38cb9460511054d34b81a4"
        ))
    );
    assert!(auth::reply(&sample[..64], None).is_none());
    let mut ticket = format!(
        "C{}1234567890{}",
        "z".repeat(43),
        "28b3ed67fd5e1b173453298f2f2ae6daa179a3fee7d19ddc08339b6b89b006bd"
    )
    .into_bytes();
    assert_eq!(auth::reply(&ticket, None), Some(vec![1]));
    ticket[1] = b'x';
    assert_eq!(auth::reply(&ticket, None), Some(vec![0]));
    assert!(auth::reply(&ticket[..117], None).is_none());
}
