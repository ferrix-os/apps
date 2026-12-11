//! `fg-super`, ferrgate's supervisor (`docs/PROCESSES.md` §2-§5): a unit the
//! partition manager starts from a measured description row.
//!
//! Until Ferrix's NS-4a makes manifest units into service rows, nothing
//! starts it so under `max`. Started from a shell instead (no bootstrap
//! channel), it runs its self-test ([`ferrgate_super::selftest`]): a bundle
//! built in memory, requests answered by `fg-http`'s and `fg-files`' code, a
//! line for each check and `ferrgate[super]: self-test PASS` or `FAIL` last,
//! on standard output; its exit status is 0 only for PASS.
//! Started with a bootstrap channel, it says what it would start and ends:
//! building children waits for NS-4a's rows.

#![no_std]
#![no_main]

use ferrgate_heap as _;
use ferrgate_ring::{Kind as Record, MOST_PAYLOAD, Reader, Shared, Writer};
use ferrgate_shm::Region;
use ferrgate_super::{Kind, line, selftest};
use ferrix_rt::native::Requested;

ferrix_rt::entry!(main);

/// Standard output, as a shell leaves it.
const STDOUT: usize = 1;

/// Where a line goes.
#[derive(Clone, Copy)]
enum To {
    /// The log: a service row's lines.
    Log,
    /// Standard output: the self-test's, for the shell that started it.
    Shell,
}

/// Write a line for `kind`'s `event` with `detail`.
fn say(to: To, kind: Option<Kind>, event: &str, detail: &str) {
    let mut text = [0_u8; line::MAX];
    let length = line::write(kind, event, detail, &mut text);
    let written = text.get(..length).unwrap_or(&[]);
    match to {
        To::Log => {
            ferrix_rt::notice!("{}", core::str::from_utf8(written).unwrap_or("ferrgate: ?"));
        }
        To::Shell => {
            let _ = ferrix_rt::linux::write(STDOUT, written);
            let _ = ferrix_rt::linux::write(STDOUT, b"\n");
        }
    }
}

/// The ring's capacity in the VMO check.
const RING: usize = 4096;

/// fgring over a real VMO: made and mapped by the reading side, its handle
/// duplicated and mapped again by the writing side, as two processes do, and
/// records of every size up to a wrap passed through it and compared.
fn ring_over_vmo() -> Result<(), &'static str> {
    let reading = Region::create(RING).map_err(|error| match error {
        ferrgate_shm::Error::Size => "size",
        ferrgate_shm::Error::Kernel => "vmo-create-or-map",
    })?;
    let bytes = ferrgate_shm::size_for(RING).ok_or("size")?;
    let copy = reading
        .vmo()
        .duplicate(Requested::Same)
        .map_err(|_| "vmo-duplicate")?;
    let writing = Region::map(copy, bytes).map_err(|_| "second-map")?;
    let mut read_side = Shared(reading.words());
    let mut write_side = Shared(writing.words());
    // The two mappings are one memory, or no ring can join two processes.
    let probe = 0x6667_7269_6e67_0001_u64;
    if let (Some(first), Some(second)) = (reading.words().get(60), writing.words().get(60)) {
        first.store(probe, core::sync::atomic::Ordering::SeqCst);
        if second.load(core::sync::atomic::Ordering::SeqCst) != probe {
            return Err("two-mappings-not-shared");
        }
        first.store(0, core::sync::atomic::Ordering::SeqCst);
    }
    let mut reader = Reader::create(&mut read_side, RING).map_err(|_| "ring-create")?;
    let mut writer = Writer::attach(&write_side).map_err(|_| "ring-attach")?;
    let mut buffer = [0_u8; MOST_PAYLOAD];
    let mut payload = [0_u8; 1000];
    for round in 0..64_u32 {
        let length = usize::try_from(round.wrapping_mul(37) % 1000).unwrap_or(0);
        for (at, byte) in payload.iter_mut().enumerate() {
            *byte = u8::try_from(at % 251).unwrap_or(0) ^ u8::try_from(round % 256).unwrap_or(0);
        }
        let sent = payload.get(..length).unwrap_or(&[]);
        if writer.send(&mut write_side, round, Record::Data, sent) != Ok(true) {
            return Err("ring-send");
        }
        match reader.receive(&mut read_side, &mut buffer) {
            Ok(Some(got)) if got.connection == round && buffer.get(..got.length) == Some(sent) => {}
            _ => return Err("ring-receive"),
        }
    }
    Ok(())
}

/// The self-test, or what a service row would start.
fn main(bootstrap: ferrix_rt::Bootstrap) -> i32 {
    if bootstrap.is_some() {
        say(To::Log, None, "start", "service row: skeleton");
        for kind in Kind::START_ORDER {
            say(To::Log, Some(kind), "would-start", kind.image());
        }
        say(
            To::Log,
            None,
            "end",
            "skeleton: no children are built before NS-4a",
        );
        return 0;
    }
    let checks = selftest::run();
    let mut passed = true;
    for check in &checks {
        passed &= check.passed;
        say(
            To::Shell,
            None,
            "self-test",
            if check.passed { check.name } else { "FAILED:" },
        );
        if !check.passed {
            say(To::Shell, None, "self-test", check.name);
        }
    }
    // Not counted toward PASS: a shell-started program is not a service
    // row, and under max its two mappings of one VMO were found not to share
    // their pages (d11f-p5-start-2), which a ring between two service units
    // needs. Said either way, for the platform's owners.
    match ring_over_vmo() {
        Ok(()) => say(To::Shell, None, "self-test", "ring-over-vmo"),
        Err(step) => say(
            To::Shell,
            None,
            "self-test ring-over-vmo NOT HELD here, at",
            step,
        ),
    }
    if passed {
        say(To::Shell, None, "self-test", "PASS");
        0
    } else {
        say(To::Shell, None, "self-test", "FAIL");
        1
    }
}
