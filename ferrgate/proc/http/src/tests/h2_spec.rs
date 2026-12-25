//! `h2spec` at fg-http's post-TLS boundary (docs/VERIFICATION.md §5). Run with
//! `H2SPEC=tests/h2spec.sh cargo test -p ferrgate-http --lib h2_spec -- --ignored`:
//! the script is given the port served here, puts TLS before it, as h2spec
//! only so sends `https` requests, and ends well when every case passed.

use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use ferrgate_http1::{HttpDate, Options};
use ferrgate_proto::{Alpn, Endpoint as Address, Message, Name};
use ferrgate_ring::{Kind, MOST_PAYLOAD};

use super::{bundle_bytes, site};
use crate::endpoint::{Answer, Endpoint};

#[test]
#[ignore = "needs H2SPEC, a command that runs it against a port"]
fn h2spec_finds_nothing() {
    let command = std::env::var("H2SPEC").unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for socket in listener.incoming().flatten() {
            thread::spawn(move || serve(socket));
        }
    });
    let ended = Command::new(command).arg(port.to_string()).status();
    assert!(ended.unwrap().success());
}

/// One connection, with the clock running as the unit's does.
fn serve(mut socket: TcpStream) {
    let bytes = bundle_bytes();
    let here = site(&bytes, true);
    let date = HttpDate::from_unix(0);
    let mut endpoint = Endpoint::new(Options::default()).with_h2(vec![true], 100, 1_048_576);
    let mut address = [0; 16];
    address[..4].copy_from_slice(&Ipv4Addr::LOCALHOST.octets());
    let opened = endpoint.control(&Message::Opened {
        connection: 1,
        listener: 0,
        tls: true,
        alpn: Alpn::H2,
        peer: Address {
            address,
            v6: false,
            port: 1,
        },
        sni: Name::EMPTY,
    });
    let start = Instant::now();
    let _ = socket.set_read_timeout(Some(Duration::from_millis(50)));
    let mut buffer = [0; MOST_PAYLOAD];
    let mut answer = opened;
    loop {
        if !send(&mut socket, &answer) {
            return;
        }
        let now = u64::try_from(start.elapsed().as_millis()).unwrap();
        answer = match socket.read(&mut buffer) {
            Ok(0) => return,
            Ok(length) => {
                endpoint.set_time(now);
                endpoint.record(1, Kind::Data, &buffer[..length], &here, &date)
            }
            Err(why) if matches!(why.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                endpoint.tick(now)
            }
            Err(_) => return,
        };
    }
}

/// Send what was answered; whether the connection goes on.
fn send(socket: &mut TcpStream, answer: &Answer) -> bool {
    answer
        .records
        .iter()
        .all(|(_, kind, payload)| *kind == Kind::Data && socket.write_all(payload).is_ok())
        && answer.control.is_empty()
}
