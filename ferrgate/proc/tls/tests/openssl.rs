//! Interoperability with an independent implementation: OpenSSL's
//! `s_client` (3.5 or later, which speaks `X25519MLKEM768`) against `fg-tls`
//! over a loopback socket. It holds the hybrid's layout (ML-KEM first, then
//! X25519) and the CertificateVerify signed by the key holder to OpenSSL's
//! reading of the standards, not to our own.
//!
//! A host whose `openssl` does not list the group prints `SKIPPED` and the
//! test passes without running: the gate log says which happened.

#[cfg(test)]
mod common;

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::process::Command;
    use std::thread;
    use std::time::Duration;

    use ferrgate_tls::conn::{Phase, TlsConnection};

    use crate::common::{CA, LEAF, LEAF_KEY, server};

    /// Whether the host's `openssl` has the hybrid group.
    fn openssl_has_the_hybrid() -> bool {
        Command::new("openssl")
            .args(["list", "-tls-groups"])
            .output()
            .is_ok_and(|out| String::from_utf8_lossy(&out.stdout).contains("X25519MLKEM768"))
    }

    /// Serve one connection on a loopback port: after the handshake, a line,
    /// then close. Returns the port and the thread, which gives the final
    /// phase.
    fn serve_once() -> (u16, thread::JoinHandle<Phase>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let config = server(LEAF, LEAF_KEY).0.unwrap();
        let handle = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut connection = TlsConnection::new(config).unwrap();
            let mut said = false;
            let mut buffer = vec![0_u8; 32 * 1024];
            loop {
                let out = connection.take_outgoing();
                if !out.is_empty() && socket.write_all(&out).is_err() {
                    break;
                }
                if connection.is_over() {
                    break;
                }
                if *connection.phase() == Phase::Open && !said {
                    said = true;
                    connection.send(b"ferrgate says hello\n").unwrap();
                    connection.close();
                    continue;
                }
                match socket.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => connection.receive(&buffer[..read]),
                }
            }
            let out = connection.take_outgoing();
            let _ = socket.write_all(&out);
            connection.phase().clone()
        });
        (port, handle)
    }

    /// `s_client` against a fresh server with `groups`; its output and
    /// whether it exited 0, and the server's final phase.
    fn s_client(groups: &str) -> (String, bool, Phase) {
        let (port, handle) = serve_once();
        let ca = std::env::temp_dir().join(format!("ferrgate-test-ca-{port}.pem"));
        std::fs::write(&ca, CA).unwrap();
        let out = Command::new("openssl")
            .args(["s_client", "-connect"])
            .arg(format!("127.0.0.1:{port}"))
            .args(["-servername", "ferrgate.test", "-tls1_3", "-groups", groups])
            .args([
                "-alpn",
                "http/1.1",
                "-verify_return_error",
                "-ign_eof",
                "-CAfile",
            ])
            .arg(&ca)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let _ = std::fs::remove_file(&ca);
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (text, out.status.success(), handle.join().unwrap())
    }

    #[test]
    fn openssl_completes_a_hybrid_handshake_and_verifies_the_held_key() {
        if !openssl_has_the_hybrid() {
            println!("SKIPPED: this host's openssl has no X25519MLKEM768");
            return;
        }
        let (text, ok, phase) = s_client("X25519MLKEM768");
        println!("interop: ran against {}", openssl_version());
        assert!(ok, "{text}");
        assert!(text.contains("X25519MLKEM768"), "{text}");
        assert!(text.contains("Verify return code: 0 (ok)"), "{text}");
        assert!(text.contains("ferrgate says hello"), "{text}");
        assert!(
            matches!(phase, Phase::Closed | Phase::Open | Phase::PeerClosed),
            "{phase:?}"
        );
    }

    #[test]
    fn openssl_offering_classical_x25519_alone_is_refused() {
        if !openssl_has_the_hybrid() {
            println!("SKIPPED: this host's openssl has no X25519MLKEM768");
            return;
        }
        let (text, ok, phase) = s_client("X25519");
        assert!(!ok, "{text}");
        assert!(!text.contains("ferrgate says hello"), "{text}");
        assert!(matches!(phase, Phase::Failed(_)), "{phase:?}");
    }

    /// `openssl version`'s line.
    fn openssl_version() -> String {
        Command::new("openssl")
            .arg("version")
            .output()
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
            .unwrap_or_default()
    }
}
