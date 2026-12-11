//! `fg-test-keys-asker`: a test image's unit (never in a deployment) in
//! `fg-tls`'s place on the key holder's `keys` link, for the app test
//! `keys-tpm`. Every five seconds it asks `fg-keys` for its key's public key
//! and says what it was answered, so the row sees each start's answer after
//! the shell runs it. On the service's first start it ends after 30 seconds,
//! so that the whole service starts again and `fg-keys`'s second start
//! unseals what its first sealed; from the second start on it never ends.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::{String, ToString as _};
use alloc::vec;

use ferrgate_heap as _;
use ferrgate_keyproto::{MAX_RESPONSE, Request, encode_request, parse_response};
use ferrgate_unit::{Unit, now, read, sleep};
use ferrix_rt::Kernel;
use ferrix_rt::native::Signals;
use ferrix_rt::native::channel::Channel;
use ferrix_rt::native::handle::{Deadline, Object as _};

ferrix_rt::entry!(main);

/// The key's id at the holder, as `fg-tls` names it.
const KEY: ferrgate_keyproto::KeyId = 1;
/// Between two asks.
const EVERY: u64 = 5_000_000_000;
/// How long the first start lasts before it ends the service's start.
const FIRST_START: u64 = 30_000_000_000;

fn main(bootstrap: ferrix_rt::Bootstrap) -> i32 {
    let mut unit = match Unit::start(bootstrap) {
        Ok(unit) => unit,
        Err(why) => {
            ferrix_rt::notice!("fg-test-keys-asker: {why}");
            return 1;
        }
    };
    let generation = unit.generation;
    let Some(keys) = unit.end("keys") else {
        ferrix_rt::notice!("fg-test-keys-asker: no `keys` link");
        return 2;
    };
    let Ok(request) = encode_request(&Request::Public { key: KEY }) else {
        return 3;
    };
    let began = now();
    loop {
        let said = ask(&keys, &request);
        ferrix_rt::notice!("fg-test-keys-asker start {generation}: fg-keys {said}");
        if generation == 0 && now().saturating_sub(began) >= FIRST_START {
            ferrix_rt::notice!(
                "fg-test-keys-asker start 0: ending, so that the service starts again"
            );
            return 0;
        }
        sleep(EVERY);
    }
}

/// Ask `request` on `keys` and say how it was answered.
fn ask(keys: &Channel<Kernel>, request: &[u8]) -> String {
    if keys.write(request).is_err() {
        return String::from("could not be asked: the link failed");
    }
    let deadline = now().saturating_add(10_000_000_000);
    let mut answer = vec![0_u8; MAX_RESPONSE];
    loop {
        match read(keys, &mut answer) {
            Ok(Some((length, _))) => {
                return match parse_response(answer.get(..length).unwrap_or(&[])) {
                    Ok(Ok(_)) => String::from("answered its public key"),
                    Ok(Err(refusal)) => alloc::format!("refused: {refusal}"),
                    Err(_) => String::from("answered with no response of the protocol"),
                };
            }
            Ok(None) if now() < deadline => {
                let _ = keys.wait_one(
                    Signals::READABLE | Signals::PEER_CLOSED,
                    Deadline::At(deadline),
                );
            }
            Ok(None) => return String::from("did not answer in 10 seconds"),
            Err(why) => return why.to_string(),
        }
    }
}
