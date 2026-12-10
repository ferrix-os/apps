//! `fg-super`, ferrgate's supervisor (`docs/PROCESSES.md` §2-§5): a unit the
//! partition manager starts from a measured description row.
//!
//! The skeleton of MVP.2. Until Ferrix's NS-4a makes manifest units into
//! service rows, nothing starts it under `max`, and the bootstrap that would
//! carry its job, its handed images and its links does not exist; so it says
//! what it would start, in order, and ends. The decisions it will act on are
//! the lib target's ([`ferrgate_super`]), host-tested.

#![no_std]
#![no_main]

use ferrgate_super::{Kind, line};

ferrix_rt::entry!(main);

/// Say what would start, and end.
fn main(bootstrap: ferrix_rt::Bootstrap) -> i32 {
    let mut text = [0_u8; line::MAX];
    let mut say = |kind: Option<Kind>, event: &str, detail: &str| {
        let length = line::write(kind, event, detail, &mut text);
        let written = text.get(..length).unwrap_or(&[]);
        ferrix_rt::notice!("{}", core::str::from_utf8(written).unwrap_or("ferrgate: ?"));
    };
    let detail = if bootstrap.is_some() {
        "bootstrap channel present"
    } else {
        "no bootstrap channel: not started as a service row"
    };
    say(None, "start", detail);
    for kind in Kind::START_ORDER {
        say(Some(kind), "would-start", kind.image());
    }
    say(None, "end", "skeleton: no children are built before NS-4a");
    0
}
