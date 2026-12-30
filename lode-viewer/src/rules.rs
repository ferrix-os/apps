//! What the viewer adds to records as it reads them: the client's network
//! (`ferrix_lode_core::client`), whose it is ([`crate::networks`]) and a label (`ferrix_lode_core::label`), by
//! lode's built-in rules and, before them, the person's own, from
//! `~/.config/ferrix/lode/labels.rules`:
//!
//! ```text
//! label "my scanner" where FG_FIELDS ~ "my-scanner/"
//! nolabel where client = "192.0.2.0/24"
//! ```

use std::path::PathBuf;
use std::sync::OnceLock;

use ferrix_lode_core::client::{self, CLIENT};
use ferrix_lode_core::label::{self, LABEL, Label};
use ferrix_lode_core::record::Record;

/// The rules, read once: they are the same for every store shown.
static RULES: OnceLock<Vec<Label>> = OnceLock::new();

/// `name` in the person's lode directory.
#[must_use]
pub fn config(name: &str) -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .map(|config| config.join("ferrix/lode").join(name))
}

/// The rules in `text` before the built-in ones; what is wrong with it, if
/// something is, and then the built-in ones alone.
fn read(text: &str) -> (Vec<Label>, Option<String>) {
    // A test in lode's core holds every built-in rule to parse.
    let builtin = label::parse(label::BUILTIN).unwrap_or_default();
    match label::parse(text) {
        Ok(own) => (label::together(own, builtin), None),
        Err(error) => (builtin, Some(format!("line {}: {}", error.line, error.why))),
    }
}

/// The rules records are labelled by.
fn rules() -> &'static [Label] {
    RULES.get_or_init(|| {
        // The tests say what they say whoever runs them.
        let path = if cfg!(test) {
            None
        } else {
            config("labels.rules")
        };
        let text = path
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .unwrap_or_default();
        let (rules, error) = read(&text);
        if let (Some(path), Some(error)) = (path, error) {
            eprintln!("lode-viewer: {}: {error}; not used", path.display());
        }
        rules
    })
}

/// Put on `record` what the rules say of it, after its own fields. How many
/// fields that is: the store's record is the one without them.
pub fn add_to(record: &mut Record) -> usize {
    let before = record.fields.len();
    if let Some(network) = client::of(record) {
        record.push(CLIENT, network.as_bytes());
    }
    if let Some(networks) = crate::networks::table() {
        networks.add_to(record);
    }
    if let Some(label) = label::of(rules(), record) {
        record.push(LABEL, label.as_bytes());
    }
    record.fields.len() - before
}

#[cfg(test)]
mod tests {
    use super::{add_to, read};
    use ferrix_lode_core::label;
    use ferrix_lode_core::record::Record;

    #[test]
    fn a_persons_own_rules_come_first_and_a_bad_file_costs_only_them() {
        let mut record = Record::new(6, 0, 0);
        record.push("FG_STATUS", b"404");
        record.push("FG_FROM", b"192.0.2.0/24");
        record.push("MESSAGE", b"404 GET /.env");
        let (own, error) = read("label \"mine\" where message ~ \".env\"\n");
        assert_eq!((label::of(&own, &record), error), (Some("mine"), None));
        let (built_in, error) = read("label \"mine\" where message ~ /(/\n");
        assert_eq!(label::of(&built_in, &record), Some("looks for secrets"));
        assert!(error.is_some_and(|error| error.starts_with("line 1: ")));
        // The client's network is there for the labels' rules.
        assert_eq!(add_to(&mut record), 2);
        assert_eq!(record.get_str("CLIENT"), Some("192.0.2.0/24"));
        assert_eq!(record.get_str("LABEL"), Some("looks for secrets"));
        assert_eq!(add_to(&mut record), 0);
    }
}
