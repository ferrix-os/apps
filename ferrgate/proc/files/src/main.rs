//! `fg-files` (`docs/PROCESSES.md` §4.1): a unit of the service that answers
//! `fg-http`'s fetches from the sealed bundle, on its `files` link, and holds
//! nothing else: no network, no key. Its bundle is checked by its digest
//! once, at start; every segment of every fetch is checked again here.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec;

use ferrgate_bundle::Bundle;
use ferrgate_files::{Fetch, Fetched, Files as _, wire};
use ferrgate_heap as _;
use ferrgate_unit::{Unit, read};
use ferrix_rt::native::Signals;
use ferrix_rt::native::handle::{Deadline, Object as _};

ferrix_rt::entry!(main);

/// The test site's bundle, built by the host's bundle builder.
static SITE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/site.fgb"));
/// Its SHA-256.
static DIGEST: &[u8; 32] = include_bytes!(concat!(env!("OUT_DIR"), "/site.sha256"));

fn main(bootstrap: ferrix_rt::Bootstrap) -> i32 {
    let mut unit = match Unit::start(bootstrap) {
        Ok(unit) => unit,
        Err(why) => {
            ferrix_rt::notice!("fg-files: {why}");
            return 1;
        }
    };
    let Some(link) = unit.end("files") else {
        ferrix_rt::notice!("fg-files: no `files` link");
        return 2;
    };
    let Ok(bundle) = Bundle::open(SITE, DIGEST) else {
        ferrix_rt::notice!("fg-files: the bundle's digest or shape is wrong");
        return 3;
    };
    ferrix_rt::notice!(
        "fg-files start {}: bundle opened by its digest, {} files",
        unit.generation,
        bundle.len()
    );
    let mut message = vec![0_u8; 65_536];
    loop {
        let _ = link.wait_one(Signals::READABLE | Signals::PEER_CLOSED, Deadline::Never);
        let length = match read(&link, &mut message) {
            Ok(Some((length, _))) => length,
            Ok(None) => continue,
            Err(why) => {
                ferrix_rt::notice!("fg-files: {why}");
                return 4;
            }
        };
        let fetched = match wire::read_fetch(message.get(..length).unwrap_or(&[])) {
            Ok(request) => bundle.fetch(&Fetch {
                segments: &request.segments,
                directory: request.directory,
                hidden: request.hidden,
                if_none_match: request.if_none_match.as_deref(),
            }),
            Err(_) => Fetched::NotFound,
        };
        for part in wire::answer(&fetched) {
            if link.write(&part).is_err() {
                return 5;
            }
        }
    }
}
