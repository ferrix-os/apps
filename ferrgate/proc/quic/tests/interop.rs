//! Independent, certificate-verifying OpenSSL QUIC client over real UDP.
#[cfg(test)]
#[path = "../../tls/tests/common/mod.rs"]
mod common;
#[cfg(test)]
mod tests {
    use super::common;
    use ferrgate_bundle::Bundle;
    use ferrgate_http::Site;
    use ferrgate_http1::{HttpDate, response::Policy};
    use ferrgate_http3::{Event, Reader};
    use ferrgate_proto::Name;
    use ferrgate_provider_a::PROVIDER;
    use ferrgate_quic_unit::{Admission, Connection, Listener};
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
    #[ignore = "requires OpenSSL 3.5 QUIC, C compiler and loopback UDP"]
    fn openssl_get_head() {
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
            .join(format!("peer-{}", std::process::id()));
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
        let mut conn: Option<Box<Connection>> = None;
        let mut retries = 0;
        let start = Instant::now();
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
                    continue;
                }
                Err(e) => panic!("{e}"),
            };
            let SocketAddr::V4(peer) = peer else {
                unreachable!()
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
                    Admission::Accepted(c) => conn = Some(c),
                }
            }
            let datagrams = conn
                .as_mut()
                .unwrap()
                .receive(peer, packet, &site, date)
                .unwrap();
            for d in datagrams {
                assert!(d.len() <= 1200);
                socket.send_to(&d, peer).unwrap();
            }
        }
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{:?}", output.status);
        assert!(retries > 0);
        assert!(!holder.tap.lock().unwrap().is_empty());
        verify(&output.stdout, date);
    }
}
