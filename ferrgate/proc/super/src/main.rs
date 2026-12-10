//! `fg-super`, ferrgate's supervisor (`docs/PROCESSES.md` §2-§5): a unit the
//! partition manager starts from a measured description row.
//!
//! Until Ferrix's NS-4a makes manifest units into service rows, nothing
//! starts it so under `max`. Started from a shell instead (no bootstrap
//! channel), it runs its self-test ([`ferrgate_super::selftest`]): a bundle
//! built in memory, requests answered by `fg-http`'s and `fg-files`' code, a
//! line for each check and `ferrgate[super]: self-test PASS` or `FAIL` last,
//! on standard output and the log; its exit status is 0 only for PASS.
//! Started with a bootstrap channel, it says what it would start and ends:
//! building children waits for NS-4a's rows.

#![no_std]
#![no_main]

use ferrgate_heap as _;
use ferrgate_super::{Kind, line, selftest};

ferrix_rt::entry!(main);

/// Standard output, as a shell leaves it.
const STDOUT: usize = 1;

/// Write a line for `kind`'s `event` with `detail`, to the log and to
/// standard output.
fn say(kind: Option<Kind>, event: &str, detail: &str) {
    let mut text = [0_u8; line::MAX];
    let length = line::write(kind, event, detail, &mut text);
    let written = text.get(..length).unwrap_or(&[]);
    ferrix_rt::notice!("{}", core::str::from_utf8(written).unwrap_or("ferrgate: ?"));
    let _ = ferrix_rt::linux::write(STDOUT, written);
    let _ = ferrix_rt::linux::write(STDOUT, b"\n");
}

/// The self-test, or what a service row would start.
fn main(bootstrap: ferrix_rt::Bootstrap) -> i32 {
    if bootstrap.is_some() {
        say(None, "start", "service row: skeleton");
        for kind in Kind::START_ORDER {
            say(Some(kind), "would-start", kind.image());
        }
        say(None, "end", "skeleton: no children are built before NS-4a");
        return 0;
    }
    let checks = selftest::run();
    let mut passed = true;
    for check in &checks {
        passed &= check.passed;
        say(
            None,
            "self-test",
            if check.passed { check.name } else { "FAILED:" },
        );
        if !check.passed {
            say(None, "self-test", check.name);
        }
    }
    if passed {
        say(None, "self-test", "PASS");
        0
    } else {
        say(None, "self-test", "FAIL");
        1
    }
}
