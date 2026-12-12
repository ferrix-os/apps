//! HPACK's Huffman code (RFC 7541 §5.2, Appendix B).
//!
//! Decoding is by a table built at compile time from the code: the code's
//! tree has 257 leaves and so 256 inner nodes, and a decoder's state is the
//! inner node it stands at. For each state and each 4 bits of input the table
//! gives the next state and the symbol, if one, those bits complete (the
//! shortest code is 5 bits, so 4 bits complete at most one), or that they
//! reach `EOS`. A string may end only at a node whose path from the root is
//! all ones and at most 7 long: padding that is the start of `EOS`'s code.

use alloc::vec::Vec;

use crate::error::Error;
use crate::tables::HUFFMAN;

/// The symbol that ends a string, never sent inside one.
const EOS: u16 = 256;
/// A child that is a leaf: `LEAF + symbol`.
const LEAF: u16 = 0x8000;
/// A child not yet made.
const NONE: u16 = u16::MAX;

/// A step of the decoding table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Step {
    /// The state after it.
    pub next: u8,
    /// The symbol it completes, when [`Step::EMIT`] is set.
    pub symbol: u8,
    /// [`Step::EMIT`] and [`Step::FAIL`].
    pub flags: u8,
}

impl Step {
    /// The step completes `symbol`.
    pub const EMIT: u8 = 1;
    /// The step reaches `EOS`.
    pub const FAIL: u8 = 2;
    const EMPTY: Step = Step {
        next: 0,
        symbol: 0,
        flags: 0,
    };
}

/// How a string may end at a state.
const END_OK: u8 = 0;
const END_TOO_LONG: u8 = 1;
const END_NOT_EOS: u8 = 2;

/// The decoding table and, per state, how a string may end there.
struct Tables {
    steps: [Step; 4096],
    ends: [u8; 256],
}

/// Builds [`Tables`] from the code. Run by the compiler alone: an index out
/// of bounds, an overflow or a code that is not a complete prefix code fails
/// the build, never a run.
#[allow(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "const evaluation: a bad index or overflow is a build error"
)]
const fn build() -> Tables {
    // The tree: each inner node's two children.
    let mut children = [[NONE; 2]; 256];
    let mut depth = [0u8; 256];
    let mut ones = [false; 256];
    ones[0] = true;
    let mut nodes = 1usize;
    let mut symbol = 0usize;
    while symbol < HUFFMAN.len() {
        let (code, length) = HUFFMAN[symbol];
        let mut node = 0usize;
        let mut bit = length;
        while bit > 1 {
            bit -= 1;
            let side = ((code >> bit) & 1) as usize;
            let child = children[node][side];
            if child == NONE {
                children[node][side] = nodes as u16;
                depth[nodes] = depth[node] + 1;
                ones[nodes] = ones[node] && side == 1;
                node = nodes;
                nodes += 1;
            } else {
                assert!(child & LEAF == 0, "a code is the prefix of another");
                node = child as usize;
            }
        }
        let side = (code & 1) as usize;
        assert!(children[node][side] == NONE, "two symbols share a code");
        children[node][side] = LEAF + symbol as u16;
        symbol += 1;
    }
    assert!(nodes == 256, "the code is not complete");

    let mut steps = [Step::EMPTY; 4096];
    let mut ends = [END_OK; 256];
    let mut state = 0usize;
    while state < 256 {
        assert!(children[state][0] != NONE && children[state][1] != NONE);
        ends[state] = if !ones[state] {
            END_NOT_EOS
        } else if depth[state] > 7 {
            END_TOO_LONG
        } else {
            END_OK
        };
        let mut nibble = 0usize;
        while nibble < 16 {
            steps[state * 16 + nibble] = walk(&children, state, nibble);
            nibble += 1;
        }
        state += 1;
    }
    Tables { steps, ends }
}

/// The step from inner node `state` on the 4 bits `nibble`, most
/// significant first.
#[allow(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "const evaluation: a bad index or overflow is a build error"
)]
const fn walk(children: &[[u16; 2]; 256], state: usize, nibble: usize) -> Step {
    let mut node = state;
    let mut step = Step::EMPTY;
    let mut bit = 4;
    while bit > 0 {
        bit -= 1;
        let child = children[node][(nibble >> bit) & 1];
        if child & LEAF == 0 {
            node = child as usize;
            continue;
        }
        let symbol = child - LEAF;
        if symbol == EOS {
            step.flags = Step::FAIL;
            break;
        }
        step.symbol = symbol as u8;
        step.flags = Step::EMIT;
        node = 0;
    }
    step.next = node as u8;
    step
}

static TABLES: Tables = build();

/// The step from `state` on the 4 bits `nibble`.
pub(crate) fn step(state: u8, nibble: u8) -> Step {
    let at = usize::from(state) << 4 | usize::from(nibble & 0x0f);
    TABLES.steps.get(at).copied().unwrap_or(Step {
        next: 0,
        symbol: 0,
        flags: Step::FAIL,
    })
}

/// Whether a string may end at `state`.
pub fn end(state: u8) -> Result<(), Error> {
    match TABLES.ends.get(usize::from(state)).copied() {
        Some(END_OK) => Ok(()),
        Some(END_TOO_LONG) => Err(Error::HuffmanPaddingTooLong),
        _ => Err(Error::HuffmanPaddingNotEos),
    }
}

/// The bytes `data` takes Huffman-coded.
#[must_use]
pub fn encoded_len(data: &[u8]) -> usize {
    let bits = data.iter().fold(0usize, |bits, &byte| {
        let length = HUFFMAN
            .get(usize::from(byte))
            .map_or(0, |&(_, length)| length);
        bits.saturating_add(usize::from(length))
    });
    bits.div_ceil(8)
}

/// Writes `data` Huffman-coded, padded with the start of `EOS` (ones).
pub fn encode(data: &[u8], out: &mut Vec<u8>) {
    // Bits not yet written, in the low `pending` bits of `held`: fewer than
    // 8 between symbols, so a 30-bit code more fits 64.
    let mut held = 0u64;
    let mut pending = 0u32;
    for &byte in data {
        let Some(&(code, length)) = HUFFMAN.get(usize::from(byte)) else {
            continue;
        };
        held = held << length | u64::from(code);
        pending = pending.saturating_add(u32::from(length));
        while pending >= 8 {
            pending = pending.saturating_sub(8);
            out.push((held >> pending) as u8);
        }
        held &= (1u64 << pending).wrapping_sub(1);
    }
    if pending > 0 {
        let pad = 8u32.saturating_sub(pending);
        out.push((held << pad) as u8 | (u8::MAX >> pending));
    }
}

/// Decodes one byte of a Huffman string from `state` into `buffer`, which
/// may grow to `budget` bytes: the state after it.
/// Start with state zero, then call [`end`] after the last byte.
pub fn decode_byte(buffer: &mut Vec<u8>, budget: usize, state: u8, byte: u8) -> Result<u8, Error> {
    let mut state = state;
    for nibble in [byte >> 4, byte & 0x0f] {
        let step = step(state, nibble);
        if step.flags & Step::FAIL != 0 {
            return Err(Error::HuffmanEos);
        }
        if step.flags & Step::EMIT != 0 {
            if buffer.len() >= budget {
                return Err(Error::HeaderListTooLarge);
            }
            buffer.push(step.symbol);
        }
        state = step.next;
    }
    Ok(state)
}
