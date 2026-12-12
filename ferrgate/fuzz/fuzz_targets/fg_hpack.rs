//! The HPACK decoder, its limits at their defaults and small: it never
//! panics, any cutting of the blocks gives the same transcript as each block
//! whole and as one byte at a time (`docs/PROTOCOLS.md` §1 rule 2), and the
//! fields it decodes, encoded again and decoded, come back the same with the
//! two tables alike. The first two bytes choose the cuts, the third where the
//! input splits into two blocks, the fourth the table size of the round
//! trip; the rest is the blocks.

#![no_main]

use ferrgate_hpack::check::{Outcome, round_trip, splitting_holds, transcript};
use ferrgate_hpack::{Field, Limits};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let (head, input) = data.split_at(data.len().min(4));
    let byte = |at: usize| usize::from(head.get(at).copied().unwrap_or(0));
    let cuts = [byte(0), byte(1)];
    let split = if input.is_empty() { 0 } else { byte(2) % (input.len() + 1) };
    let (first, second) = input.split_at(split);
    let blocks = [first, second];
    let small = Limits {
        header_table_size: 256,
        max_header_list_size: 512,
    };
    for limits in [Limits::DEFAULT, small] {
        assert!(splitting_holds(limits, &blocks, &cuts));
    }
    let decoded: Vec<Vec<Field>> = transcript(small, blocks.map(|block| [block]))
        .into_iter()
        .map(|outcome| match outcome {
            Outcome::Block(fields) | Outcome::Failed(fields, _) => fields,
        })
        .collect();
    let size = byte(3) * 16;
    for huffman in [false, true] {
        assert!(round_trip(&decoded, &[size], 4096, huffman));
        assert!(round_trip(&decoded, &[4096, size], size, huffman));
    }
});
