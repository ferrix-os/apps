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
    use std::path::Path;
    use std::process::Command;
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    use ferrgate_tls::conn::{Phase, TlsConnection};

    use crate::common::{
        KEY, LEAF, LEAF_KEY, TestRandom, channel_for, provider, server, tls_grant,
    };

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
    fn serve_once(config: Arc<rustls::ServerConfig>) -> (u16, thread::JoinHandle<Phase>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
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
        connect(
            server(LEAF, LEAF_KEY).0.unwrap(),
            Path::new("tests/data/ca.pem"),
            groups,
            "ecdsa_secp384r1_sha384",
        )
    }

    fn connect(
        config: Arc<rustls::ServerConfig>,
        ca: &Path,
        groups: &str,
        signatures: &str,
    ) -> (String, bool, Phase) {
        let (port, handle) = serve_once(config);
        let out = Command::new("openssl")
            .args(["s_client", "-connect"])
            .arg(format!("127.0.0.1:{port}"))
            .args(["-servername", "ferrgate.test", "-tls1_3", "-groups", groups])
            .args([
                "-verify_hostname",
                "ferrgate.test",
                "-sigalgs",
                signatures,
                "-alpn",
                "http/1.1",
                "-verify_return_error",
                "-ign_eof",
                "-CAfile",
            ])
            .arg(ca)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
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

    #[test]
    fn p256_only_signatures_fail_even_with_the_hybrid_group() {
        if !openssl_has_the_hybrid() {
            println!("SKIPPED: this host's openssl has no X25519MLKEM768");
            return;
        }
        let (text, ok, phase) = connect(
            server(LEAF, LEAF_KEY).0.unwrap(),
            Path::new("tests/data/ca.pem"),
            "X25519MLKEM768",
            "ecdsa_secp256r1_sha256",
        );
        assert!(!ok && !text.contains("ferrgate says hello"), "{text}");
        assert!(matches!(phase, Phase::Failed(_)), "{phase:?}");
    }

    /// The issuer sees only a CSR. Its test CA uses the unrelated key fixture.
    #[test]
    fn openssl_issues_for_a_sealed_key_and_accepts_it_after_restart() {
        use ferrgate_keys::{
            HeldKey, Holder, Purpose,
            provision::{TestTpm, provision},
        };
        if !openssl_has_the_hybrid() {
            println!("SKIPPED: this host's openssl has no X25519MLKEM768");
            return;
        }
        let names = ["ferrgate.test", "*.sites.test"];
        let random = TestRandom::leaked();
        let mut tpm = TestTpm::default();
        let first = provision(&mut tpm, 0, random, &names, None).unwrap();
        assert!(first.generated && !first.ready);
        let dir = std::env::temp_dir().join(format!("ferrgate-issuer-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let csr = dir.join("request.pem");
        let ca = dir.join("ca.pem");
        let key = "tests/data/other.key.pem";
        std::fs::write(&csr, &first.csr_pem).unwrap();
        drop(first);
        let root = Command::new("openssl")
            .args([
                "req",
                "-new",
                "-x509",
                "-sha384",
                "-key",
                key,
                "-subj",
                "/CN=ferrgate test issuer",
                "-addext",
                "basicConstraints=critical,CA:TRUE",
                "-out",
            ])
            .arg(&ca)
            .output()
            .unwrap();
        assert!(
            root.status.success(),
            "{}",
            String::from_utf8_lossy(&root.stderr)
        );
        let issued = Command::new("openssl")
            .args([
                "x509",
                "-req",
                "-sha384",
                "-set_serial",
                "7",
                "-copy_extensions",
                "copy",
                "-CAkey",
                key,
                "-CA",
            ])
            .arg(&ca)
            .arg("-in")
            .arg(&csr)
            .output()
            .unwrap();
        assert!(
            issued.status.success(),
            "{}",
            String::from_utf8_lossy(&issued.stderr)
        );
        let leaf = String::from_utf8(issued.stdout).unwrap();
        let second = provision(&mut tpm, 0, random, &names, Some(&leaf)).unwrap();
        assert!(!second.generated && second.ready);
        assert_eq!((tpm.calls.seal, tpm.calls.unseal), (1, 1));
        let holder = Holder::new(
            vec![HeldKey {
                id: KEY,
                purpose: Purpose::Tls13Server,
                backend: Box::new(second.backend),
            }],
            random,
        )
        .unwrap();
        let mut site = crate::common::site(&leaf);
        site.chain.truncate(1);
        let config = ferrgate_tls::server_config(
            provider(),
            Arc::new(rustls::time_provider::DefaultTimeProvider),
            &site,
            channel_for(holder, tls_grant()),
        )
        .unwrap();
        let (text, ok, _) = connect(config, &ca, "X25519MLKEM768", "ecdsa_secp384r1_sha384");
        std::fs::remove_file(csr).unwrap();
        std::fs::remove_file(ca).unwrap();
        std::fs::remove_dir(dir).unwrap();
        assert!(ok && text.contains("ferrgate says hello"), "{text}");
        assert!(text.contains("Verify return code: 0 (ok)"), "{text}");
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
