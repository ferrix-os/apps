//! Stateful session resumption (`docs/TLS.md` §2.4): the sessions a client may
//! come back to, in this process's own memory.
//!
//! A ticket is rustls's random id into this store and works once; there is no
//! ticket key to steal, and what is held is bounded in number and in time. A
//! resumed handshake runs the hybrid key exchange again (`psk_dhe_ke`), so it
//! is as safe against a later quantum computer as a full one; what it saves is
//! the certificate and its signature, for which the key holder is not asked.

use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;

use ferrix_sync::SpinLock;
use rustls::ServerConfig;
use rustls::server::StoresServerSessions;
use rustls::time_provider::TimeProvider;
use zeroize::Zeroizing;

/// How long a client may come back, in seconds. rustls tells it a day: one
/// that comes later gets a full handshake.
pub const LIFETIME: u64 = 7_200;
/// How many tickets a handshake gives: a browser opens more than one
/// connection.
pub const TICKETS: usize = 2;
/// The longest session kept, in bytes: ours have no client certificate.
const MOST_SESSION: usize = 1_024;

/// Let the clients of `config` come back, up to `room` tickets at once; none
/// leaves it as it was.
///
/// `time` becomes the configuration's clock: a ticket's age is all this server
/// asks one for, so one that counts from the machine's start will do.
#[must_use]
pub fn resuming(
    config: Arc<ServerConfig>,
    time: Arc<dyn TimeProvider>,
    room: usize,
) -> Arc<ServerConfig> {
    if room == 0 {
        return config;
    }
    let mut config = Arc::unwrap_or_clone(config);
    config.session_storage = Arc::new(Sessions {
        time: Arc::clone(&time),
        room,
        held: SpinLock::new(Held::default()),
    });
    config.time_provider = time;
    config.send_tls13_tickets = TICKETS;
    config.max_tls13_tickets = TICKETS;
    Arc::new(config)
}

/// One session, and its place in the order they came.
struct Session {
    turn: u64,
    until: u64,
    value: Zeroizing<Vec<u8>>,
}

#[derive(Default)]
struct Held {
    by_id: BTreeMap<Vec<u8>, Session>,
    /// The ids, oldest first.
    order: BTreeMap<u64, Vec<u8>>,
    next: u64,
}

impl Held {
    fn remove(&mut self, id: &[u8]) -> Option<Session> {
        let session = self.by_id.remove(id)?;
        self.order.remove(&session.turn);
        Some(session)
    }
}

struct Sessions {
    time: Arc<dyn TimeProvider>,
    room: usize,
    held: SpinLock<Held>,
}

impl fmt::Debug for Sessions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sessions")
            .field("room", &self.room)
            .finish_non_exhaustive()
    }
}

impl Sessions {
    fn now(&self) -> Option<u64> {
        self.time.current_time().map(|time| time.as_secs())
    }
}

impl StoresServerSessions for Sessions {
    fn put(&self, id: Vec<u8>, value: Vec<u8>) -> bool {
        let value = Zeroizing::new(value);
        let Some(now) = self.now() else {
            return false;
        };
        if value.len() > MOST_SESSION {
            return false;
        }
        let mut held = self.held.lock();
        let _ = held.remove(&id);
        while held.by_id.len() >= self.room {
            let Some((_, oldest)) = held.order.pop_first() else {
                return false;
            };
            held.by_id.remove(&oldest);
        }
        let turn = held.next;
        held.next = turn.wrapping_add(1);
        held.order.insert(turn, id.clone());
        held.by_id.insert(
            id,
            Session {
                turn,
                until: now.saturating_add(LIFETIME),
                value,
            },
        );
        true
    }

    /// Never: a ticket works once, and only [`Self::take`] gives it.
    fn get(&self, _: &[u8]) -> Option<Vec<u8>> {
        None
    }

    fn take(&self, id: &[u8]) -> Option<Vec<u8>> {
        let now = self.now()?;
        let mut session = self.held.lock().remove(id)?;
        (now < session.until).then(|| core::mem::take(&mut *session.value))
    }

    fn can_cache(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::{AtomicU64, Ordering};
    use core::time::Duration;
    use rustls::pki_types::UnixTime;

    #[derive(Debug)]
    struct Clock(AtomicU64);

    impl TimeProvider for Clock {
        fn current_time(&self) -> Option<UnixTime> {
            let seconds = self.0.load(Ordering::Relaxed);
            Some(UnixTime::since_unix_epoch(Duration::from_secs(seconds)))
        }
    }

    fn sessions(room: usize) -> (Arc<Clock>, Sessions) {
        let clock = Arc::new(Clock(AtomicU64::new(1_000)));
        let sessions = Sessions {
            time: clock.clone(),
            room,
            held: SpinLock::new(Held::default()),
        };
        (clock, sessions)
    }

    #[test]
    fn a_session_is_given_once_and_not_after_its_time() {
        let (clock, sessions) = sessions(10);
        assert!(sessions.put(b"a".to_vec(), b"one".to_vec()));
        assert!(sessions.put(b"b".to_vec(), b"two".to_vec()));
        assert_eq!(sessions.get(b"a"), None);
        assert_eq!(sessions.take(b"a").as_deref(), Some(&b"one"[..]));
        assert_eq!(sessions.take(b"a"), None);
        clock.0.store(1_000 + LIFETIME, Ordering::Relaxed);
        assert_eq!(sessions.take(b"b"), None);
        assert!(!sessions.put(b"c".to_vec(), alloc::vec![0; MOST_SESSION + 1]));
    }

    #[test]
    fn the_oldest_makes_room() {
        let (_, sessions) = sessions(3);
        for id in 0..10_u8 {
            assert!(sessions.put(alloc::vec![id], alloc::vec![id]));
            // One put again is the newest again.
            assert!(sessions.put(b"kept".to_vec(), b"kept".to_vec()));
        }
        let held = sessions.held.lock();
        assert_eq!((held.by_id.len(), held.order.len()), (3, 3));
        drop(held);
        assert_eq!(sessions.take(&[7]), None);
        assert!(sessions.take(&[8]).is_some() && sessions.take(&[9]).is_some());
        assert!(sessions.take(b"kept").is_some());
    }
}
