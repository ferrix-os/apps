use super::*;

fn v4(a: u8, b: u8, c: u8, d: u8, port: u16) -> Endpoint {
    let mut address = [0; 16];
    address[..4].copy_from_slice(&[a, b, c, d]);
    Endpoint {
        address,
        v6: false,
        port,
    }
}

fn every() -> Vec<Message> {
    let v6 = Endpoint {
        address: [0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
        v6: true,
        port: 443,
    };
    vec![
        Message::Ready,
        Message::Wake,
        Message::Ping { nonce: u64::MAX },
        Message::Pong { nonce: 7 },
        Message::Accepted {
            connection: 1,
            listener: 2,
            peer: v4(192, 0, 2, 1, 50000),
            local: v4(10, 0, 0, 2, 443),
        },
        Message::Opened {
            connection: 9,
            listener: 1,
            peer: v6,
            tls: true,
            alpn: Alpn::Http11,
            sni: Name::new(b"www.example.org").unwrap(),
        },
        Message::Opened {
            connection: 10,
            listener: 0,
            peer: v4(127, 0, 0, 1, 1),
            tls: false,
            alpn: Alpn::None,
            sni: Name::new(b"").unwrap(),
        },
        Message::Opened {
            connection: 11,
            listener: 1,
            peer: v4(192, 0, 2, 7, 40000),
            tls: true,
            alpn: Alpn::H2,
            sni: Name::new(b"example.org").unwrap(),
        },
        Message::Closed {
            connection: 3,
            why: Why::Timeout,
        },
        Message::Close {
            connection: 4,
            graceful: true,
        },
        Message::Credit {
            connection: 5,
            bytes: 65536,
        },
        Message::Ring { capacity: 65536 },
        Message::Connect {
            connection: 6,
            to: v4(10, 0, 3, 2, 8080),
        },
        Message::Connected {
            connection: 6,
            local: v4(10, 0, 3, 15, 49152),
        },
    ]
}

#[test]
fn every_message_reads_back_as_written() {
    for message in every() {
        let mut bytes = [0_u8; MOST];
        let length = encode(&message, &mut bytes).unwrap();
        assert_eq!(decode(&bytes[..length]), Ok(message), "{message:?}");
    }
}

#[test]
fn a_short_or_long_message_is_refused() {
    for message in every() {
        let mut bytes = [0_u8; MOST];
        let length = encode(&message, &mut bytes).unwrap();
        for short in 1..length {
            assert!(
                decode(&bytes[..short]).is_err(),
                "{message:?} cut to {short}"
            );
        }
        assert_eq!(
            decode(&bytes[..length + 1]),
            Err(Refused::Length),
            "{message:?}"
        );
    }
    assert_eq!(decode(&[]), Err(Refused::Tag));
    assert_eq!(decode(&[0]), Err(Refused::Tag));
    assert_eq!(decode(&[99, 0, 0]), Err(Refused::Tag));
    assert_eq!(decode(&[1; MOST + 1]), Err(Refused::Length));
}

#[test]
fn values_out_of_range_are_refused() {
    let close = [tag::CLOSE, 4, 0, 0, 0, 2];
    assert_eq!(decode(&close), Err(Refused::Value));
    let closed = [tag::CLOSED, 4, 0, 0, 0, 5];
    assert_eq!(decode(&closed), Err(Refused::Value));
    // An IPv4 endpoint with bytes past its four.
    let mut accepted = [0_u8; MOST];
    let length = encode(
        &Message::Accepted {
            connection: 1,
            listener: 0,
            peer: v4(1, 2, 3, 4, 5),
            local: v4(1, 2, 3, 4, 5),
        },
        &mut accepted,
    )
    .unwrap();
    accepted[1 + 4 + 2 + 5] = 1;
    assert_eq!(decode(&accepted[..length]), Err(Refused::Value));
    // A server name with upper case or a NUL.
    let mut opened = [0_u8; MOST];
    let length = encode(
        &Message::Opened {
            connection: 1,
            listener: 0,
            peer: v4(1, 2, 3, 4, 5),
            tls: true,
            alpn: Alpn::Http11,
            sni: Name::new(b"abc").unwrap(),
        },
        &mut opened,
    )
    .unwrap();
    for bad in [b'A', 0, b'/'] {
        let mut changed = opened;
        changed[length - 1] = bad;
        assert_eq!(decode(&changed[..length]), Err(Refused::Value), "{bad}");
    }
    // The ALPN's byte: 0, 1 and 2 are values; 3 and past are not.
    let at = 1 + 4 + 2 + 19 + 1;
    for (byte, alpn) in [(0, Alpn::None), (1, Alpn::Http11), (2, Alpn::H2)] {
        let mut changed = opened;
        changed[at] = byte;
        assert!(
            matches!(decode(&changed[..length]), Ok(Message::Opened { alpn: read, .. }) if read == alpn),
            "{byte}"
        );
    }
    for byte in [3, 0x7f, 0xff] {
        let mut changed = opened;
        changed[at] = byte;
        assert_eq!(decode(&changed[..length]), Err(Refused::Value), "{byte}");
    }
}

#[test]
fn names_are_lower_case_hosts_within_their_limit() {
    assert!(Name::new(b"a-b.example").is_some());
    assert!(Name::new(b"A.example").is_none());
    assert!(Name::new(&[b'a'; NAME_MAX]).is_some());
    assert!(Name::new(&[b'a'; NAME_MAX + 1]).is_none());
    assert_eq!(Name::new(b"x.y").unwrap().as_bytes(), b"x.y");
}

#[test]
fn encoding_needs_room() {
    let mut small = [0_u8; 4];
    assert_eq!(
        encode(&Message::Ping { nonce: 1 }, &mut small),
        Err(Refused::Room)
    );
    assert_eq!(encode(&Message::Ready, &mut small), Ok(1));
}

#[test]
fn a_stream_id_survives_its_wire_number() {
    for id in [
        StreamId {
            connection: 0,
            stream: 0,
        },
        StreamId {
            connection: 7,
            stream: 1,
        },
        StreamId {
            connection: u32::MAX,
            stream: 3,
        },
        StreamId {
            connection: 1,
            stream: u32::MAX,
        },
    ] {
        assert_eq!(StreamId::from_wire(id.to_wire()), id);
    }
    assert_eq!(
        StreamId {
            connection: 1,
            stream: 2
        }
        .to_wire(),
        0x1_0000_0002
    );
}
