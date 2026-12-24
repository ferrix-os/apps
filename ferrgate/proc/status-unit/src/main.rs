//! `fg-status`, a unit of the service (`lib.rs`): it hears the other units'
//! facts and answers `fg-http`'s requests with them.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;

use ferrgate_heap as _;
use ferrgate_http1::HttpDate;
use ferrgate_proxy_unit::{CHUNK, MOST_REQUEST, answer, chunk, read_request};
use ferrgate_status_unit::{Heard, closes, figures, respond};
use ferrgate_unit::{Bell, FACTS_BYTES, Unit, decode_facts, now, read, wall_seconds};
use ferrix_rt::Kernel;
use ferrix_rt::native::channel::Channel;

ferrix_rt::entry!(main);

/// The longest sleep: a request or a unit's facts wake it before.
const CEILING: u64 = 1_000_000_000;

fn main(bootstrap: ferrix_rt::Bootstrap) -> i32 {
    match run(bootstrap) {
        Ok(never) => match never {},
        Err(why) => {
            ferrix_rt::notice!("fg-status: {why}");
            1
        }
    }
}

fn run(bootstrap: ferrix_rt::Bootstrap) -> Result<core::convert::Infallible, &'static str> {
    let mut unit = Unit::start(bootstrap)?;
    let proxy = unit.end("proxy").ok_or("no `proxy` link")?;
    let (names, links): (Vec<_>, Vec<_>) = unit.facts_of().into_iter().unzip();
    let mut units: Vec<Heard> = names
        .into_iter()
        .map(|name| Heard {
            name,
            facts: Vec::new(),
            at: 0,
        })
        .collect();
    ferrix_rt::notice!(
        "fg-status start {}: hears {} units",
        unit.generation,
        units.len()
    );
    let mut bell = Bell::new(links.len().saturating_add(1))?;
    let mut message = vec![0_u8; MOST_REQUEST];
    let mut facts = [0_u8; FACTS_BYTES];
    let mut samples = 0_u64;
    loop {
        let millis = now().checked_div(1_000_000).unwrap_or(0);
        for (unit, link) in units.iter_mut().zip(&links) {
            while let Some((length, _)) = read(link, &mut facts)? {
                if let Some(said) = decode_facts(facts.get(..length).unwrap_or(&[])) {
                    unit.facts = said;
                    unit.at = millis;
                }
            }
        }
        while let Some((length, _)) = read(&proxy, &mut message)? {
            let Ok(asked) = read_request(message.get(..length).unwrap_or(&[])) else {
                ferrix_rt::notice!("fg-status: a message that is not a request");
                continue;
            };
            samples = samples.saturating_add(1);
            let reads = asked.bytes.starts_with(b"GET ") || asked.bytes.starts_with(b"HEAD ");
            let date = wall_seconds().map_or(HttpDate::NO_CLOCK, HttpDate::from_unix);
            let json = figures(&units, millis, samples);
            let whole = respond(reads, &json, &asked.side, &date).map_err(|_| "no memory")?;
            reply(&proxy, asked.id, &whole, closes(&asked.side));
        }
        let ends: Vec<&Channel<Kernel>> = core::iter::once(&proxy).chain(&links).collect();
        bell.wait(&ends, now().saturating_add(CEILING));
    }
}

/// The answer to request `id`: its head, then its chunks, together.
fn reply(proxy: &Channel<Kernel>, id: u64, response: &[u8], close_client: bool) {
    let length = u32::try_from(response.len()).unwrap_or(u32::MAX);
    let _ = proxy.write(&answer(id, close_client, length));
    for piece in response.chunks(CHUNK) {
        let _ = proxy.write(&chunk(id, piece));
    }
}
