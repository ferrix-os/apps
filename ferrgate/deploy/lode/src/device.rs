//! Single-purpose device signer. Only the supervisor can provision the seed.
#![no_std]
#![no_main]
#![forbid(unsafe_code)]
use ed25519_dalek::{Signer, SigningKey};
use ferrgate_heap as _;
use ferrix_native_abi::signals::Signals;
use ferrix_rt::native::handle::{Deadline, Object};
ferrix_rt::entry!(main);
fn main(boot: ferrix_rt::Bootstrap) -> i32 {
    let Some(pipe) = boot else { return 1 };
    let mut raw = zeroize::Zeroizing::new([0u8; 64]);
    if !matches!(pipe.read(raw.as_mut(),&mut []),Ok(m) if m.bytes==64) {
        return 2;
    }
    let Ok(seed) = raw[..32].try_into() else {
        return 2;
    };
    let key = SigningKey::from_bytes(seed);
    if key.verifying_key().as_bytes() != &raw[32..] {
        return 3;
    }
    drop(raw);
    loop {
        if pipe
            .wait_one(Signals::READABLE | Signals::PEER_CLOSED, Deadline::Never)
            .is_err()
        {
            return 4;
        }
        // Only sign a fixed-length, domain separated enrollment proof.
        let mut msg = [0u8; 144];
        msg[..8].copy_from_slice(b"FXPROOF1");
        if !matches!(pipe.read(&mut msg[8..],&mut []),Ok(m) if m.bytes==136) {
            return 0;
        }
        let mut reply = [0; 96];
        reply[..32].copy_from_slice(&msg[8..40]);
        reply[32..].copy_from_slice(&key.sign(&msg).to_bytes());
        if pipe.write(&reply).is_err() {
            return 5;
        }
    }
}
