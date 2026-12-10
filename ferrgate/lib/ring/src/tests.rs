#![allow(
    clippy::arithmetic_side_effects,
    reason = "test fixtures: small known numbers"
)]

use super::*;

const CAPACITY: usize = 4096;

fn memory() -> Vec<u8> {
    vec![0; HEADER + CAPACITY]
}

#[test]
fn records_go_through_in_order_across_the_wrap() {
    let mut bytes = memory();
    let mut reader = Reader::create(&mut Bytes(&mut bytes), CAPACITY).unwrap();
    let mut writer = Writer::attach(&Bytes(&mut bytes)).unwrap();
    let mut buffer = [0_u8; MOST_PAYLOAD];
    let mut sent = 0_u32;
    let mut received = 0_u32;
    // Many rounds of three records of odd sizes, so the indices wrap many
    // times and records straddle the ring's end.
    for round in 0..500_u32 {
        let payload: Vec<u8> = (0..(round % 97) as u8).collect();
        while writer
            .send(&mut Bytes(&mut bytes), round, Kind::Data, &payload)
            .unwrap()
        {
            sent += 1;
            if sent.is_multiple_of(3) {
                break;
            }
        }
        while let Some(record) = reader.receive(&mut Bytes(&mut bytes), &mut buffer).unwrap() {
            assert_eq!(record.kind, Kind::Data);
            assert_eq!(&buffer[..record.length], payload.as_slice());
            assert_eq!(record.connection, round);
            received += 1;
        }
    }
    assert_eq!(sent, received);
    assert!(sent > 1000);
}

#[test]
fn a_full_ring_refuses_until_read() {
    let mut bytes = memory();
    let mut reader = Reader::create(&mut Bytes(&mut bytes), CAPACITY).unwrap();
    let mut writer = Writer::attach(&Bytes(&mut bytes)).unwrap();
    let payload = [7_u8; 1016];
    for _ in 0..4 {
        assert!(
            writer
                .send(&mut Bytes(&mut bytes), 1, Kind::Data, &payload)
                .unwrap()
        );
    }
    assert_eq!(writer.room(&Bytes(&mut bytes)), Ok(0));
    assert!(
        !writer
            .send(&mut Bytes(&mut bytes), 1, Kind::End, &[])
            .unwrap()
    );
    let mut buffer = [0_u8; MOST_PAYLOAD];
    assert!(
        reader
            .receive(&mut Bytes(&mut bytes), &mut buffer)
            .unwrap()
            .is_some()
    );
    assert!(
        writer
            .send(&mut Bytes(&mut bytes), 1, Kind::End, &[])
            .unwrap()
    );
}

#[test]
fn ends_and_resets_carry_no_payload_and_payloads_have_a_limit() {
    let mut bytes = vec![0; HEADER + 65536];
    let _reader = Reader::create(&mut Bytes(&mut bytes), 65536).unwrap();
    let mut writer = Writer::attach(&Bytes(&mut bytes)).unwrap();
    assert_eq!(
        writer.send(&mut Bytes(&mut bytes), 1, Kind::End, b"x"),
        Err(Corrupt::Record)
    );
    assert_eq!(
        writer.send(
            &mut Bytes(&mut bytes),
            1,
            Kind::Data,
            &vec![0; MOST_PAYLOAD + 1]
        ),
        Err(Corrupt::Record)
    );
    assert!(
        writer
            .send(
                &mut Bytes(&mut bytes),
                1,
                Kind::Data,
                &vec![0; MOST_PAYLOAD]
            )
            .unwrap()
    );
}

#[test]
fn a_bad_header_is_refused() {
    let mut bytes = memory();
    assert_eq!(
        Reader::create(&mut Bytes(&mut bytes), 3000).unwrap_err(),
        Corrupt::Header
    );
    assert_eq!(
        Reader::create(&mut Bytes(&mut bytes), 8192).unwrap_err(),
        Corrupt::Header
    );
    assert_eq!(
        Writer::attach(&Bytes(&mut bytes)).unwrap_err(),
        Corrupt::Header
    );
    let _ = Reader::create(&mut Bytes(&mut bytes), CAPACITY).unwrap();
    bytes[0] = b'X';
    assert_eq!(
        Writer::attach(&Bytes(&mut bytes)).unwrap_err(),
        Corrupt::Header
    );
}

#[test]
fn a_hostile_writer_is_caught_not_followed() {
    let mut buffer = [0_u8; MOST_PAYLOAD];
    // An index more than a ring ahead, or behind the reader.
    let mut bytes = memory();
    let mut reader = Reader::create(&mut Bytes(&mut bytes), CAPACITY).unwrap();
    bytes[16..24].copy_from_slice(&(CAPACITY as u64 + 8).to_le_bytes());
    assert_eq!(
        reader.receive(&mut Bytes(&mut bytes), &mut buffer),
        Err(Corrupt::Index)
    );
    // A record whose length runs past what was written.
    let mut bytes = memory();
    let mut reader = Reader::create(&mut Bytes(&mut bytes), CAPACITY).unwrap();
    let mut writer = Writer::attach(&Bytes(&mut bytes)).unwrap();
    assert!(
        writer
            .send(&mut Bytes(&mut bytes), 9, Kind::Data, b"abc")
            .unwrap()
    );
    bytes[HEADER + 6..HEADER + 8].copy_from_slice(&100_u16.to_le_bytes());
    assert_eq!(
        reader.receive(&mut Bytes(&mut bytes), &mut buffer),
        Err(Corrupt::Record)
    );
    // An unknown kind, padding not zero, an end with a payload, a length past
    // the limit.
    for (at, value) in [(4, 9_u8), (5, 1), (4, 2), (7, 0x7F)] {
        let mut bytes = memory();
        let mut reader = Reader::create(&mut Bytes(&mut bytes), CAPACITY).unwrap();
        let mut writer = Writer::attach(&Bytes(&mut bytes)).unwrap();
        assert!(
            writer
                .send(&mut Bytes(&mut bytes), 9, Kind::Data, b"abc")
                .unwrap()
        );
        bytes[HEADER + at] = value;
        assert_eq!(
            reader.receive(&mut Bytes(&mut bytes), &mut buffer),
            Err(Corrupt::Record),
            "byte {at} = {value}"
        );
    }
    // A partial record: an index four bytes ahead.
    let mut bytes = memory();
    let mut reader = Reader::create(&mut Bytes(&mut bytes), CAPACITY).unwrap();
    bytes[16..24].copy_from_slice(&4_u64.to_le_bytes());
    assert_eq!(
        reader.receive(&mut Bytes(&mut bytes), &mut buffer),
        Err(Corrupt::Record)
    );
}

#[test]
fn a_hostile_reader_is_caught_not_followed() {
    let mut bytes = memory();
    let _reader = Reader::create(&mut Bytes(&mut bytes), CAPACITY).unwrap();
    let mut writer = Writer::attach(&Bytes(&mut bytes)).unwrap();
    // The reader claims to have read what was never written.
    bytes[24..32].copy_from_slice(&64_u64.to_le_bytes());
    assert_eq!(writer.room(&Bytes(&mut bytes)), Err(Corrupt::Index));
    assert_eq!(
        writer.send(&mut Bytes(&mut bytes), 1, Kind::Data, b"x"),
        Err(Corrupt::Index)
    );
}

#[test]
fn credits_bound_what_a_connection_holds() {
    let mut credits = Credits::new(1000);
    assert!(credits.spend(600));
    assert!(!credits.spend(500));
    assert!(credits.spend(400));
    assert_eq!(credits.left(), 0);
    credits.grant(300);
    assert_eq!(credits.left(), 300);
    credits.grant(u32::MAX);
    assert_eq!(credits.left(), 1000);
    assert!(!credits.spend(usize::MAX));
}
