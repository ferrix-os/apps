//! Host tests: every refusal with the upload that triggers it, the accepted
//! upload each refusal is a variant of, and the floor across a restart.

use super::*;
use ferrgate_bundle::{Source, build};
use ferrgate_crypto::{Random, RandomFailed};
use ferrgate_keys::backend::{KeyBackend, SoftwareP256};
use std::sync::Mutex;

#[derive(Debug)]
struct Counter(Mutex<u64>);

impl Random for Counter {
    fn fill(&self, out: &mut [u8]) -> Result<(), RandomFailed> {
        let mut next = self.0.lock().map_err(|_| RandomFailed)?;
        for byte in out.iter_mut() {
            *next = next.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            *byte = (*next >> 33) as u8;
        }
        Ok(())
    }
}

static RANDOM: Counter = Counter(Mutex::new(7));
const VERIFIER: &dyn VerifyP256 = ferrgate_provider_a::PROVIDER.p256_sha256;

struct Key(SoftwareP256);

impl Key {
    fn new(seed: u8) -> Self {
        let mut scalar = [seed; 32];
        scalar[0] = 0x11;
        Key(SoftwareP256::from_scalar(&scalar).unwrap())
    }

    fn point(&self) -> [u8; 65] {
        let spki = self.0.spki();
        spki[spki.len() - 65..].try_into().unwrap()
    }

    fn sign(&mut self, message: &[u8]) -> Vec<u8> {
        self.0.sign(message, &RANDOM).unwrap()
    }
}

fn site() -> [u8; 32] {
    site_id("www.example.test")
}

fn bundle(text: &str) -> Vec<u8> {
    build(&[Source {
        path: "index.html".into(),
        content_type: "text/html".into(),
        contents: text.as_bytes().to_vec(),
    }])
    .unwrap()
}

/// Everything an upload is made of, each part changeable before `upload`.
struct Make {
    release: Key,
    content: Key,
    delegation: Delegation,
    purpose: [u8; 16],
    envelope: Envelope,
    bundle: Vec<u8>,
}

impl Make {
    fn new() -> Self {
        let release = Key::new(1);
        let content = Key::new(2);
        let bundle = bundle("<h1>v5</h1>");
        Make {
            delegation: Delegation {
                content_key: content.point(),
                serial: 3,
                min_bundle_version: 2,
            },
            purpose: *PURPOSE,
            envelope: Envelope {
                bundle_sha256: ferrix_sha256::digest(&bundle),
                version: 5,
                site: site(),
                created: 1_765_000_000,
                serial: 3,
            },
            release,
            content,
            bundle,
        }
    }

    fn parts(&mut self) -> ([u8; DELEGATION_BYTES], Vec<u8>, [u8; ENVELOPE_BYTES], Vec<u8>) {
        let delegation = delegation_record(&self.delegation, &self.purpose);
        let envelope = envelope_record(&self.envelope);
        let delegation_signature = self.release.sign(&delegation);
        let envelope_signature = self.content.sign(&envelope);
        (delegation, delegation_signature, envelope, envelope_signature)
    }

    fn upload(&mut self) -> Vec<u8> {
        let (delegation, delegation_signature, envelope, envelope_signature) = self.parts();
        join(
            (&delegation, &delegation_signature),
            (&envelope, &envelope_signature),
            &self.bundle,
        )
        .unwrap()
    }
}

fn release_point() -> [u8; 65] {
    Key::new(1).point()
}

fn judge(upload: &[u8], highest: Highest) -> Result<u64, Refusal> {
    verify(upload, &release_point(), &site(), highest, VERIFIER).map(|accepted| accepted.version)
}

const NONE: Highest = Highest {
    version: 0,
    serial: 0,
};

#[test]
fn a_signed_upload_is_accepted_and_its_bundle_opens() {
    let mut make = Make::new();
    let upload = make.upload();
    let accepted = verify(&upload, &release_point(), &site(), NONE, VERIFIER).unwrap();
    assert_eq!((accepted.version, accepted.serial), (5, 3));
    assert_eq!(accepted.bundle, make.bundle.as_slice());
    assert_eq!(accepted.digest, ferrix_sha256::digest(&make.bundle));
    assert!(ferrgate_bundle::Bundle::open(accepted.bundle, &accepted.digest).is_ok());
}

#[test]
fn an_unsigned_bundle_is_refused() {
    // The bundle bare, and the bundle with both signatures left out.
    let make = Make::new();
    assert_eq!(judge(&make.bundle, NONE), Err(Refusal::Malformed));
    let mut make = Make::new();
    let (delegation, _, envelope, _) = make.parts();
    let mut bare = UPLOAD_MAGIC.to_vec();
    bare.extend_from_slice(&delegation);
    bare.push(0);
    bare.extend_from_slice(&envelope);
    bare.push(0);
    bare.extend_from_slice(&make.bundle);
    assert_eq!(judge(&bare, NONE), Err(Refusal::Malformed));
    // A signature of the right size that is nobody's.
    let upload = join((&delegation, &[0x30; 70]), (&envelope, &[0x30; 70]), &make.bundle).unwrap();
    assert_eq!(judge(&upload, NONE), Err(Refusal::DelegationSignature));
}

#[test]
fn a_bundle_signed_by_a_key_r_never_delegated_is_refused() {
    let mut make = Make::new();
    make.content = Key::new(9);
    assert_eq!(judge(&make.upload(), NONE), Err(Refusal::EnvelopeSignature));
    // And a delegation to it signed by some key that is not R.
    let mut make = Make::new();
    make.release = Key::new(9);
    assert_eq!(judge(&make.upload(), NONE), Err(Refusal::DelegationSignature));
}

#[test]
fn a_version_not_above_the_highest_is_refused() {
    let mut make = Make::new();
    let upload = make.upload();
    assert_eq!(judge(&upload, Highest { version: 4, serial: 3 }), Ok(5));
    assert_eq!(judge(&upload, Highest { version: 5, serial: 3 }), Err(Refusal::OldVersion));
    assert_eq!(judge(&upload, Highest { version: 9, serial: 0 }), Err(Refusal::OldVersion));
}

#[test]
fn a_revoked_delegation_serial_is_refused() {
    let mut make = Make::new();
    let upload = make.upload();
    assert_eq!(judge(&upload, Highest { version: 0, serial: 3 }), Ok(5));
    assert_eq!(judge(&upload, Highest { version: 0, serial: 4 }), Err(Refusal::Revoked));
}

#[test]
fn one_byte_changed_after_signing_is_refused_wherever_it_is() {
    let mut make = Make::new();
    let upload = make.upload();
    let delegation_at = 8 + 40;
    let envelope_at = upload.len() - make.bundle.len() - 1;
    let envelope_start = 8 + DELEGATION_BYTES + 1 + usize::from(upload[8 + DELEGATION_BYTES]);
    let cases = [
        (delegation_at, Refusal::DelegationSignature),
        (envelope_start + 60, Refusal::EnvelopeSignature),
        (upload.len() - 3, Refusal::Digest),
    ];
    assert!(envelope_at > envelope_start);
    for (at, refusal) in cases {
        let mut changed = upload.clone();
        changed[at] ^= 1;
        assert_eq!(judge(&changed, NONE), Err(refusal), "byte {at}");
    }
    // Every single byte: none of them passes.
    for at in 0..upload.len() {
        let mut changed = upload.clone();
        changed[at] ^= 0x40;
        assert!(judge(&changed, NONE).is_err(), "byte {at} changed and accepted");
    }
}

#[test]
fn a_delegation_for_another_purpose_is_refused() {
    let mut make = Make::new();
    make.purpose = *b"ferrgate-plan\0\0\0";
    assert_eq!(judge(&make.upload(), NONE), Err(Refusal::Purpose));
}

/// An NS-14 approval's preimage: `A ‖ "ferrix ns14 slot <n>"` (tpm2's
/// `policy::approval_digest`), 50 bytes.
fn approval_preimage(slot: u8) -> Vec<u8> {
    let mut out = vec![0xA5; 32];
    out.extend_from_slice(b"ferrix ns14 slot ");
    out.push(b'0' + slot);
    out
}

#[test]
fn an_ns14_approval_presented_as_a_delegation_is_refused() {
    // In the delegation's place, an approval's preimage signed by R: its
    // length is not a delegation's, so the upload does not even split.
    let mut make = Make::new();
    let (_, _, envelope, envelope_signature) = make.parts();
    for slot in 0..10 {
        let preimage = approval_preimage(slot);
        assert_eq!(preimage.len(), 50);
        let signature = make.release.sign(&preimage);
        let mut upload = UPLOAD_MAGIC.to_vec();
        upload.extend_from_slice(&preimage);
        upload.push(signature.len() as u8);
        upload.extend_from_slice(&signature);
        upload.extend_from_slice(&envelope);
        upload.push(envelope_signature.len() as u8);
        upload.extend_from_slice(&envelope_signature);
        upload.extend_from_slice(&make.bundle);
        assert_eq!(judge(&upload, NONE), Err(Refusal::Malformed));
        // Padded out to a delegation's length, the magic refuses it.
        let mut padded = preimage.clone();
        padded.resize(DELEGATION_BYTES, 0);
        assert_eq!(read_delegation(&padded), Err(Refusal::Delegation));
        // And R's signature on it does not verify as the delegation's.
        let (delegation, _, _, _) = make.parts();
        let upload = join((&delegation, &signature), (&envelope, &envelope_signature), &make.bundle).unwrap();
        assert_eq!(judge(&upload, NONE), Err(Refusal::DelegationSignature));
    }
}

#[test]
fn the_envelope_must_name_the_delegations_serial() {
    let mut make = Make::new();
    make.envelope.serial = 2;
    assert_eq!(judge(&make.upload(), NONE), Err(Refusal::SerialMismatch));
}

#[test]
fn a_version_below_the_delegations_minimum_is_refused() {
    let mut make = Make::new();
    make.delegation.min_bundle_version = 6;
    assert_eq!(judge(&make.upload(), NONE), Err(Refusal::BelowMinimum));
    make.delegation.min_bundle_version = 5;
    assert_eq!(judge(&make.upload(), NONE), Ok(5));
}

#[test]
fn another_sites_bundle_is_refused() {
    let mut make = Make::new();
    make.envelope.site = site_id("other.example.test");
    assert_eq!(judge(&make.upload(), NONE), Err(Refusal::Site));
}

#[test]
fn a_signed_bundle_that_is_not_a_bundle_is_refused() {
    let mut make = Make::new();
    make.bundle = b"not a bundle".to_vec();
    make.envelope.bundle_sha256 = ferrix_sha256::digest(&make.bundle);
    assert_eq!(judge(&make.upload(), NONE), Err(Refusal::Bundle));
}

#[test]
fn every_cut_of_an_upload_is_refused() {
    let mut make = Make::new();
    let upload = make.upload();
    for length in 0..upload.len() {
        assert!(judge(&upload[..length], NONE).is_err(), "cut at {length}");
    }
    let mut long = upload.clone();
    long.push(0);
    assert_eq!(judge(&long, NONE), Err(Refusal::Digest));
}

#[test]
fn signature_lengths_are_bounded() {
    let mut make = Make::new();
    let (delegation, _, envelope, envelope_signature) = make.parts();
    assert!(join((&delegation, &[0; 7]), (&envelope, &envelope_signature), &make.bundle).is_none());
    assert!(join((&delegation, &[0; 73]), (&envelope, &envelope_signature), &make.bundle).is_none());
    let mut upload = make.upload();
    upload[8 + DELEGATION_BYTES] = 73;
    assert_eq!(split(&upload).err(), Some(Refusal::Malformed));
    upload[8 + DELEGATION_BYTES] = 7;
    assert_eq!(split(&upload).err(), Some(Refusal::Malformed));
}

#[test]
fn an_upload_over_the_cap_is_refused_before_it_is_read() {
    let big = vec![0_u8; MOST_UPLOAD + 1];
    assert_eq!(split(&big).err(), Some(Refusal::Malformed));
}

#[test]
fn records_round_trip_and_refuse_other_shapes() {
    let make = Make::new();
    let record = delegation_record(&make.delegation, PURPOSE);
    assert_eq!(&record[..24], b"FGDELEG1ferrgate-content");
    assert_eq!(read_delegation(&record), Ok((make.delegation, *PURPOSE)));
    let envelope = envelope_record(&make.envelope);
    assert_eq!(&envelope[..24], b"FGSITE01ferrgate-content");
    assert_eq!(read_envelope(&envelope), Ok(make.envelope));
    for (at, value) in [(0, b'X'), (24, 2), (25, 1), (26, 2)] {
        let mut bad = record;
        bad[at] = value;
        assert_eq!(read_delegation(&bad), Err(Refusal::Delegation), "byte {at}");
    }
    assert_eq!(read_delegation(&record[..106]), Err(Refusal::Delegation));
    assert_eq!(read_envelope(&record), Err(Refusal::Envelope));
    let mut other = envelope;
    other[8] = b'x';
    assert_eq!(read_envelope(&other), Err(Refusal::Purpose));
}

#[test]
fn the_store_keeps_the_highest_and_admit_records_only_what_it_accepts() {
    let mut store = MemoryStore::default();
    let baked = Baked::default();
    let mut make = Make::new();
    let upload = make.upload();
    assert!(admit(&upload, &release_point(), &site(), &mut store, baked, VERIFIER).is_ok());
    assert_eq!(store.highest(), Highest { version: 5, serial: 3 });
    // The same upload again: not above the version now held.
    assert_eq!(
        admit(&upload, &release_point(), &site(), &mut store, baked, VERIFIER).err(),
        Some(Refusal::OldVersion)
    );
    // A refused upload leaves the store as it was.
    let mut other = Make::new();
    other.envelope.version = 9;
    other.purpose = *b"ferrgate-plan\0\0\0";
    let refused = other.upload();
    assert!(admit(&refused, &release_point(), &site(), &mut store, baked, VERIFIER).is_err());
    assert_eq!(store.highest(), Highest { version: 5, serial: 3 });
    assert!(store.kept().is_none());
}

/// 12145 M2: after a restart the in-memory store is empty, and the baked
/// minimums alone refuse (1) a bundle below the baked minimum version and
/// (2) a bundle under a serial below the baked minimum serial. Each has its
/// control: the same upload, the same empty store, and a baked minimum one
/// lower, is accepted, so the refusal is the baked minimum's.
#[test]
fn after_a_restart_the_baked_minimums_refuse_a_lower_version_and_serial() {
    let mut make = Make::new();
    let upload = make.upload();
    let before = {
        let mut store = MemoryStore::default();
        admit(&upload, &release_point(), &site(), &mut store, Baked::default(), VERIFIER).unwrap();
        store.highest()
    };
    assert_eq!(before, Highest { version: 5, serial: 3 });
    // The restart: a new store.
    let restarted = || MemoryStore::default();
    // (1) The image's bundle is version 5: an upload at 5 is not above it.
    let version_floor = Baked { version: 5, serial: 0 };
    assert_eq!(
        admit(&upload, &release_point(), &site(), &mut restarted(), version_floor, VERIFIER).err(),
        Some(Refusal::OldVersion)
    );
    let control = Baked { version: 4, serial: 0 };
    assert!(admit(&upload, &release_point(), &site(), &mut restarted(), control, VERIFIER).is_ok());
    // (2) The image accepts serial 4 and up: serial 3 is revoked.
    let serial_floor = Baked { version: 0, serial: 4 };
    assert_eq!(
        admit(&upload, &release_point(), &site(), &mut restarted(), serial_floor, VERIFIER).err(),
        Some(Refusal::Revoked)
    );
    let control = Baked { version: 0, serial: 3 };
    assert!(admit(&upload, &release_point(), &site(), &mut restarted(), control, VERIFIER).is_ok());
}

#[test]
fn the_floor_is_the_higher_of_the_store_and_the_image() {
    let mut store = MemoryStore::default();
    store.record(Highest { version: 7, serial: 1 });
    assert_eq!(
        floor(&store, Baked { version: 3, serial: 5 }),
        Highest { version: 7, serial: 5 }
    );
    store.record(Highest { version: 2, serial: 0 });
    assert_eq!(store.highest(), Highest { version: 7, serial: 1 });
}
