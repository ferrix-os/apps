//! HTTP/3 read at once, split at a chosen point and byte by byte. Compare
//! all outputs including those emitted before a malformed frame.
#![no_main]

use ferrgate_http3::{CriticalStreams, Error, Event, Field, Metadata, Reader, Settings, UniStream};
use libfuzzer_sys::fuzz_target;

#[derive(Debug, PartialEq, Eq)]
enum Output {
    Head(Metadata, Vec<Field>),
    Trailers(Vec<Field>),
    Body(Vec<u8>),
    Empty,
    Settings(Settings),
    GoAway(u64),
    Ignored(u64),
}

fn transcript<'a>(
    mode: u8,
    chunks: impl IntoIterator<Item = &'a [u8]>,
) -> (Vec<Output>, Result<(), Error>) {
    let mut out = Vec::new();
    let mut record = |event: Event<'_>| match event {
        Event::Headers(meta, fields) => out.push(Output::Head(meta, fields)),
        Event::Trailers(fields) => out.push(Output::Trailers(fields)),
        Event::Data([]) => out.push(Output::Empty),
        Event::Data(part) => match out.last_mut() {
            Some(Output::Body(body)) => body.extend_from_slice(part),
            _ => out.push(Output::Body(part.to_vec())),
        },
        Event::Settings(s) => out.push(Output::Settings(s)),
        Event::GoAway(id) => out.push(Output::GoAway(id)),
        Event::Ignored(id) => out.push(Output::Ignored(id)),
    };
    let verdict = if mode & 3 == 0 {
        let mut reg = CriticalStreams::default();
        let mut stream = UniStream::default();
        for part in chunks {
            if stream.feed(&mut reg, part, &mut record).is_err() {
                break;
            }
        }
        stream.finish()
    } else {
        let mut stream = if mode & 3 == 1 {
            Reader::request(mode & 4 != 0, 4096)
        } else {
            Reader::response(mode & 4 != 0, mode & 8 != 0, 4096)
        };
        for part in chunks {
            if stream.feed(part, &mut record).is_err() {
                break;
            }
        }
        stream.finish()
    };
    (out, verdict)
}

fuzz_target!(|data: &[u8]| {
    let &[mode, cut, ref input @ ..] = data else {
        return;
    };
    let (a, b) = input.split_at(usize::from(cut).min(input.len()));
    let whole = transcript(mode, [input]);
    assert_eq!(whole, transcript(mode, [a, b]));
    assert_eq!(whole, transcript(mode, input.chunks(1)));
});
