//! The tables an index names (RFC 7541 §2.3): the static table, indices 1 to
//! 61, and the dynamic table after it, newest first.

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use crate::field::field_size;
use crate::tables::STATIC;

/// The static table's length: dynamic entries start after it.
pub(crate) const STATIC_LEN: usize = STATIC.len();

/// The static entry at `index` (1 to 61).
pub(crate) fn static_entry(index: usize) -> Option<(&'static [u8], &'static [u8])> {
    STATIC.get(index.checked_sub(1)?).copied()
}

/// What the static table holds of a field: a full match's index, or else a
/// name match's.
pub(crate) fn static_find(name: &[u8], value: &[u8]) -> (Option<usize>, Option<usize>) {
    let mut by_name = None;
    for (at, &(entry_name, entry_value)) in STATIC.iter().enumerate() {
        if entry_name == name {
            let index = at.saturating_add(1);
            if entry_value == value {
                return (Some(index), Some(index));
            }
            by_name = by_name.or(Some(index));
        }
    }
    (None, by_name)
}

/// A dynamic table (RFC 7541 §2.3.2, §4): entries newest first, its size
/// the sum of theirs, never above its capacity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    entries: VecDeque<(Vec<u8>, Vec<u8>)>,
    size: usize,
    capacity: usize,
}

impl Table {
    /// An empty table of `capacity` bytes.
    #[must_use]
    pub fn new(capacity: usize) -> Table {
        Table {
            entries: VecDeque::new(),
            size: 0,
            capacity,
        }
    }

    /// How many entries it holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether it holds none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Its size: each entry's name, value and 32 (RFC 7541 §4.1).
    #[must_use]
    pub fn size(&self) -> usize {
        self.size
    }

    /// Its maximum size, as the last size update set it.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Entry `at`, 0 the newest: its name and value.
    #[must_use]
    pub fn get(&self, at: usize) -> Option<(&[u8], &[u8])> {
        self.entries
            .get(at)
            .map(|(name, value)| (name.as_slice(), value.as_slice()))
    }

    /// The entries, newest first.
    pub fn iter(&self) -> impl Iterator<Item = (&[u8], &[u8])> {
        self.entries
            .iter()
            .map(|(name, value)| (name.as_slice(), value.as_slice()))
    }

    /// The entry an HPACK index names, static or dynamic.
    pub(crate) fn lookup(&self, index: usize) -> Option<(&[u8], &[u8])> {
        if index <= STATIC_LEN {
            static_entry(index)
        } else {
            self.get(index.checked_sub(STATIC_LEN.saturating_add(1))?)
        }
    }

    /// What it holds of a field, as HPACK indices: a full match's, and a name
    /// match's.
    pub(crate) fn find(&self, name: &[u8], value: &[u8]) -> (Option<usize>, Option<usize>) {
        let mut by_name = None;
        for (at, (entry_name, entry_value)) in self.entries.iter().enumerate() {
            if entry_name.as_slice() == name {
                let index = at.saturating_add(STATIC_LEN).saturating_add(1);
                if entry_value.as_slice() == value {
                    return (Some(index), Some(index));
                }
                by_name = by_name.or(Some(index));
            }
        }
        (None, by_name)
    }

    /// Sets its maximum size, evicting the oldest entries until it fits
    /// (RFC 7541 §4.3).
    pub(crate) fn set_capacity(&mut self, capacity: usize) {
        self.capacity = capacity;
        self.evict_to(capacity);
    }

    /// Adds an entry (RFC 7541 §4.4): the oldest entries are evicted until it
    /// fits; one larger than the capacity empties the table and is not kept.
    pub(crate) fn insert(&mut self, name: Vec<u8>, value: Vec<u8>) {
        let size = field_size(name.len(), value.len());
        let Some(room) = self.capacity.checked_sub(size) else {
            self.entries.clear();
            self.size = 0;
            return;
        };
        self.evict_to(room);
        self.entries.push_front((name, value));
        self.size = self.size.saturating_add(size);
    }

    fn evict_to(&mut self, limit: usize) {
        while self.size > limit {
            let Some((name, value)) = self.entries.pop_back() else {
                self.size = 0;
                break;
            };
            self.size = self
                .size
                .saturating_sub(field_size(name.len(), value.len()));
        }
    }
}
