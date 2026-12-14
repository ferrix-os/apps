use ferrgate_bundle::{Source, build};
use std::{env, fs, path::PathBuf};
fn main() {
    println!(
        "cargo:rustc-link-arg-bins=-T{}",
        env::var("DEP_FERRIX_RT_LINKER_SCRIPT").expect("runtime linker script")
    );
    println!("cargo:rerun-if-changed=index.html");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    println!("cargo:rerun-if-env-changed=FERRGATE_LODE_ADDR");
    let dest = env::var("FERRGATE_LODE_ADDR")
        .map(|s| {
            let endpoint = s.parse::<std::net::SocketAddrV4>().expect("Lode IPv4:port");
            let ip = *endpoint.ip();
            assert!(
                endpoint.port() != 0
                    && !ip.is_loopback()
                    && !ip.is_unspecified()
                    && !ip.is_multicast()
                    && !ip.is_broadcast()
            );
            let mut bytes = [0u8; 16];
            bytes[..4].copy_from_slice(&ip.octets());
            format!(
                "Some(ferrgate_proto::Endpoint{{address:{bytes:?},v6:false,port:{}}})",
                endpoint.port()
            )
        })
        .unwrap_or_else(|_| "None".into());
    fs::write(out.join("relay.rs"), dest).unwrap();
    println!("cargo:rerun-if-env-changed=FERRGATE_CIDR");
    println!("cargo:rerun-if-env-changed=FERRGATE_GATEWAY");
    let cidr = env::var("FERRGATE_CIDR").expect("set the assigned public IPv4 address and prefix");
    let (ip, prefix) = cidr.split_once('/').expect("CIDR");
    let address = ip.parse::<std::net::Ipv4Addr>().expect("address");
    let prefix = prefix.parse::<u8>().expect("prefix length");
    let router = env::var("FERRGATE_GATEWAY")
        .expect("set gateway")
        .parse::<std::net::Ipv4Addr>()
        .expect("IPv4 gateway");
    assert!((1..=30).contains(&prefix) && address != router);
    let hosts = u32::MAX >> prefix;
    for ip in [address, router] {
        assert!(!ip.is_loopback() && !ip.is_multicast() && !ip.is_unspecified());
        let host = ip.to_bits() & hosts;
        assert!(host != 0 && host != hosts && (ip.to_bits() ^ address.to_bits()) & !hosts == 0);
    }
    let settings = format!(
        "Lease {{ address:{:?}, prefix:{prefix}, router: Some({:?}) }}",
        address.octets(),
        router.octets()
    );
    fs::write(out.join("address.rs"), settings).unwrap();
    println!("cargo:rerun-if-env-changed=FERRGATE_SITE");
    // No credentials is a diagnostics-only image. Partial configurations fail closed.
    let mut keys = Vec::new();
    for purpose in ["metrics", "boot", "activate", "acme"] {
        let name = format!("FERRGATE_{}_KEY", purpose.to_ascii_uppercase());
        println!("cargo:rerun-if-env-changed={name}");
        let bytes = if let Some(path) = env::var_os(&name) {
            let path = PathBuf::from(path);
            assert!(path.is_absolute());
            println!("cargo:rerun-if-changed={}", path.display());
            let bytes = fs::read(path).expect("read signer credential");
            assert!(
                bytes.len() == 32 && bytes.iter().any(|b| *b != 0),
                "invalid {name}"
            );
            assert!(!keys.contains(&bytes), "signer credentials must differ");
            keys.push(bytes.clone());
            bytes
        } else {
            Vec::new()
        };
        fs::write(out.join(format!("{purpose}.key")), bytes).unwrap();
    }
    assert!(
        matches!(keys.len(), 0 | 4),
        "set all four Ferrgate signer credentials or none"
    );
    println!("cargo:rerun-if-env-changed=FERRGATE_ACME_ACCOUNT");
    let account = env::var_os("FERRGATE_ACME_ACCOUNT")
        .map(|file| {
            let p = PathBuf::from(file);
            println!("cargo:rerun-if-changed={}", p.display());
            let thumb = fs::read_to_string(p).unwrap();
            assert_eq!(thumb.len(), 43);
            thumb
        })
        .unwrap_or_default();
    fs::write(out.join("account.txt"), account).unwrap();
    for (var, dest) in [
        ("FERRGATE_CHAIN", "chain.pem"),
        ("FERRGATE_SPKI", "spki.der"),
    ] {
        println!("cargo:rerun-if-env-changed={var}");
        let path = PathBuf::from(env::var_os(var).expect("set public chain and SPKI"));
        println!("cargo:rerun-if-changed={}", path.display());
        let data = fs::read(path).unwrap();
        if dest == "spki.der" {
            assert_eq!(data.len(), 120);
        } else {
            let text = core::str::from_utf8(&data).unwrap();
            assert!(
                text.starts_with("-----BEGIN CERTIFICATE-----") && !text.contains("PRIVATE KEY")
            );
        }
        fs::write(out.join(dest), data).unwrap();
    }
    let root = env::var_os("FERRGATE_SITE").map(PathBuf::from);
    let mut files = vec![Source {
        path: "health.txt".into(),
        content_type: "text/plain".into(),
        contents: b"Ferrgate on Ferrix\n".to_vec(),
    }];
    let mut add = |path: &str, file: PathBuf, kind: &str| {
        println!("cargo:rerun-if-changed={}", file.display());
        let contents = fs::read(file).unwrap();
        assert!(contents.len() <= 65536, "large files belong on Pages");
        files.push(Source {
            path: path.into(),
            content_type: kind.into(),
            contents,
        });
    };
    if let Some(root) = root {
        assert!(root.is_absolute());
        for path in include_str!("public.txt").lines() {
            let mime = match path.rsplit('.').next().unwrap() {
                "html" => "text/html; charset=utf-8",
                "css" => "text/css",
                "js" => "text/javascript",
                "svg" => "image/svg+xml",
                "png" => "image/png",
                "xml" => "application/xml",
                "webmanifest" => "application/manifest+json",
                "txt" => "text/plain",
                _ => panic!("file type"),
            };
            if path == "index.html" {
                add("project.html", root.join(path), mime);
                add("index.html", root.join("status.html"), mime);
            } else {
                add(path, root.join(path), mime);
            }
        }
    } else {
        add(
            "index.html",
            "index.html".into(),
            "text/html; charset=utf-8",
        );
        add(
            "assets/logo-mark.svg",
            "../../../../../../docs/brand/logo-mark.svg".into(),
            "image/svg+xml",
        );
    }
    println!("cargo:rerun-if-changed=public.txt");
    let bytes = build(&files).unwrap();
    fs::write(out.join("site.sha"), ferrix_sha256::digest(&bytes)).unwrap();
    fs::write(out.join("site.fgb"), bytes).unwrap();
}
