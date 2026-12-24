//! `fg-files` (`docs/PROCESSES.md` §4.1): a unit of the service that answers
//! `fg-http`'s fetches from the sealed bundle, on its `files` link, and holds
//! nothing else: no network, no key. Its bundle is the sealed data file
//! handed to it after the configuration (ledger 11576 M2), mapped read-only
//! and checked once, at start, by the digest the plan's static service
//! names: a bundle that is not the plan's is never served. Every segment of
//! every fetch is checked again here.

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

/// The most bytes of a bundle mapped.
const MOST_BUNDLE: usize = 268_435_456;

fn main(bootstrap: ferrix_rt::Bootstrap) -> i32 {
    let mut unit = match Unit::start(bootstrap) {
        Ok(unit) => unit,
        Err(why) => {
            ferrix_rt::notice!("fg-files: {why}");
            return 1;
        }
    };
    let Some(config) = ferrgate_unit::plan(&unit, "fg-files") else {
        return 5;
    };
    let Some((digest, _hidden)) = ferrgate_unit::config::static_files(&config) else {
        ferrix_rt::notice!("fg-files: the plan has no static service");
        return 5;
    };
    let Some(link) = unit.end("files") else {
        ferrix_rt::notice!("fg-files: no `files` link");
        return 2;
    };
    let Some(site) = handed_bundle(&unit) else {
        return 3;
    };
    let Ok(bundle) = Bundle::open(site, &digest) else {
        ferrix_rt::notice!("fg-files: the bundle is not the plan's, or its shape is wrong");
        return 3;
    };
    ferrix_rt::notice!(
        "fg-files start {}: bundle opened by the plan's digest, {} files",
        unit.generation,
        bundle.len()
    );
    let mut facts = unit.facts();
    let mut message = vec![0_u8; 65_536];
    let mut fetched_files = 0_u64;
    loop {
        facts.tell(&[fetched_files]);
        let until = if facts.told() {
            Deadline::At(ferrgate_unit::now().saturating_add(1_000_000_000))
        } else {
            Deadline::Never
        };
        let _ = link.wait_one(Signals::READABLE | Signals::PEER_CLOSED, until);
        let length = match read(&link, &mut message) {
            Ok(Some((length, _))) => length,
            Ok(None) => continue,
            Err(why) => {
                ferrix_rt::notice!("fg-files: {why}");
                return 4;
            }
        };
        let Ok((ticket, request)) = wire::split(message.get(..length).unwrap_or(&[])) else {
            continue;
        };
        let fetched = match wire::read_fetch(request) {
            Ok(request) => bundle.fetch(&Fetch {
                segments: &request.segments,
                directory: request.directory,
                hidden: request.hidden,
                if_none_match: request.if_none_match.as_deref(),
            }),
            Err(_) => Fetched::NotFound,
        };
        fetched_files = fetched_files.saturating_add(1);
        for part in wire::answer(&fetched) {
            let Ok(tagged) = wire::tagged(ticket, &part) else {
                return 5;
            };
            if link.write(&tagged).is_err() {
                return 5;
            }
        }
    }
}

/// The bundle: the sealed data file handed after the configuration, mapped
/// read-only, cut to the length its header says (the rest of its last page
/// is zero).
fn handed_bundle(unit: &Unit) -> Option<&'static [u8]> {
    let Some(file) = unit.handed.get(1) else {
        ferrix_rt::notice!("fg-files: no bundle was handed to it");
        return None;
    };
    let size = file
        .size()
        .ok()
        .and_then(|size| usize::try_from(size).ok())
        .filter(|&size| size > 0 && size <= MOST_BUNDLE)?;
    let Ok(pages) = ferrgate_shm::Region::map_read(file, size) else {
        ferrix_rt::notice!("fg-files: the bundle did not map read-only");
        return None;
    };
    let Some(length) = ferrgate_bundle::length(pages) else {
        ferrix_rt::notice!("fg-files: the handed file is not a bundle");
        return None;
    };
    let (bundle, rest) = pages.split_at_checked(length)?;
    if rest.iter().any(|&byte| byte != 0) {
        ferrix_rt::notice!("fg-files: bytes after the bundle");
        return None;
    }
    Some(bundle)
}
