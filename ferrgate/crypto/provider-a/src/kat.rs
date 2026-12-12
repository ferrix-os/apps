//! Known-answer tests for provider A (docs/TLS.md §3.1, VERIFICATION.md
//! §2.3), run by every process that uses the provider before it says READY,
//! the shape of a FIPS power-on self-test.
//!
//! Where each answer comes from:
//!
//! * SHA-256 and SHA-384 of "abc": FIPS 180-4's examples.
//! * HMAC: RFC 4231 test case 2.
//! * ChaCha20-Poly1305: RFC 8439 §2.8.2.
//! * AES-GCM: the GCM specification's test cases 2 and 14 (zero key, zero
//!   nonce, one zero block).
//! * X25519: RFC 7748 §6.1.
//! * QUIC header protection: RFC 9001 Appendix A's samples and masks, A.2
//!   and A.3 (AES-128) and A.5 (ChaCha20).
//! * ML-KEM-768: OpenSSL 3.5.5's, not libcrux's, so that the answer is
//!   independent of the code under test: the key pair from the seed
//!   `00 01 .. 3f` (`openssl genpkey -algorithm ML-KEM-768 -pkeyopt hexseed:`),
//!   the SHA-256 of its encapsulation key, and a ciphertext OpenSSL
//!   encapsulated to it with the shared secret OpenSSL derived.
//! * ECDSA P-384: a signature Python's `cryptography` 46.0.5 (OpenSSL) made
//!   with scalar 42 and deterministic SHA-384 on 2026-12-13; and the same signature refused on another message.
//!
//! The other answers were computed on 2026-12-11 by d11t with those tools and
//! agree with the RFCs' printed values where an RFC prints one.

use ferrgate_crypto::{Aead, Provider};

/// A known answer was not given; the name says which.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelfTestFailed(pub &'static str);

/// Decode `hex` into `out`, which must be exactly as long.
fn unhex(hex: &str, out: &mut [u8]) -> Result<(), SelfTestFailed> {
    let bytes = hex.as_bytes();
    if bytes.len() != out.len() * 2 {
        return Err(SelfTestFailed("a known answer's length"));
    }
    let nibble = |digit: u8| match digit {
        b'0'..=b'9' => Ok(digit - b'0'),
        b'a'..=b'f' => Ok(digit - b'a' + 10),
        _ => Err(SelfTestFailed("a known answer's digits")),
    };
    let (pairs, _) = bytes.as_chunks::<2>();
    for (byte, [high, low]) in out.iter_mut().zip(pairs) {
        *byte = (nibble(*high)? << 4) | nibble(*low)?;
    }
    Ok(())
}

/// `hex` decoded into an array.
fn array<const N: usize>(hex: &str) -> Result<[u8; N], SelfTestFailed> {
    let mut out = [0_u8; N];
    unhex(hex, &mut out)?;
    Ok(out)
}

/// `got` must equal `hex`, else `name` failed.
fn expect(name: &'static str, got: &[u8], hex: &str) -> Result<(), SelfTestFailed> {
    let mut want = alloc::vec![0_u8; hex.len() / 2];
    unhex(hex, &mut want)?;
    if got == want.as_slice() {
        Ok(())
    } else {
        Err(SelfTestFailed(name))
    }
}

/// Run every known-answer test of `provider`: the first that fails is named.
///
/// # Errors
///
/// [`SelfTestFailed`] naming the primitive that gave a wrong answer.
pub fn self_test(provider: &Provider) -> Result<(), SelfTestFailed> {
    hashes(provider)?;
    aeads(provider)?;
    header_protection(provider)?;
    x25519(provider)?;
    mlkem768(provider)?;
    p384(provider)
}

/// SHA-2 and HMAC.
fn hashes(provider: &Provider) -> Result<(), SelfTestFailed> {
    let mut sha256 = [0_u8; 32];
    provider.sha256.hash(b"abc", &mut sha256);
    expect(
        "SHA-256",
        &sha256,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
    )?;
    let mut state = provider.sha256.start();
    state.update(b"a");
    let fork = state.fork();
    state.update(b"bc");
    state.finish(&mut sha256);
    expect(
        "SHA-256 incremental",
        &sha256,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
    )?;
    fork.finish(&mut sha256);
    let mut once = [0_u8; 32];
    provider.sha256.hash(b"a", &mut once);
    if sha256 != once {
        return Err(SelfTestFailed("SHA-256 fork"));
    }
    let mut sha384 = [0_u8; 48];
    provider.sha384.hash(b"abc", &mut sha384);
    expect(
        "SHA-384",
        &sha384,
        "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed\
         8086072ba1e7cc2358baeca134c825a7",
    )?;
    let mut tag = [0_u8; 32];
    provider
        .hmac_sha256
        .mac(b"Jefe", &[b"what do ya want ", b"for nothing?"], &mut tag);
    expect(
        "HMAC-SHA-256",
        &tag,
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843",
    )?;
    let mut tag = [0_u8; 48];
    provider
        .hmac_sha384
        .mac(b"Jefe", &[b"what do ya want for nothing?"], &mut tag);
    expect(
        "HMAC-SHA-384",
        &tag,
        "af45d2e376484031617f78d2b58a6b1b9c7ef464f5a01b47e42ec3736322445e\
         8e2240ca5e69e2c78b3239ecfab21649",
    )
}

/// One AEAD: seal gives `sealed`, open gives the plaintext back, and a
/// flipped bit is refused.
fn aead(
    name: &'static str,
    cipher: &dyn Aead,
    key: &[u8],
    nonce: &[u8; 12],
    aad: &[u8],
    plaintext: &[u8],
    sealed: &str,
) -> Result<(), SelfTestFailed> {
    let mut buffer = plaintext.to_vec();
    cipher
        .seal(key, nonce, aad, &mut buffer)
        .map_err(|_| SelfTestFailed(name))?;
    expect(name, &buffer, sealed)?;
    let length = cipher
        .open(key, nonce, aad, &mut buffer)
        .map_err(|_| SelfTestFailed(name))?;
    if buffer.get(..length) != Some(plaintext) {
        return Err(SelfTestFailed(name));
    }
    let mut forged = plaintext.to_vec();
    cipher
        .seal(key, nonce, aad, &mut forged)
        .map_err(|_| SelfTestFailed(name))?;
    if let Some(last) = forged.last_mut() {
        *last ^= 1;
    }
    if cipher.open(key, nonce, aad, &mut forged).is_ok() {
        return Err(SelfTestFailed(name));
    }
    Ok(())
}

/// ChaCha20-Poly1305 and AES-GCM.
fn aeads(provider: &Provider) -> Result<(), SelfTestFailed> {
    let key: [u8; 32] = array("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f")?;
    aead(
        "ChaCha20-Poly1305",
        provider.chacha20_poly1305,
        &key,
        &array("070000004041424344454647")?,
        &array::<12>("50515253c0c1c2c3c4c5c6c7")?,
        b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for \
          the future, sunscreen would be it.",
        "d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d6\
         3dbea45e8ca9671282fafb69da92728b1a71de0a9e060b2905d6a5b67ecd3b36\
         92ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc\
         3ff4def08e4b7a9de576d26586cec64b6116\
         1ae10b594f09e26a7e902ecbd0600691",
    )?;
    aead(
        "AES-128-GCM",
        provider.aes128_gcm,
        &[0; 16],
        &[0; 12],
        &[],
        &[0; 16],
        "0388dace60b6a392f328c2b971b2fe78ab6e47d42cec13bdf53a67b21257bddf",
    )?;
    aead(
        "AES-256-GCM",
        provider.aes256_gcm,
        &[0; 32],
        &[0; 12],
        &[],
        &[0; 16],
        "cea7403d4d606b6e074ec5d3baf39d18d0d1c8a799996bf0265b98b5d48ab919",
    )
}

/// QUIC header protection: RFC 9001 Appendix A's masks, and a key of the
/// wrong length refused.
fn header_protection(provider: &Provider) -> Result<(), SelfTestFailed> {
    let cases: [(
        &'static str,
        &dyn ferrgate_crypto::HeaderProtect,
        &str,
        &str,
        &str,
    ); 3] = [
        (
            "AES-128 header protection, RFC 9001 A.2",
            provider.aes128_hp,
            "9f50449e04a0e810283a1e9933adedd2",
            "d1b1c98dd7689fb8ec11d242b123dc9b",
            "437b9aec36",
        ),
        (
            "AES-128 header protection, RFC 9001 A.3",
            provider.aes128_hp,
            "c206b8d9b9f0f37644430b490eeaa314",
            "2cd0991cd25b0aac406a5816b6394100",
            "2ec0d8356a",
        ),
        (
            "ChaCha20 header protection, RFC 9001 A.5",
            provider.chacha20_hp,
            "25a282b9e82f06f21f488917a4fc8f1b73573685608597d0efcb076b0ab7a7a4",
            "5e5cd55c41f69080575d7999c25a5bfb",
            "aefefe7d03",
        ),
    ];
    for (name, hp, key, sample, mask) in cases {
        let mut key_bytes = alloc::vec![0_u8; key.len() / 2];
        unhex(key, &mut key_bytes)?;
        let sample = array::<{ ferrgate_crypto::HP_SAMPLE_LEN }>(sample)?;
        let got = hp
            .mask(&key_bytes, &sample)
            .map_err(|_| SelfTestFailed(name))?;
        expect(name, &got, mask)?;
        if hp.key_len() != key_bytes.len()
            || hp
                .mask(key_bytes.get(1..).unwrap_or_default(), &sample)
                .is_ok()
        {
            return Err(SelfTestFailed(name));
        }
    }
    Ok(())
}

/// X25519, RFC 7748 §6.1, and a low-order point refused.
fn x25519(provider: &Provider) -> Result<(), SelfTestFailed> {
    let alice: [u8; 32] =
        array("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a")?;
    let bob_public: [u8; 32] =
        array("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f")?;
    expect(
        "X25519 public key",
        &provider.x25519.public(&alice),
        "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a",
    )?;
    let shared = provider
        .x25519
        .agree(&alice, &bob_public)
        .map_err(|_| SelfTestFailed("X25519"))?;
    expect(
        "X25519",
        &shared,
        "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742",
    )?;
    // The point of order one: an all-zero secret, refused.
    let mut one = [0_u8; 32];
    if let Some(first) = one.first_mut() {
        *first = 1;
    }
    if provider.x25519.agree(&alice, &one).is_ok() {
        return Err(SelfTestFailed("X25519 low-order point"));
    }
    Ok(())
}

/// ML-KEM-768 against OpenSSL's answers.
fn mlkem768(provider: &Provider) -> Result<(), SelfTestFailed> {
    let mut seed = [0_u8; 64];
    for (index, byte) in (0_u8..).zip(seed.iter_mut()) {
        *byte = index;
    }
    let (dk, ek) = provider.mlkem768.generate(&seed);
    let mut digest = [0_u8; 32];
    provider.sha256.hash(&ek, &mut digest);
    expect(
        "ML-KEM-768 key generation",
        &digest,
        "0b7934c83125c788995e2ba6bd761e33046b3e40571be53e023309a29f398cc9",
    )?;
    let mut ciphertext = alloc::vec![0_u8; ferrgate_crypto::MLKEM768_CT_LEN];
    unhex(&MLKEM768_CIPHERTEXT.concat(), &mut ciphertext)?;
    let shared = provider
        .mlkem768
        .decapsulate(&dk, &ciphertext)
        .map_err(|_| SelfTestFailed("ML-KEM-768 decapsulation"))?;
    expect(
        "ML-KEM-768 decapsulation",
        &shared,
        "160ad781a53eebaee755469f29150b7cf005fb571f17a7285c17b4bbca258630",
    )?;
    // Our own encapsulation decapsulates to the same secret.
    let (ours, secret) = provider
        .mlkem768
        .encapsulate(&ek, &[7; 32])
        .map_err(|_| SelfTestFailed("ML-KEM-768 encapsulation"))?;
    let back = provider
        .mlkem768
        .decapsulate(&dk, &ours)
        .map_err(|_| SelfTestFailed("ML-KEM-768 round trip"))?;
    if back != secret {
        return Err(SelfTestFailed("ML-KEM-768 round trip"));
    }
    // An encapsulation key with a coefficient out of range (all ones) fails
    // FIPS 203's modulus check.
    let bad = alloc::vec![0xff_u8; ferrgate_crypto::MLKEM768_EK_LEN];
    if provider.mlkem768.encapsulate(&bad, &[7; 32]).is_ok() {
        return Err(SelfTestFailed("ML-KEM-768 encapsulation key check"));
    }
    Ok(())
}

/// ECDSA P-384 verification.
fn p384(provider: &Provider) -> Result<(), SelfTestFailed> {
    let public: [u8; 97] = array(
        "04e035e8b33efae0987f6b994529285be4a9d55093d2b9c155c086e2b3c025a8\
         c1c860097bb529b268b7ff95719518ac0a97ec427650d600ee6cb34cd52ca093\
         9b67b1549fa42eb2b56bc12979167a090075510dffbc395a4b6e04bec3a3ec4a\
         e9",
    )?;
    let signature: [u8; 104] = array(
        "3066023100e580723ec29e573c57fed722aa1a23592c091ab774a692448f8c57\
         dc008aed9984f02d11aa66a8926215288c9d52879a023100d8c67c83789273cb\
         70501fd89c8a84ddb9e559e41a939f419bba21a0b98e60366ea9e241e64533ad\
         f17c3bf98fe644e1",
    )?;
    provider
        .p384_sha384
        .verify(&public, b"ferrgate provider A", &signature)
        .map_err(|_| SelfTestFailed("ECDSA P-384 verification"))?;
    if provider
        .p384_sha384
        .verify(&public, b"ferrgate provider B", &signature)
        .is_ok()
    {
        return Err(SelfTestFailed("ECDSA P-384 forgery accepted"));
    }
    Ok(())
}

/// OpenSSL 3.5.5's ML-KEM-768 ciphertext to the key from seed `00 .. 3f`.
const MLKEM768_CIPHERTEXT: [&str; 34] = [
    "c938c3df6c6d3f695182ad078bf0d29c04c50fb6fe8acd30bbf76232e864a5a0",
    "eecf920b9a3e25ed4fd85a075393058832cab347ed45dbba43183ffac9bf3a6f",
    "7779e5537b82d2df980c0d2a0c1f7d7493978e6428fb5ce19c5ed53093968186",
    "fa1e82e594169a1d8eb44b797ffe6e08464ad2cb85e954e07acb315725ba2f93",
    "5138a2df731462e1fda5b083c46af31e87e54cb0f3b3c1558e432aa1a565ada5",
    "63da3d006bcab951ff9a9f9f8750e3f7c0a73888c2c3752857876ac6ecb6b014",
    "41ddd13e2eeb565db3db69997bc238731cfde0cd787c5731eb6d70c68c53af09",
    "70fdc947a9bcbb8f085f5b2c4f6175fce6c1c8e245bd109920c81d43630f55c7",
    "c35294335b59bd81aafb3bafbd19393a4b9c09735eeaadeab1171cd563017324",
    "374e5050c9196b3c5aee7775d1698ec61ec2e75e2091a5944a6534008807674d",
    "74fa93ca04073de0aecaab111ee4afed24d57ecf6539c3462653eb486491ea94",
    "e40237788efe6ccb3d1a6a819687d4c1c022e827ce1897661ff406b9edca9e3c",
    "5c9bd0f921363e70b1939cbc04fd133ffbc2f685da30e5a561bae511bb84a4bf",
    "45b42f6e24e4c6a0e148c9d0aa1ec5b2989fdec314f1767a4dc4545814a6b91c",
    "06f2cd83a9eca30a60bd7bec136469059376bc845d8d7eb4e9bf943032b83093",
    "367e8a92e3626ffc54fb859415ce4237b158bfb808c912ea47f6a396202c74c3",
    "82f2fbd639121363cf2c0bba7559f22c6d801fe86c1a2a808dfdb0c300494b03",
    "56e6c78ee576a5b37e2a1828fae9b1654be2daba41b2ba8da00a383f67c9102d",
    "8926d08cda2f2a239c5db71685d3a1b0371fd206a0b3def614c6cd2fb480c138",
    "256cf1d238f1eb92fa556f3e895f830503f68b4b03828c422bf7109104f61269",
    "8a77dde82296bab4fafec23b4f1d222720b903ce6829f3461d2b29e081ee8bcf",
    "93e1b940442c714002c72ea4187ca49f6bc21d95538de69187623e4809c68b1e",
    "3c200ce1b70174f711d9b9b5ad724b2af4af7b0ec89c4f162c00f520e38c940d",
    "9dd7218c400c529f355e01bdce120e384df852fd04372d935a4866003a69c7ac",
    "f1bd6d7a98a9c224ffaca59d50de19b693261070b9676a69113685c379a9a386",
    "3c60d93a70cd329d98e6e657c2b2f8556dc4ff0106814ce6c5babaaa4a6df8ea",
    "5d18e7ed880e1f6e93863e27e53b53ccc72b524d7b786d1a84d6901be9dcee18",
    "ab02400bfff6e1509a79f299aa9ca1ca3be20227c9efde853e8d2bfb3b6aee3b",
    "1c510d9f3b8adf9ce4d0566c515ff5220101eb148103654fb5a9b085493f82bb",
    "f9f3c02e6735040555bab600f01a0f25ff2f5c7c54688640a690f2701726993a",
    "a0739fb0ad549b2c33491ba5432f89e19cfef104e365d8a7ef1bfa334d8755f0",
    "bf539c96a8e2ac425d4b653d93f1a2325902833f39cc74d6b2c6ce2c17df8099",
    "f00c5722d6fdae7192f4707c9b88835d1870b59e143dd70dc428ae7e702e9442",
    "70adbcce93455a69cf30fa809bccfbbd6a9aa527d1af1b07c3d31fc4fcf8f9bc",
];
