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
use alloc::vec::Vec;

use ferrgate_bundle::Bundle;
use ferrgate_files::{Fetch, Fetched, Files as _, wire};
use ferrgate_heap as _;
use ferrgate_latest::What;
use ferrgate_unit::{ASK_EVERY, Facts, Unit, newer, now, read};
use ferrix_rt::Kernel;
use ferrix_rt::native::Signals;
use ferrix_rt::native::channel::Channel;
use ferrix_rt::native::handle::{Deadline, Object as _};

ferrix_rt::entry!(main);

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
    // Where a newer site than the image's comes from, if from anywhere; then
    // this unit's facts go there too.
    let content = unit.end("content");
    let Some(site) = ferrgate_unit::handed_bundle(&unit, 1, "fg-files") else {
        return 3;
    };
    if Bundle::open(site, &digest).is_err() {
        ferrix_rt::notice!("fg-files: the bundle is not the plan's, or its shape is wrong");
        return 3;
    }
    let mut served = Served {
        link,
        content,
        facts: unit.facts(),
        message: vec![0_u8; 65_536],
        counts: [0; 4],
        version: 0,
        ask_at: 0,
    };
    ferrix_rt::notice!(
        "fg-files start {}: bundle opened by the plan's digest",
        unit.generation
    );
    let mut next = match served.serve(site, &digest) {
        Ok(newer) => newer,
        Err(code) => return code,
    };
    loop {
        let digest = ferrix_sha256::digest(&next);
        ferrix_rt::notice!("fg-files: serves the site of {}", served.version);
        next = match served.serve(&next, &digest) {
            Ok(newer) => newer,
            Err(code) => return code,
        };
    }
}

/// The unit's links, and what it counts.
struct Served {
    link: Channel<Kernel>,
    content: Option<Channel<Kernel>>,
    facts: Facts,
    message: Vec<u8>,
    /// Files sent, copies found current, names not there, and bytes sent.
    counts: [u64; 4],
    /// The site's version: 0 is the image's own.
    version: u64,
    ask_at: u64,
}

impl Served {
    /// A newer site, if there is one and it is a bundle.
    fn newer(&mut self) -> Option<Vec<u8>> {
        let content = self.content.as_ref()?;
        if now() < self.ask_at {
            return None;
        }
        self.ask_at = now().saturating_add(ASK_EVERY);
        let (version, site) = newer(content, What::Site, self.version).ok()??;
        self.version = version;
        if Bundle::open(&site, &ferrix_sha256::digest(&site)).is_err() {
            ferrix_rt::notice!("fg-files: the site of {version} is no bundle");
            return None;
        }
        Some(site)
    }

    /// Say this unit's facts where they are heard.
    fn tell(&mut self) {
        match &self.content {
            Some(content) => {
                if let Some(message) = self.facts.message(&self.counts) {
                    let _ = content.write(&message);
                }
            }
            None => self.facts.tell(&self.counts),
        }
    }

    /// Serve `site` until there is a newer one, or what this unit ends with.
    fn serve(&mut self, site: &[u8], digest: &[u8; 32]) -> Result<Vec<u8>, i32> {
        let bundle = Bundle::open(site, digest).map_err(|_| 3)?;
        loop {
            self.tell();
            if let Some(site) = self.newer() {
                return Ok(site);
            }
            let until = if self.facts.told() || self.content.is_some() {
                Deadline::At(now().saturating_add(1_000_000_000))
            } else {
                Deadline::Never
            };
            let _ = ferrgate_unit::asleep(|| {
                self.link
                    .wait_one(Signals::READABLE | Signals::PEER_CLOSED, until)
            });
            match read(&self.link, &mut self.message) {
                Ok(Some((length, _))) => self.answer(&bundle, length)?,
                Ok(None) => {}
                Err(why) => {
                    ferrix_rt::notice!("fg-files: {why}");
                    return Err(4);
                }
            }
        }
    }

    /// Answer the fetch in the message's first `length` bytes.
    fn answer(&mut self, bundle: &Bundle<'_>, length: usize) -> Result<(), i32> {
        let message = self.message.get(..length).unwrap_or(&[]);
        let Ok((ticket, request)) = wire::split(message) else {
            return Ok(());
        };
        let fetched = match wire::read_fetch(request) {
            Ok(request) => bundle.fetch(&Fetch {
                segments: &request.segments,
                directory: request.directory,
                hidden: request.hidden,
                if_none_match: request.if_none_match.as_deref(),
                accepts: request.accepts,
            }),
            Err(_) => Fetched::NotFound,
        };
        let [sent, current, missing, bytes] = &mut self.counts;
        let count = match &fetched {
            Fetched::Found { contents, .. } => {
                *bytes = bytes.saturating_add(u64::try_from(contents.len()).unwrap_or(0));
                sent
            }
            Fetched::NotModified { .. } => current,
            _ => missing,
        };
        *count = count.saturating_add(1);
        for part in wire::answer(&fetched) {
            let tagged = wire::tagged(ticket, &part).map_err(|_| 5)?;
            self.link.write(&tagged).map_err(|_| 5)?;
        }
        Ok(())
    }
}
