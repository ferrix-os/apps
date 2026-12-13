//! Link with the runtime's layout. See `src/user/system/native/rt/build.rs` for why the path
//! arrives this way.

// A build script talks to cargo over stdout; that is the whole interface.
#![allow(
    clippy::print_stdout,
    reason = "stdout is how a build script communicates with cargo"
)]

use std::error::Error;

fn main() -> Result<(), Box<dyn Error>> {
    let script = std::env::var("DEP_FERRIX_RT_LINKER_SCRIPT")?;
    println!("cargo::rustc-link-arg-bins=-T{script}");
    println!("cargo::rerun-if-changed={script}");
    println!("cargo::rerun-if-env-changed=DEP_FERRIX_RT_LINKER_SCRIPT");
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").ok_or("no output")?);
    for name in ["ADDR", "NAME", "CA", "SERVER"] {
        println!("cargo:rerun-if-env-changed=FERRGATE_LODE_{name}");
    }
    println!("cargo:rustc-check-cfg=cfg(lode_live)");
    println!("cargo:rerun-if-env-changed=FERRGATE_LODE_AUTHORITY");
    println!("cargo:rustc-check-cfg=cfg(lode_auto)");
    if let Some(path) = std::env::var_os("FERRGATE_LODE_AUTHORITY") {
        let path = std::path::PathBuf::from(path);
        assert!(path.is_absolute() && cfg!(feature = "live"));
        println!("cargo:rerun-if-changed={}", path.display());
        let keys = std::fs::read(path)?;
        let keys = keys
            .strip_prefix(b"FXLODEP1")
            .ok_or("expected public issuer bundle")?;
        assert_eq!(keys.len(), 64);
        std::fs::write(out.join("authority"), keys)?;
        println!("cargo:rustc-cfg=lode_auto");
    }
    let enabled = std::env::var_os("FERRGATE_LODE_ADDR").is_some();
    assert_eq!(
        enabled,
        cfg!(feature = "live"),
        "set the Lode address and enable the live feature together"
    );
    if enabled {
        println!("cargo:rustc-cfg=lode_live");
        let name = std::env::var("FERRGATE_LODE_NAME")?;
        assert!(
            !name.is_empty()
                && name.len() <= 253
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        );
        std::fs::write(out.join("name"), name)?;
        for role in ["CA", "SERVER"] {
            let path = std::path::PathBuf::from(
                std::env::var_os(format!("FERRGATE_LODE_{role}"))
                    .ok_or("missing public DER certificate")?,
            );
            assert!(path.is_absolute());
            println!("cargo:rerun-if-changed={}", path.display());
            let bytes = std::fs::read(path)?;
            assert!((100..=8192).contains(&bytes.len()) && bytes[0] == 0x30);
            let der = rustls_pki_types::CertificateDer::from(bytes.as_slice());
            webpki::EndEntityCert::try_from(&der).map_err(|_| "not an X.509 certificate")?;
            std::fs::write(out.join(role), bytes)?;
        }
    }
    Ok(())
}
