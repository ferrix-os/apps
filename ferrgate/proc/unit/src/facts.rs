//! What a unit says of itself, once a second, to a unit that shows it
//! (`fg-status`): counts, never a name, an address or a path. The message is
//! `FACT`, then up to [`MOST_FACTS`] little-endian `u64`s: [`COMMON`]'s, which
//! every unit says alike, then its own counters in an order its reader knows.

use alloc::vec::Vec;

/// What every unit says first: the memory its job holds, that job's limit, how
/// long the unit has run in milliseconds, the most memory seen held as it said
/// so, the kernel objects its job holds, how many charges its job's limits
/// refused, how often the unit woke from a sleep, how long it was not asleep in
/// milliseconds (its work, and any wait for a processor), and which start of
/// the service this is.
pub const COMMON: [&str; 9] = [
    "memory",
    "limit",
    "uptimeMs",
    "peak",
    "objects",
    "quotaRefusals",
    "wakes",
    "awakeMs",
    "start",
];

/// The most numbers in a message.
pub const MOST_FACTS: usize = 32;
/// The longest message.
pub const FACTS_BYTES: usize = 4 + 8 * MOST_FACTS;
/// Every sender's end is a link of this prefix, `facts-net` and so on.
pub const FACTS_LINK: &str = "facts-";

const MAGIC: [u8; 4] = *b"FACT";

/// What a unit says on its `facts-` link that is not its own facts.
pub const FOR: &[u8] = b"FOR ";

/// Lines of the access log, on their way to whoever keeps them: this, then the
/// lines.
pub const LOG: &[u8] = b"LOG ";

/// The message for `lines`.
#[must_use]
pub fn encode_log(lines: &[u8]) -> Vec<u8> {
    [LOG, lines].concat()
}

/// `facts`' message of the unit `name`, said by another in its place: that one
/// has no link to who shows them.
#[must_use]
pub fn encode_for(name: &str, facts: &[u8]) -> Vec<u8> {
    [FOR, name.as_bytes(), b"\0", facts].concat()
}

/// Read one: the unit's name, and its facts.
#[must_use]
pub fn decode_for(bytes: &[u8]) -> Option<(&str, Vec<u64>)> {
    let bytes = bytes.strip_prefix(FOR)?;
    let end = bytes.iter().position(|&byte| byte == 0)?;
    let name = core::str::from_utf8(bytes.get(..end)?).ok()?;
    Some((name, decode_facts(bytes.get(end.checked_add(1)?..)?)?))
}

/// The message for `facts`, the ones past [`MOST_FACTS`] left out.
#[must_use]
pub fn encode_facts(facts: &[u64]) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    for fact in facts.iter().take(MOST_FACTS) {
        out.extend_from_slice(&fact.to_le_bytes());
    }
    out
}

/// A message's numbers, or `None` for bytes that are not one.
#[must_use]
pub fn decode_facts(bytes: &[u8]) -> Option<Vec<u64>> {
    let (numbers, rest) = bytes.strip_prefix(&MAGIC)?.as_chunks::<8>();
    (rest.is_empty() && numbers.len() <= MOST_FACTS)
        .then(|| numbers.iter().map(|one| u64::from_le_bytes(*one)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn facts_go_and_come_back_and_nothing_else_does() {
        for facts in [&[][..], &[1, u64::MAX, 3], &[7; MOST_FACTS]] {
            let message = encode_facts(facts);
            assert!(message.len() <= FACTS_BYTES);
            assert_eq!(decode_facts(&message).as_deref(), Some(facts));
        }
        let message = encode_facts(&[1, 2]);
        assert_eq!(decode_facts(&message[..11]), None, "cut short");
        assert_eq!(decode_facts(b"FACX"), None);
        let other = encode_for("files", &message);
        assert_eq!(decode_for(&other), Some(("files", vec![1, 2])));
        assert_eq!(decode_for(&other[..12]), None);
        assert_eq!(decode_for(&message), None);
        let mut long = encode_facts(&[0; MOST_FACTS]);
        long.extend_from_slice(&[0; 8]);
        assert_eq!(decode_facts(&long), None, "one too many");
    }
}
