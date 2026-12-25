//! Independent, certificate-verifying OpenSSL QUIC client over real UDP.
#[cfg(test)]
#[path = "../../tls/tests/common/mod.rs"]
mod common;
#[cfg(test)]
mod tests {
    use super::common;
    use crate::{Admission, Connection, Listener};
    use ferrgate_bundle::Bundle;
    use ferrgate_http::Site;
    use ferrgate_http1::{HttpDate, response::Policy};
    use ferrgate_http3::{Event, Reader};
    use ferrgate_proto::Name;
    use ferrgate_provider_a::PROVIDER;
    use std::{
        net::{SocketAddr, UdpSocket},
        process::{Command, Stdio},
        sync::Arc,
        time::{Duration, Instant},
    };

    fn verify(mut input: &[u8], date: HttpDate) {
        for head in [false, true] {
            let (size, rest) = input.split_first_chunk::<2>().unwrap();
            let (response, rest) = rest.split_at(u16::from_be_bytes(*size) as usize);
            input = rest;
            let mut reader = Reader::response(head, false, 65536);
            let mut body = Vec::new();
            let mut ok = false;
            reader
                .feed(response, |event| match event {
                    Event::Headers(_, fields) => {
                        assert!(
                            fields
                                .iter()
                                .any(|f| f.name == b":status" && f.value == b"200")
                        );
                        assert!(
                            fields
                                .iter()
                                .any(|f| f.name == b"date" && f.value == date.as_bytes())
                        );
                        ok = true;
                    }
                    Event::Data(bytes) => body.extend_from_slice(bytes),
                    _ => (),
                })
                .unwrap();
            reader.finish().unwrap();
            assert!(ok);
            if head {
                assert!(body.is_empty())
            } else {
                assert_eq!(body, include_bytes!("../../../tests/site/index.html"))
            }
        }
        assert!(input.is_empty());
    }

    #[test]
    fn retry_requires_fresh_token_for_same_peer_and_both_cids() {
        use ferrgate_quic::{Level, Packet};
        let (config, _holder) = common::server(common::LEAF, common::LEAF_KEY);
        let mut cfg = config.unwrap();
        assert!(Listener::new(cfg.clone(), common::TestRandom::leaked(), &PROVIDER).is_err());
        Arc::get_mut(&mut cfg).unwrap().alpn_protocols = vec![b"h3".to_vec()];
        let l = Listener::new(cfg, common::TestRandom::leaked(), &PROVIDER).unwrap();
        let peer = SocketAddr::from(([127, 0, 0, 1], 43000));
        let init = Packet {
            level: Level::Initial,
            dst: &[8; 8],
            src: &[7; 16],
            token: &[],
            header: &[],
            protected: &[],
        };
        let retry = l.retry(peer, 100, &init).unwrap();
        let mut packet = Packet {
            dst: &retry[23..39],
            token: &retry[39..retry.len() - 16],
            ..init
        };
        assert_eq!(l.validate(peer, 101, &packet), Some(vec![8; 8]));
        // The same bytes in the other family are another client's.
        let mapped = SocketAddr::new([0, 0, 0, 0, 0, 0xFFFF, 0x7F00, 1].into(), 43000);
        assert!(l.validate(mapped, 101, &packet).is_none());
        assert!(l.validate(peer, 99, &packet).is_none());
        assert!(l.validate(peer, 10101, &packet).is_none());
        assert!(
            l.validate(SocketAddr::new(peer.ip(), 43001), 101, &packet)
                .is_none()
        );
        assert!(
            l.validate(SocketAddr::from(([127, 0, 0, 2], 43000)), 101, &packet)
                .is_none()
        );
        let mut corrupt = packet.token.to_vec();
        corrupt[12] ^= 1;
        assert!(
            l.validate(
                peer,
                101,
                &Packet {
                    token: &corrupt,
                    ..packet
                }
            )
            .is_none()
        );
        packet.src = &[9; 16];
        assert!(l.validate(peer, 101, &packet).is_none());
        packet.src = &[7; 16];
        packet.dst = &[10; 16];
        assert!(l.validate(peer, 101, &packet).is_none());
    }

    #[test]
    #[ignore = "requires OpenSSL 3.5 QUIC, C compiler and loopback UDP"]
    fn openssl_get_head() {
        get_head(None);
    }

    /// Every third datagram to the client is lost, the first ones of the
    /// handshake among them, and its requests are answered all the same.
    #[test]
    #[ignore = "requires OpenSSL 3.5 QUIC, C compiler and loopback UDP"]
    fn openssl_get_head_over_a_lossy_wire() {
        get_head(Some(3));
    }

    fn get_head(lost: Option<usize>) {
        let mut sent = 0_usize;
        let mut arrives = move || {
            sent += 1;
            lost.is_none_or(|each| !sent.is_multiple_of(each))
        };
        let (cfg, holder) = common::server(common::LEAF, common::LEAF_KEY);
        let mut cfg = cfg.unwrap();
        Arc::get_mut(&mut cfg).unwrap().alpn_protocols = vec![b"h3".to_vec()];
        let listener = Listener::new(cfg, common::TestRandom::leaked(), &PROVIDER).unwrap();
        let data = include_bytes!("../../../tests/site.fgb");
        let mut hash = [0; 32];
        PROVIDER.sha256.hash(data, &mut hash);
        let bundle = Bundle::open(data, &hash).unwrap();
        let site = Site {
            files: &bundle,
            tls: true,
            policy: Policy::DEFAULT,
            hidden: false,
            routes: &[],
            peer: None,
            sni: Some(Name::new(b"ferrgate.test").unwrap()),
            redirect: false,
            limiter: None,
            log: None,
            connection: 7,
        };
        let date = HttpDate::from_unix(1797120000);
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let dir = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .join(format!("peer-{}-{lost:?}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let exe = dir.join("client");
        assert!(
            Command::new("cc")
                .args([
                    "-Wall",
                    "-Wextra",
                    "-Werror",
                    "tests/client.c",
                    "-lssl",
                    "-lcrypto",
                    "-o"
                ])
                .arg(&exe)
                .status()
                .unwrap()
                .success()
        );
        let mut child = Command::new(&exe)
            .arg(socket.local_addr().unwrap().port().to_string())
            .arg("../tls/tests/data/ca.pem")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        std::fs::remove_file(exe).unwrap();
        std::fs::remove_dir(dir).unwrap();
        let mut conn: Option<(Box<Connection>, SocketAddr)> = None;
        let mut retries = 0;
        let start = Instant::now();
        let clock = || start.elapsed().as_millis() as u64;
        while child.try_wait().unwrap().is_none() {
            assert!(start.elapsed() < Duration::from_secs(15));
            let mut buf = [0; 2048];
            let (n, peer) = match socket.recv_from(&mut buf) {
                Ok(r) => r,
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    let Some((conn, peer)) = &mut conn else {
                        continue;
                    };
                    let again = conn.tick(start.elapsed().as_millis() as u64).unwrap();
                    for d in again.iter().filter(|_| arrives()) {
                        socket.send_to(d, *peer).unwrap();
                    }
                    continue;
                }
                Err(e) => panic!("{e}"),
            };
            let packet = &buf[..n];
            if conn.is_none() {
                match listener
                    .accept(peer, start.elapsed().as_millis() as u64, packet)
                    .unwrap()
                {
                    Admission::Retry(bytes) => {
                        retries += 1;
                        socket.send_to(&bytes, peer).unwrap();
                        continue;
                    }
                    Admission::Drop => continue,
                    Admission::Accepted(c) => conn = Some((c, peer)),
                }
            }
            let (live, _) = conn.as_mut().unwrap();
            let mut datagrams = live.receive(peer, &clock, packet, &site, date).unwrap();
            // A replay must not dispatch the exchange twice or advance TLS.
            let repeated = live.receive(peer, &clock, packet, &site, date).unwrap();
            assert!(repeated.is_empty());
            datagrams.extend(live.tick(start.elapsed().as_millis() as u64).unwrap());
            for d in datagrams {
                assert!(d.len() <= 1200);
                if arrives() {
                    socket.send_to(&d, peer).unwrap();
                }
            }
        }
        let (conn, _) = conn.unwrap();
        // A busy peer may be probed on a clean wire; no loss is found there.
        assert_eq!(conn.cuts() > 0, lost.is_some());
        assert!(conn.repeated() > 0 || lost.is_none());
        // The peer moves when it may, which a loss can put off past its end.
        assert!(conn.updates() == 1 || lost.is_some());
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{:?}", output.status);
        assert!(retries > 0);
        assert!(!holder.tap.lock().unwrap().is_empty());
        verify(&output.stdout, date);
    }
}
