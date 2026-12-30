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
    /// Where the site, the chain and the logs are, if anywhere.
    pub store: Option<Store>,
    /// Who renews the certificate, if anybody.
    pub authority: Option<Authority>,
}

/// A bucket of the object store, and who may publish a site there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Store {
    /// The object store's name and port.
    pub host: (String, u16),
    /// The tenancy's namespace.
    pub namespace: String,
    /// The bucket.
    pub bucket: String,
    /// The publisher's key: a P-384 point, uncompressed.
    pub publisher: Vec<u8>,
    /// When the image's own site was made, seconds since the epoch: a
    /// published one must be newer.
    pub since: u64,
    /// `log-prompt`, if it is set: a line of the machine's log that holds it
    /// is stored at once, with what came before it.
    pub prompt: Option<String>,
}

/// An ACME authority and the account there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Authority {
    /// Its name and port.
    pub host: (String, u16),
    /// Its directory's path.
    pub directory: String,
    /// The root its own certificate must come from, DER.
    pub root: Vec<u8>,
    /// The account key's id in the vault. Never the web key's.
    pub account: String,
    /// The account key's point, uncompressed.
    pub account_point: Vec<u8>,
    /// The names to certify.
    pub names: Vec<String>,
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
            let known = [
                "metadata",
                "resolver",
                "identity",
                "vault",
                "key",
                "root",
                "store",
                "bucket",
                "publisher",
                "since",
                "log-prompt",
                "acme",
                "acme-root",
                "account",
                "account-key",
                "names",
            ];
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
        let key = key(of("key")?).ok_or_else(|| wrong("key"))?;
        // Each of the two is whole or not there.
        let store = if found.iter().any(|(name, _)| *name == "store") {
            let (namespace, bucket) = of("bucket")?
                .split_once('/')
                .filter(|(namespace, bucket)| plain(namespace) && plain(bucket))
                .ok_or_else(|| wrong("bucket"))?;
            Some(Store {
                host: host(of("store")?).ok_or_else(|| wrong("store"))?,
                namespace: namespace.into(),
                bucket: bucket.into(),
                publisher: point(of("publisher")?).ok_or_else(|| wrong("publisher"))?,
                since: of("since")?.parse().map_err(|_| wrong("since"))?,
                prompt: of("log-prompt").ok().map(Into::into),
            })
        } else {
            None
        };
        let authority = if found.iter().any(|(name, _)| *name == "acme") {
            // The new chain is kept in the store: without one, every start
            // would ask for another.
            if store.is_none() {
                return Err(wrong("store"));
            }
            let (host_, directory) = of("acme")?.split_once('/').ok_or_else(|| wrong("acme"))?;
            let account = self::key(of("account")?).ok_or_else(|| wrong("account"))?;
            if account == key || !plain(directory) {
                return Err(wrong("account"));
            }
            Some(Authority {
                host: host(host_).ok_or_else(|| wrong("acme"))?,
                directory: alloc::format!("/{directory}"),
                root: STANDARD
                    .decode(of("acme-root")?)
                    .map_err(|_| wrong("acme-root"))?,
                account,
                account_point: point(of("account-key")?).ok_or_else(|| wrong("account-key"))?,
                names: of("names")?
                    .split(' ')
                    .map(|name| {
                        host(&alloc::format!("{name}:1"))
                            .map(|(name, _)| name)
                            .ok_or_else(|| wrong("names"))
                    })
                    .collect::<Result<_, _>>()?,
            })
        } else {
            None
        };
        Ok(Self {
            metadata: address(of("metadata")?).ok_or_else(|| wrong("metadata"))?,
            resolver: address(of("resolver")?).ok_or_else(|| wrong("resolver"))?,
            identity: host(of("identity")?).ok_or_else(|| wrong("identity"))?,
            vault: host(of("vault")?).ok_or_else(|| wrong("vault"))?,
            key,
            root: STANDARD.decode(of("root")?).map_err(|_| wrong("root"))?,
            store,
            authority,
        })
    }
}

/// Letters, digits, dots, hyphens and underscores: nothing that could change a
/// request it is written into.
fn plain(text: &str) -> bool {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b".-_".contains(&byte);
    !text.is_empty() && text.bytes().all(plain)
}

/// A key's id in the vault.
fn key(text: &str) -> Option<String> {
    (text.starts_with("ocid1.key.") && plain(text)).then(|| text.into())
}

/// A P-384 point in base64, uncompressed.
fn point(text: &str) -> Option<Vec<u8>> {
    let point = STANDARD.decode(text).ok()?;
    (point.len() == 97 && point.first() == Some(&4)).then_some(point)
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
    fn a_store_and_an_authority_are_whole_or_absent() {
        let point = STANDARD.encode([4; 97]);
        let store = format!(
            "{GOOD}store = objects.example.com:443\nbucket = space/site\npublisher = {point}\nsince = 5\n"
        );
        let read = Settings::parse(&store).unwrap();
        assert_eq!(read.store.unwrap().bucket, "site");
        assert_eq!(read.authority, None);
        let acme = format!(
            "acme = ca.example.com:443/directory\nacme-root = AQID\naccount = ocid1.key.oc1.x.z\naccount-key = {point}\nnames = a.example.com b.example.com\n"
        );
        let whole = format!("{store}{acme}");
        let read = Settings::parse(&whole).unwrap().authority.unwrap();
        assert_eq!(read.directory, "/directory");
        assert_eq!(read.names, ["a.example.com", "b.example.com"]);
        assert_eq!(Settings::parse(&store).unwrap().store.unwrap().prompt, None);
        let prompted = Settings::parse(&alloc::format!("{whole}log-prompt = login accepted\n"));
        let store = prompted.unwrap().store.unwrap();
        assert_eq!(store.prompt.as_deref(), Some("login accepted"));
        for name in [
            "bucket",
            "publisher",
            "since",
            "acme-root",
            "account ",
            "account-key",
            "names",
        ] {
            let without: Vec<&str> = whole.lines().filter(|l| !l.starts_with(name)).collect();
            assert!(Settings::parse(&without.join("\n")).is_err(), "{name}");
        }
        assert!(Settings::parse(&format!("{GOOD}{acme}")).is_err());
        // The web key may not be the account's.
        assert!(Settings::parse(&whole.replace("oc1.x.z", "oc1.x.y")).is_err());
        assert!(Settings::parse(&whole.replace("space/site", "space/si te")).is_err());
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
