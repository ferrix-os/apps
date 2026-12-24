//! The settings file: `name = value` lines, `#` comments, each name once.

use alloc::string::String;
use alloc::vec::Vec;
use base64::{Engine as _, engine::general_purpose::STANDARD};

/// Where the services are, and the key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// The metadata service's address.
    pub metadata: ([u8; 4], u16),
    /// The resolver's address, asked over TCP.
    pub resolver: ([u8; 4], u16),
    /// The identity service's name and port.
    pub identity: (String, u16),
    /// The vault's crypto endpoint's name and port.
    pub vault: (String, u16),
    /// The key's id in the vault.
    pub key: String,
    /// The root the two services' certificates must come from, DER.
    pub root: Vec<u8>,
}

/// The line, or the missing name, that was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsError(pub String);

impl Settings {
    /// Read the file.
    ///
    /// # Errors
    ///
    /// [`SettingsError`] naming the first thing wrong.
    pub fn parse(text: &str) -> Result<Self, SettingsError> {
        let mut found: Vec<(&str, &str)> = Vec::new();
        for line in text.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let refused = || SettingsError(line.into());
            let (name, value) = line.split_once('=').ok_or_else(refused)?;
            let (name, value) = (name.trim(), value.trim());
            let known = ["metadata", "resolver", "identity", "vault", "key", "root"];
            if !known.contains(&name) || found.iter().any(|(had, _)| *had == name) {
                return Err(refused());
            }
            found.push((name, value));
        }
        let of = |name: &str| {
            found
                .iter()
                .find(|(had, _)| *had == name)
                .map(|(_, value)| *value)
                .ok_or_else(|| SettingsError(name.into()))
        };
        let wrong = |name: &str| SettingsError(name.into());
        let key = of("key")?;
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || b".-_".contains(&byte);
        if !key.starts_with("ocid1.key.") || !key.bytes().all(plain) {
            return Err(wrong("key"));
        }
        Ok(Self {
            metadata: address(of("metadata")?).ok_or_else(|| wrong("metadata"))?,
            resolver: address(of("resolver")?).ok_or_else(|| wrong("resolver"))?,
            identity: host(of("identity")?).ok_or_else(|| wrong("identity"))?,
            vault: host(of("vault")?).ok_or_else(|| wrong("vault"))?,
            key: key.into(),
            root: STANDARD.decode(of("root")?).map_err(|_| wrong("root"))?,
        })
    }
}

/// `a.b.c.d:port`.
fn address(text: &str) -> Option<([u8; 4], u16)> {
    let (address, port) = text.rsplit_once(':')?;
    let address: core::net::Ipv4Addr = address.parse().ok()?;
    Some((address.octets(), port.parse().ok()?))
}

/// `name:port`, a name DNS and a request line can carry.
fn host(text: &str) -> Option<(String, u16)> {
    let (name, port) = text.rsplit_once(':')?;
    let good = name.len() <= 253
        && name.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        });
    good.then_some((name.into(), port.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;

    const GOOD: &str = "# where\nmetadata = 169.254.169.254:80\nresolver = 169.254.169.254:53\nidentity = auth.example.com:443\nvault = kms.example.com:443\nkey = ocid1.key.oc1.x.y\nroot = AQID\n";

    #[test]
    fn a_whole_file_reads() {
        let read = Settings::parse(GOOD).unwrap();
        assert_eq!(read.metadata, ([169, 254, 169, 254], 80));
        assert_eq!(read.vault, ("kms.example.com".into(), 443));
        assert_eq!(read.root, [1, 2, 3]);
    }

    #[test]
    fn a_name_missing_twice_or_unknown_is_refused() {
        for name in ["metadata", "resolver", "identity", "vault", "key", "root"] {
            let without: Vec<&str> = GOOD.lines().filter(|l| !l.starts_with(name)).collect();
            assert_eq!(
                Settings::parse(&without.join("\n")),
                Err(SettingsError(name.into()))
            );
        }
        assert!(Settings::parse(&format!("{GOOD}root = AQID\n")).is_err());
        assert!(Settings::parse(&format!("{GOOD}proxy = x:1\n")).is_err());
    }

    #[test]
    fn a_value_that_could_change_a_request_is_refused() {
        for (from, to) in [
            ("ocid1.key.oc1.x.y", "ocid1.key.oc1\",\"x"),
            ("kms.example.com", "kms.example.com/x"),
            ("kms.example.com", "kms..com"),
            ("169.254.169.254:80", "metadata:80"),
        ] {
            assert!(Settings::parse(&GOOD.replace(from, to)).is_err(), "{to}");
        }
    }
}
