//! `fg-status`, a unit of the service (`lib.rs`): it hears the other units'
//! facts and answers `fg-http`'s requests with them, and `fg-quic`'s questions
//! on the `figures` link, which brings that unit's facts too.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use ferrgate_heap as _;
use ferrgate_http1::HttpDate;
use ferrgate_proxy_unit::{CHUNK, MOST_REQUEST, answer, chunk, read_cancel, read_request};
use ferrgate_status_unit::{Heard, History, Proofs, asked_name, closes, figures, respond};
use ferrgate_unit::{Bell, LOG, Unit, decode_facts, decode_for, now, read, wall_seconds};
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
    let direct = unit.end("figures");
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
    for name in ["files", "quic", "status"] {
        if units.iter().any(|unit| unit.name == name) {
            continue;
        }
        units.push(Heard {
            name: name.into(),
            facts: Vec::new(),
            at: 0,
        });
    }
    let mut own = unit.facts();
    let mut history = History::default();
    let mut bell = Bell::new(links.len().saturating_add(2))?;
    let mut message = vec![0_u8; MOST_REQUEST];
    let mut facts = vec![0_u8; 65_536];
    let mut proofs = Proofs::default();
    let mut samples = 0_u64;
    let keeper = units
        .iter()
        .position(|unit| unit.name == "keys")
        .and_then(|at| links.get(at));
    let mut relay_lost = 0_u64;
    loop {
        let millis = now().checked_div(1_000_000).unwrap_or(0);
        let mut others: Vec<(String, Vec<u64>)> = Vec::new();
        // Forward from the read buffer. Never accumulate a turn's worth of logs.
        let mut forward = |batch: &[u8]| {
            if !keeper.is_some_and(|link| link.write(batch).is_ok()) {
                let count = batch.iter().filter(|&&b| b == b'\n').count();
                relay_lost = relay_lost.saturating_add(count as u64);
            }
        };
        for (unit, link) in units.iter_mut().zip(&links) {
            while let Some((length, _)) = read(link, &mut facts)? {
                let message = facts.get(..length).unwrap_or(&[]);
                if let Some(said) = decode_facts(message) {
                    unit.facts = said;
                    unit.at = millis;
                    history.note_tcp(unit);
                } else if let Some((name, said)) = decode_for(message) {
                    others.push((name.into(), said));
                } else if message.starts_with(LOG) {
                    forward(message);
                } else if unit.name == "keys" {
                    proofs.hear(message);
                }
            }
        }
        for (name, said) in others {
            hear(&mut units, &name, &said, millis);
        }
        let mut questions: Vec<Vec<u8>> = Vec::new();
        if let Some(direct) = &direct {
            while let Some((length, _)) = read(direct, &mut message)? {
                let said = message.get(..length).unwrap_or(&[]);
                match decode_facts(said) {
                    Some(facts) => hear(&mut units, "quic", &facts, millis),
                    None if said.starts_with(LOG) => forward(said),
                    None if questions.len() < 16 => questions.push(said.to_vec()),
                    None => {}
                }
            }
        }
        if let Some(this) = units.last_mut() {
            this.facts = own.common();
            this.facts.push(samples);
            this.facts.push(relay_lost);
            this.at = millis;
        }
        history.note(&units, millis);
        let named = |name: &str, samples: u64| match name {
            "now.json" => Some(figures(&units, millis, samples)),
            "history.json" => Some(history.json()),
            _ => None,
        };
        // A question is `?`, a number to repeat and a name; nothing after the
        // number is a name there is no figure for.
        if let Some(direct) = &direct {
            for asked in &questions {
                let Some((id, name)) = asked
                    .strip_prefix(b"?")
                    .and_then(|asked| asked.split_first_chunk::<8>())
                else {
                    continue;
                };
                samples = samples.saturating_add(1);
                let json = core::str::from_utf8(name)
                    .ok()
                    .and_then(|name| named(name, samples))
                    .unwrap_or_default();
                let mut answer = id.to_vec();
                answer.extend_from_slice(json.as_bytes());
                let _ = direct.write(&answer);
            }
        }
        while let Some((length, _)) = read(&proxy, &mut message)? {
            // An answer nobody wants any more has been given long since.
            if read_cancel(message.get(..length).unwrap_or(&[])).is_some() {
                continue;
            }
            let Ok(asked) = read_request(message.get(..length).unwrap_or(&[])) else {
                ferrix_rt::notice!("fg-status: a message that is not a request");
                continue;
            };
            samples = samples.saturating_add(1);
            let reads = asked.bytes.starts_with(b"GET ") || asked.bytes.starts_with(b"HEAD ");
            let date = wall_seconds().map_or(HttpDate::NO_CLOCK, HttpDate::from_unix);
            let (kind, body) = match proofs.asked(&asked.bytes) {
                Some(proof) => (
                    "application/octet-stream",
                    Some(proof)
                        .filter(|proof| !proof.is_empty())
                        .map(String::from),
                ),
                None => ("application/json", named(asked_name(&asked.bytes), samples)),
            };
            let whole = respond(reads, kind, body.as_deref(), &asked.side, &date)
                .map_err(|_| "no memory")?;
            reply(&proxy, asked.id, &whole, closes(&asked.side));
        }
        let ends: Vec<&Channel<Kernel>> = core::iter::once(&proxy)
            .chain(&direct)
            .chain(&links)
            .collect();
        bell.wait(&ends, now().saturating_add(CEILING));
    }
}

/// The unit `name` said `facts` at `millis`.
fn hear(units: &mut [Heard], name: &str, facts: &[u64], millis: u64) {
    for unit in units.iter_mut().filter(|unit| unit.name == name) {
        unit.facts = facts.to_vec();
        unit.at = millis;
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
