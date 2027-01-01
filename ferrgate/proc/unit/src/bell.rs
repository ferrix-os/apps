//! The packets of a unit's bell, told apart by their keys: its links' and, in
//! a unit on netd's ring, netd's doorbells, which come to the same port.

/// Where the links' keys begin. netd's are small numbers
/// (`ferrix_netring::BELL_SUBMIT` and `BELL_COMPLETE`): taken for a link's
/// place, each of its doorbells armed one wait more on that link, until
/// every message there woke the unit some eighty times.
const LINKS: u64 = 1 << 32;

/// The key of the link at place `at`.
#[must_use]
pub fn link_key(at: usize) -> u64 {
    LINKS.saturating_add(u64::try_from(at).unwrap_or(u64::MAX))
}

/// The place of the link whose key `key` is, if it is a link's.
#[must_use]
pub fn link_of(key: u64) -> Option<usize> {
    usize::try_from(key.checked_sub(LINKS)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_links_key_is_its_place_and_no_small_number() {
        for at in [0, 1, 2, 5, 1_000] {
            assert_eq!(link_of(link_key(at)), Some(at));
        }
        for key in [0, 1, 2, 5, LINKS - 1] {
            assert_eq!(link_of(key), None);
        }
    }
}
