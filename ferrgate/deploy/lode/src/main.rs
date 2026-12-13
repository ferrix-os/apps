//! BIOS Lode front. Only the supervisor can register a writer or read JSON.
#![no_std]
#![no_main]
#![forbid(unsafe_code)]
extern crate alloc;
#[path = "../../bios/src/logwire.rs"]
mod wire;
use alloc::{collections::VecDeque, string::ToString, vec::Vec};
use ferrgate_heap as _;
use ferrix_lode_core::{
    format::{Output, write},
    record::Record,
    time::Zone,
};
use ferrix_native_abi::{handle::Handle, signals::Signals};
use ferrix_rt::{
    Kernel,
    native::{
        channel::{Channel, ReadError},
        error::Error,
        handle::{Deadline, Object, OwnedHandle},
        lift_calls,
    },
};
ferrix_rt::entry!(main);
type Wire = Channel<Kernel>;
fn clock() -> u64 {
    lift_calls::clock_read(Kernel, 0).unwrap_or_default()
}
fn render(
    data: &[u8; 32],
    seq: u64,
    writer: ferrix_rt::native::channel::Writer,
) -> Option<Vec<u8>> {
    let (status, protocol, method, route, reason, count, at) = wire::decode(data)?;
    let wall = lift_calls::clock_read(Kernel, 1)
        .unwrap_or_default()
        .saturating_mul(1_000_000);
    let mut r = Record::new(
        if status >= 500 {
            3
        } else if status >= 400 || (status == 0 && !matches!(data[9], 10 | 15 | 16)) {
            4
        } else {
            6
        },
        wall,
        clock() / 1000,
    );
    r.seqnum = seq;
    r.push("_TRANSPORT", b"ferrgate");
    r.push("FG_CHANNEL", b"web");
    r.push("_FERRIX_PROCESS", writer.process.to_string().as_bytes());
    r.push("_FERRIX_JOB", writer.job.to_string().as_bytes());
    r.push(
        "MESSAGE_ID",
        if status != 0 {
            b"ferrgate.access"
        } else {
            b"ferrgate.ops"
        },
    );
    r.push("MESSAGE", reason.as_bytes());
    r.push("FG_PROTOCOL", protocol.as_bytes());
    r.push("FG_REASON", reason.as_bytes());
    r.push("FG_MONOTONIC_US", at.to_string().as_bytes());
    if status != 0 {
        r.push("FG_STATUS", status.to_string().as_bytes());
        r.push("FG_METHOD", method.as_bytes());
        r.push("FG_ROUTER", route.as_bytes());
    } else {
        r.push("FG_COUNT", count.to_string().as_bytes());
    }
    let mut line = Vec::new();
    write(&r, Output::Json, &Zone::utc(), &mut line);
    while line.last() == Some(&10) {
        line.pop();
    }
    (line.len() <= 1024).then_some(line)
}
fn main(boot: ferrix_rt::Bootstrap) -> i32 {
    let Some(control) = boot else { return 1 };
    let mut input: Option<Wire> = None;
    let mut pending = VecDeque::new();
    let mut seq = 0u64;
    let mut retry = 0;
    loop {
        let mut tag = [0; 8];
        let mut h = [Handle::INVALID];
        match control.read(&mut tag, &mut h) {
            Ok(msg) if msg.bytes == 8 && msg.handles == 1 && tag == *b"FX-LODE1" => {
                input = Some(Wire::from_owned(OwnedHandle::from_raw(Kernel, h[0])));
            }
            Err(ReadError::Failed(Error::ShouldWait)) => {}
            _ => return 2,
        }
        // Ask to suspend successful access samples ahead of the backlog.
        // Never block a record on delivery of this hint.
        if pending.len() >= 32 {
            let at = clock();
            if at >= retry && control.write(b"FX-WARN1").is_ok() {
                retry = at.saturating_add(1_000_000_000);
            }
        }
        while let Some(line) = pending.front() {
            match control.write(Vec::as_slice(line)) {
                Ok(()) => {
                    pending.pop_front();
                }
                Err(Error::ShouldWait) => break,
                _ => return 3,
            }
        }
        if pending.len() >= 64 {
            let _ = control.wait_one(
                Signals::PEER_CLOSED,
                Deadline::At(clock().saturating_add(100_000_000)),
            );
            continue;
        }
        let Some(rx) = input.as_ref() else {
            let _ = control.wait_one(
                Signals::READABLE | Signals::PEER_CLOSED,
                if pending.is_empty() {
                    Deadline::Never
                } else {
                    Deadline::At(clock().saturating_add(100_000_000))
                },
            );
            continue;
        };
        let mut data = [0; 32];
        match rx.read_attested(&mut data, &mut []) {
            Ok((m, writer)) if m.bytes == 32 => {
                seq = seq.saturating_add(1);
                if let Some(line) = render(&data, seq, writer) {
                    pending.push_back(line);
                } else {
                    return 5;
                }
            }
            Ok(_) => return 6,
            Err(ReadError::Failed(Error::ShouldWait)) => {
                let _ = rx.wait_one(
                    Signals::READABLE | Signals::PEER_CLOSED,
                    if pending.is_empty() {
                        Deadline::Never
                    } else {
                        Deadline::At(clock().saturating_add(100_000_000))
                    },
                );
            }
            Err(ReadError::Failed(Error::PeerClosed)) => return 0,
            _ => return 4,
        }
    }
}
