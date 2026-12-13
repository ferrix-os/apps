//! Native signing channel, TLS clock and certificate loader shared by TCP and QUIC.
use crate::certificates;
use alloc::{vec, vec::Vec};
use ferrgate_crypto::{Random, RandomFailed};
use ferrgate_keyproto::{ChannelError, KeyChannel, MAX_RESPONSE};
use ferrgate_unit::{Unit, now, read};
use ferrix_rt::{
    Kernel,
    native::{
        Signals,
        channel::Channel,
        handle::{Deadline, Object as _},
        lift_calls,
    },
};
use rustls::{pki_types::UnixTime, time_provider::TimeProvider};
const MOST_CHAIN: usize = 65536;
/// The kernel's generator.
#[derive(Debug)]
pub struct KernelRandom;

impl Random for KernelRandom {
    fn fill(&self, out: &mut [u8]) -> Result<(), RandomFailed> {
        lift_calls::random_fill(Kernel, out).map_err(|_| RandomFailed)
    }
}

/// Process-wide generator.
pub static RANDOM: KernelRandom = KernelRandom;

/// No clock: TLS gets no time of day. Ferrix's wall clock (`CLOCK_READ` 1,
/// NATIVE-SERVICES.md §8, NS-11a) is untrusted and answers only the `Date`
/// header (ledger 12243 W8); before NS-11a this read was refused, so TLS has
/// always run without one. A trusted clock for TLS is ND-6's.
#[derive(Debug)]
pub struct KernelClock;

impl TimeProvider for KernelClock {
    fn current_time(&self) -> Option<UnixTime> {
        None
    }
}

/// The key holder over the `keys` link: one request, one answer.
#[derive(Debug)]
pub struct Keys(pub Channel<Kernel>);

impl KeyChannel for Keys {
    fn call(&self, request: &[u8]) -> Result<Vec<u8>, ChannelError> {
        self.0.write(request).map_err(|_| ChannelError)?;
        let deadline = now().saturating_add(10_000_000_000);
        let mut answer = vec![0_u8; MAX_RESPONSE];
        loop {
            match read(&self.0, &mut answer) {
                Ok(Some((length, _))) => {
                    answer.truncate(length);
                    return Ok(answer);
                }
                Ok(None) if now() < deadline => {
                    let _ = self.0.wait_one(
                        Signals::READABLE | Signals::PEER_CLOSED,
                        Deadline::At(deadline),
                    );
                }
                _ => return Err(ChannelError),
            }
        }
    }
}

/// The certificate chain: the public file handed second (after the
/// configuration), leaf first. A public file has no digest in the row:
/// what it holds is checked against the key by the handshake's peer.
pub fn chain(unit: &Unit) -> Option<Vec<Vec<u8>>> {
    let Some(file) = unit.handed.get(1) else {
        ferrix_rt::notice!("TLS identity: no certificate chain was handed to it");
        return None;
    };
    let size = file
        .size()
        .ok()
        .and_then(|size| usize::try_from(size).ok())
        .unwrap_or(0)
        .min(MOST_CHAIN);
    let mut bytes = vec![0_u8; size];
    file.read(&mut bytes, 0).ok()?;
    let end = bytes
        .iter()
        .rposition(|&byte| byte != 0)
        .map_or(0, |last| last.saturating_add(1));
    let text = core::str::from_utf8(bytes.get(..end).unwrap_or(&[])).ok()?;
    let chain = certificates(text);
    if chain.is_empty() {
        ferrix_rt::notice!("TLS identity: the handed chain holds no certificate");
        return None;
    }
    Some(chain)
}
