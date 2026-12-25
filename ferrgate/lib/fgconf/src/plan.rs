//! The MVP's configuration (`docs/CONFIG.md` §2, cut to `docs/PHASES.md`
//! §2.1), read strictly from a [`toml`](crate::toml) document and validated
//! whole into a [`Plan`] (`docs/CONFIG.md` §5.1):
//!
//! 1. **Schema**: every table and key known, every type right, every value
//!    in its range and under its ceiling.
//! 2. **References**: every router's service and middlewares exist.
//! 3. **Names**: hosts are lower-case A-labels with at most one leading
//!    wildcard label; a listener's port is one the image steers to
//!    ferrgate ([`Grants::steered`]): a listener nobody can reach is an
//!    error, not a silent dead one.
//! 4. **Coverage**: a TLS listener has certificates, and every host a router
//!    names is covered by one of them.
//! 5. **Routing**: no two routers can match one request at one priority;
//!    the error names an example request.
//! 6. **Secrets**: a value that holds a private key is refused, and the
//!    error never repeats it.
//! 7. **Budgets**: the listeners' connections at their worst fit the
//!    service's promise ([`Grants::promise`]), the arithmetic shown.
//! 8. **Protocols**: a listener's `protocols` are `http1`, `h2` and `h3`;
//!    `h2` only over TLS (cleartext HTTP/2 is off, `docs/PHASES.md` D-19);
//!    `h3` only on a listener of its own, QUIC over UDP; and only what this
//!    build serves ([`SERVED`]): a plan naming a protocol no process serves
//!    yet is refused, not silently answered with HTTP/1.1.
//!
//! Every problem found is reported, each with its line.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use ferrgate_pace::Rate;

use crate::toml::{Item, Table, Value};

/// What the image granted ferrgate, which the plan must fit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grants {
    /// The TCP ports steered to ferrgate.
    pub steered: Vec<u16>,
    /// The UDP ports steered to ferrgate, for QUIC (`docs/PHASES.md` A8).
    pub steered_udp: Vec<u16>,
    /// The service's promise, in bytes.
    pub promise: u64,
}

/// A problem with a configuration: its line and a sentence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// The line, from 1.
    pub line: u32,
    /// What is wrong.
    pub what: String,
}

/// The HTTP versions a listener serves (`docs/CONFIG.md` §2, the names of
/// `docs/ROUTING.md` §2.1's `protocol` matcher).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Protocols {
    /// `http1`: HTTP/1.1 (and 1.0, D-19).
    pub http1: bool,
    /// `h2`: HTTP/2 over TLS, by ALPN.
    pub h2: bool,
    /// `h3`: HTTP/3 over QUIC, on UDP.
    pub h3: bool,
}

impl Protocols {
    /// `["http1"]`, a listener's default.
    pub const HTTP1: Protocols = Protocols {
        http1: true,
        h2: false,
        h3: false,
    };
}

/// What this build serves: a plan naming anything else is refused, since no
/// process would answer it (`h3` also
/// needs `fg-quic` and a UDP port in the service). Each line is the switch for its protocol.
pub const SERVED: Protocols = Protocols {
    http1: true,
    h2: true,
    h3: true,
};

/// What this build serves, [`SERVED`].
#[must_use]
pub const fn served_protocols() -> Protocols {
    SERVED
}

/// When a QUIC listener sends a Retry before it keeps any state
/// (`docs/PROTOCOLS.md` §4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retry {
    /// For every new connection: `quic.retry = "always"`, the default.
    Always,
}

/// A QUIC listener's own settings (`quic.*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quic {
    /// When it sends a Retry.
    pub retry: Retry,
}

/// A listener.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listener {
    /// Its name.
    pub name: String,
    /// Its port: TCP, or UDP when it serves `h3`.
    pub port: u16,
    /// Whether it is TLS over TCP (a QUIC listener's TLS is QUIC's own, and
    /// this is false for it).
    pub tls: bool,
    /// The HTTP versions it serves.
    pub protocols: Protocols,
    /// Its QUIC settings: `Some` exactly when it serves `h3`.
    pub quic: Option<Quic>,
    /// Whether every request is redirected to `https` (an ACME path aside,
    /// later).
    pub redirect_to_https: bool,
    /// The most connections at once.
    pub max_connections: u32,
    /// The most from one client address.
    pub max_connections_per_ip: u32,
    /// Seconds a keep-alive connection may stay quiet, no request in
    /// flight, before it is closed (`idle_timeout`, 15 by default).
    pub idle_timeout: u32,
}

impl Listener {
    /// Whether its port is UDP: a QUIC listener.
    #[must_use]
    pub const fn udp(&self) -> bool {
        self.protocols.h3
    }
}

/// `[limits]`: the defaults every listener takes (`docs/CONFIG.md` §4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// `h2.concurrent_streams`: HTTP/2 streams open at once on a connection
    /// (`SETTINGS_MAX_CONCURRENT_STREAMS`), 100 by default, at most 1,000.
    pub h2_concurrent_streams: u32,
    /// `h2.connection_window`: the HTTP/2 connection's receive window,
    /// bytes, 1 MiB by default, at most 16 MiB.
    pub h2_connection_window: u32,
    /// `quic.streams`: QUIC bidirectional streams per connection
    /// (`initial_max_streams_bidi`), 100 by default, at most 1,000.
    pub quic_streams: u32,
    /// `requests`: how many requests one client address may send, 429 past
    /// it. HTTP/3 counts its own. No limit by default.
    pub requests: Option<Rate>,
    /// `handshakes`: how many TLS connections one client address may begin,
    /// closed at once past it. HTTP/3 counts its own. No limit by default.
    pub handshakes: Option<Rate>,
    /// `tls.sessions`: how many tickets a TLS listener remembers for clients
    /// that come back, none by default, at most 10,000.
    pub tls_sessions: u32,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            h2_concurrent_streams: 100,
            h2_connection_window: 1_048_576,
            quic_streams: 100,
            requests: None,
            handshakes: None,
            tls_sessions: 0,
        }
    }
}

/// `[timeouts]`: the defaults every listener takes (`docs/PROTOCOLS.md` §7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    /// `handshake`: a TLS handshake from accept or QUIC from its first byte,
    /// milliseconds, 10 s by default.
    pub handshake_ms: u32,
}

impl Default for Timeouts {
    fn default() -> Timeouts {
        Timeouts {
            handshake_ms: 10_000,
        }
    }
}

/// A certificate, supplied: its chain in the bundle, its key in `fg-keys`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Certificate {
    /// Its name.
    pub name: String,
    /// The hosts it is for.
    pub hosts: Vec<String>,
    /// The chain's path in the bundle.
    pub chain: String,
    /// The key's id in `fg-keys`' store.
    pub key: String,
}

/// What a service does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceKind {
    /// Static files from a sealed bundle.
    Static {
        /// The bundle's SHA-256.
        digest: [u8; 32],
        /// Whether hidden names are served.
        hidden: bool,
    },
    /// One cleartext HTTP/1.1 upstream.
    Proxy {
        /// Its IPv4 address.
        address: [u8; 4],
        /// Its port.
        port: u16,
        /// Whether the client's `Host` is passed on (else the upstream's).
        pass_host: bool,
    },
    /// A redirect.
    Redirect {
        /// Where to, scheme and host (`https://example.org`).
        to: String,
        /// Whether permanent: 308, else 307.
        permanent: bool,
    },
}

/// A service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    /// Its name.
    pub name: String,
    /// What it does.
    pub kind: ServiceKind,
}

/// A middleware of the MVP's vocabulary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MiddlewareKind {
    /// Headers set on every response, beside the secure defaults.
    Headers {
        /// Lower-case names and values.
        set: Vec<(String, String)>,
    },
    /// A path prefix removed, by segment.
    StripPrefix {
        /// The prefix's segments.
        prefix: Vec<String>,
    },
}

/// A middleware.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Middleware {
    /// Its name.
    pub name: String,
    /// What it does.
    pub kind: MiddlewareKind,
}

/// A router's rule: every part must match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// The hosts, exact or `*.` and a suffix; empty for any.
    pub hosts: Vec<String>,
    /// The path prefix's segments; empty for any.
    pub path_prefix: Vec<String>,
    /// The methods; empty for any.
    pub methods: Vec<String>,
}

/// A router.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Router {
    /// Its name.
    pub name: String,
    /// Its rule.
    pub rule: Rule,
    /// Its priority: higher first; by default its prefix's length.
    pub priority: u32,
    /// Its middlewares, by index into [`Plan::middlewares`].
    pub middlewares: Vec<usize>,
    /// Its service, by index into [`Plan::services`].
    pub service: usize,
}

/// The validated configuration every process takes its part of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The listeners.
    pub listeners: Vec<Listener>,
    /// The certificates.
    pub certificates: Vec<Certificate>,
    /// The services.
    pub services: Vec<Service>,
    /// The middlewares.
    pub middlewares: Vec<Middleware>,
    /// The routers, in the order they are tried.
    pub routers: Vec<Router>,
    /// `[limits]`.
    pub limits: Limits,
    /// `[timeouts]`.
    pub timeouts: Timeouts,
    /// `[ferrgate.log]`'s `access = "json"`: requests are logged.
    pub access_log: bool,
}

/// The bytes a connection costs at its worst, across `fg-net` (129 KiB of
/// windows), `fg-tls` (42 KiB of records) and `fg-http` (64 KiB of head
/// buffers) (`docs/PROCESSES.md` §6.1's figures, estimates until measured).
pub const PER_CONNECTION: u64 = 240_640;

/// The most listeners, services, middlewares, routers or certificates.
pub const MOST_OBJECTS: usize = 1000;

/// A configuration being read: its problems so far.
struct Reading {
    problems: Vec<Problem>,
}

impl Reading {
    fn problem(&mut self, line: u32, what: String) {
        self.problems.push(Problem { line, what });
    }

    /// Check a table's keys against `known`.
    fn keys(&mut self, table: &Table, place: &str, known: &[&str]) {
        for (key, item) in table.entries() {
            if !known.contains(&key) {
                self.problem(item.line, format!("{place}: `{key}` is not a key it has"));
            }
        }
    }

    fn string(&mut self, table: &Table, place: &str, key: &str) -> Option<String> {
        match table.get(key) {
            Some(Item {
                value: Value::String(text),
                ..
            }) => Some(text.clone()),
            Some(item) => {
                self.problem(item.line, format!("{place}: `{key}` is a string"));
                None
            }
            None => {
                self.problem(table.line, format!("{place}: `{key}` is missing"));
                None
            }
        }
    }

    fn boolean(&mut self, table: &Table, place: &str, key: &str, default: bool) -> bool {
        match table.get(key) {
            Some(Item {
                value: Value::Boolean(flag),
                ..
            }) => *flag,
            Some(item) => {
                self.problem(item.line, format!("{place}: `{key}` is true or false"));
                default
            }
            None => default,
        }
    }

    fn integer(
        &mut self,
        table: &Table,
        place: &str,
        key: &str,
        range: (i64, i64),
        default: Option<i64>,
    ) -> Option<i64> {
        match table.get(key) {
            Some(Item {
                value: Value::Integer(value),
                line,
            }) => {
                if *value < range.0 || *value > range.1 {
                    self.problem(
                        *line,
                        format!("{place}: `{key}` is between {} and {}", range.0, range.1),
                    );
                    None
                } else {
                    Some(*value)
                }
            }
            Some(item) => {
                self.problem(item.line, format!("{place}: `{key}` is an integer"));
                None
            }
            None if default.is_none() => {
                self.problem(table.line, format!("{place}: `{key}` is missing"));
                None
            }
            None => default,
        }
    }

    fn strings(&mut self, table: &Table, place: &str, key: &str) -> Vec<String> {
        match table.get(key) {
            None => Vec::new(),
            Some(Item {
                value: Value::Array(items),
                line,
            }) => {
                let mut out = Vec::new();
                for item in items {
                    if let Value::String(text) = &item.value {
                        out.push(text.clone());
                    } else {
                        self.problem(*line, format!("{place}: `{key}` is an array of strings"));
                        return Vec::new();
                    }
                }
                out
            }
            Some(item) => {
                self.problem(
                    item.line,
                    format!("{place}: `{key}` is an array of strings"),
                );
                Vec::new()
            }
        }
    }

    /// The table at `key`, if there is one.
    fn table<'a>(&mut self, table: &'a Table, place: &str, key: &str) -> Option<&'a Table> {
        match table.get(key) {
            Some(Item {
                value: Value::Table(inner),
                ..
            }) => Some(inner),
            Some(item) => {
                self.problem(item.line, format!("{place}: `{key}` is a table"));
                None
            }
            None => None,
        }
    }

    /// A string with a unit at `key`, read by `unit` into a number within
    /// `range`, which `say` writes as the sentence names it.
    #[allow(
        clippy::too_many_arguments,
        reason = "each is one part of the sentence"
    )]
    fn measure(
        &mut self,
        table: &Table,
        place: &str,
        key: &str,
        unit: fn(&str) -> Option<u64>,
        what: &str,
        range: (u64, u64),
        say: fn(u64) -> String,
        default: u64,
    ) -> u64 {
        match table.get(key) {
            None => default,
            Some(Item {
                value: Value::String(text),
                line,
            }) => match unit(text) {
                Some(value) if value >= range.0 && value <= range.1 => value,
                Some(_) => {
                    self.problem(
                        *line,
                        format!(
                            "{place}: `{key}` is between {} and {}",
                            say(range.0),
                            say(range.1)
                        ),
                    );
                    default
                }
                None => {
                    self.problem(*line, format!("{place}: `{key}` is {what}"));
                    default
                }
            },
            Some(item) => {
                self.problem(item.line, format!("{place}: `{key}` is {what}"));
                default
            }
        }
    }
}

/// A size with its unit, `"64KiB"`, in bytes: `B`, `KiB`, `MiB` or `GiB`.
#[must_use]
pub fn size_of(text: &str) -> Option<u64> {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let (number, unit) = text.split_at(digits);
    let scale: u64 = match unit {
        "B" => 1,
        "KiB" => 1 << 10,
        "MiB" => 1 << 20,
        "GiB" => 1 << 30,
        _ => return None,
    };
    if number.is_empty() || number.len() > 12 {
        return None;
    }
    number.parse::<u64>().ok()?.checked_mul(scale)
}

/// A duration with its unit, `"10s"`, in milliseconds: `ms`, `s`, `m`, `h`
/// or `d`.
#[must_use]
pub fn duration_of(text: &str) -> Option<u64> {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let (number, unit) = text.split_at(digits);
    let scale: u64 = match unit {
        "ms" => 1,
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        "d" => 86_400_000,
        _ => return None,
    };
    if number.is_empty() || number.len() > 12 {
        return None;
    }
    number.parse::<u64>().ok()?.checked_mul(scale)
}

/// Bytes as the file writes them, in the largest unit that divides them.
fn say_size(bytes: u64) -> String {
    for (unit, scale) in [("GiB", 1_u64 << 30), ("MiB", 1 << 20), ("KiB", 1 << 10)] {
        if bytes >= scale && bytes.is_multiple_of(scale) {
            return format!("{}{unit}", bytes.checked_div(scale).unwrap_or(0));
        }
    }
    format!("{bytes}B")
}

/// Milliseconds as the file writes them.
fn say_duration(ms: u64) -> String {
    for (unit, scale) in [("h", 3_600_000_u64), ("m", 60_000), ("s", 1_000)] {
        if ms >= scale && ms.is_multiple_of(scale) {
            return format!("{}{unit}", ms.checked_div(scale).unwrap_or(0));
        }
    }
    format!("{ms}ms")
}

/// Whether `name` is a host name: lower-case letters, digits and hyphens in
/// labels of 1 to 63, at most 253 in all, and at most one leading `*.`.
#[must_use]
pub fn is_host(name: &str) -> bool {
    let name = name.strip_prefix("*.").unwrap_or(name);
    !name.is_empty()
        && name.len() <= 253
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        })
}

/// Whether a certificate's `pattern` covers `host` (one wildcard label).
#[must_use]
pub fn covers(pattern: &str, host: &str) -> bool {
    match pattern.strip_prefix("*.") {
        Some(suffix) => host
            .split_once('.')
            .is_some_and(|(label, rest)| !label.is_empty() && rest == suffix),
        None => pattern == host,
    }
}

/// The tables of `[[key]]` in `root`.
fn tables<'a>(root: &'a Table, key: &str, reading: &mut Reading) -> Vec<&'a Table> {
    match root.get(key) {
        None => Vec::new(),
        Some(Item {
            value: Value::Tables(tables),
            ..
        }) => {
            if tables.len() > MOST_OBJECTS {
                reading.problem(root.line, format!("more than {MOST_OBJECTS} [[{key}]]"));
            }
            tables.iter().collect()
        }
        Some(item) => {
            reading.problem(item.line, format!("`{key}` is written [[{key}]]"));
            Vec::new()
        }
    }
}

/// A listener's `address`: `0.0.0.0:PORT`, the machine's leased address.
fn port_of(address: &str) -> Option<u16> {
    let port = address.strip_prefix("0.0.0.0:")?;
    if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) || port.len() > 5 {
        return None;
    }
    port.parse().ok().filter(|&port: &u16| port != 0)
}

/// An IPv4 address and port, `a.b.c.d:port`.
fn socket_of(address: &str) -> Option<([u8; 4], u16)> {
    let (host, port) = address.rsplit_once(':')?;
    let mut octets = [0_u8; 4];
    let mut parts = host.split('.');
    for octet in &mut octets {
        let part = parts.next()?;
        if part.is_empty() || part.len() > 3 || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        *octet = part.parse().ok()?;
    }
    if parts.next().is_some() || port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    Some((octets, port.parse().ok().filter(|&port: &u16| port != 0)?))
}

/// 64 hex digits.
fn digest_of(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0_u8; 32];
    for (slot, pair) in out.iter_mut().zip(text.as_bytes().chunks(2)) {
        let pair = core::str::from_utf8(pair).ok()?;
        *slot = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(out)
}

/// Whether any string in `table`, at any depth, holds a private key.
fn find_secrets(table: &Table, reading: &mut Reading) {
    for (_, item) in table.entries() {
        find_secret(item, reading);
    }
}

fn find_secret(item: &Item, reading: &mut Reading) {
    match &item.value {
        Value::String(text) => {
            if text.contains("PRIVATE KEY") {
                reading.problem(
                    item.line,
                    "a private key written in the configuration: keys belong in fg-keys' store, named by id".to_string(),
                );
            }
        }
        Value::Array(items) => items.iter().for_each(|item| find_secret(item, reading)),
        Value::Table(table) => find_secrets(table, reading),
        Value::Tables(tables) => tables.iter().for_each(|table| find_secrets(table, reading)),
        Value::Integer(_) | Value::Boolean(_) => {}
    }
}

/// Read and validate a whole configuration against what the image grants.
///
/// # Errors
///
/// Every problem found, in the order of the file.
pub fn read(root: &Table, grants: &Grants) -> Result<Plan, Vec<Problem>> {
    read_serving(root, grants, SERVED)
}

/// [`read`], as if this build served `served`: the path tests open the gate
/// by, so what a protocol's plan says is checked before a process serves it.
pub fn read_serving(
    root: &Table,
    grants: &Grants,
    served: Protocols,
) -> Result<Plan, Vec<Problem>> {
    let mut reading = Reading {
        problems: Vec::new(),
    };
    find_secrets(root, &mut reading);
    reading.keys(
        root,
        "the file",
        &[
            "ferrgate",
            "listener",
            "certificate",
            "service",
            "middleware",
            "router",
            "limits",
            "timeouts",
        ],
    );
    let mut access_log = false;
    match root.get("ferrgate") {
        Some(Item {
            value: Value::Table(head),
            ..
        }) => {
            reading.keys(head, "[ferrgate]", &["version", "log"]);
            let _ = reading.integer(head, "[ferrgate]", "version", (1, 1), None);
            if let Some(log) = reading.table(head, "[ferrgate]", "log") {
                reading.keys(log, "[ferrgate.log]", &["access"]);
                access_log =
                    reading.string(log, "[ferrgate.log]", "access").as_deref() == Some("json");
                if !access_log {
                    reading.problem(log.line, "[ferrgate.log]: `access` is \"json\"".to_string());
                }
            }
        }
        _ => reading.problem(1, "[ferrgate] with `version = 1` is missing".to_string()),
    }
    let listeners = read_listeners(root, grants, served, &mut reading);
    let limits = read_limits(root, &mut reading);
    let timeouts = read_timeouts(root, &mut reading);
    let certificates = read_certificates(root, &mut reading);
    let services = read_services(root, &mut reading);
    let middlewares = read_middlewares(root, &mut reading);
    let routers = read_routers(root, &services, &middlewares, &mut reading);
    let plan = Plan {
        listeners,
        certificates,
        services,
        middlewares,
        routers,
        limits,
        timeouts,
        access_log,
    };
    check_coverage(&plan, root, &mut reading);
    check_ambiguity(&plan, root, &mut reading);
    check_budget(&plan, grants, root, &mut reading);
    if reading.problems.is_empty() {
        Ok(plan)
    } else {
        reading.problems.sort_by_key(|problem| problem.line);
        Err(reading.problems)
    }
}

/// What each protocol waits for, for the sentence that refuses it.
const PHASE_OF: [(&str, &str); 3] = [("http1", "MVP.4"), ("h2", "A3"), ("h3", "A8")];

/// A listener's `protocols`, with every problem said on its line; `["http1"]`
/// when there is none.
fn read_protocols(
    table: &Table,
    place: &str,
    served: Protocols,
    reading: &mut Reading,
) -> Protocols {
    let line = table.get("protocols").map_or(table.line, |item| item.line);
    if table.get("protocols").is_none() {
        return Protocols::HTTP1;
    }
    let names = reading.strings(table, place, "protocols");
    let mut protocols = Protocols {
        http1: false,
        h2: false,
        h3: false,
    };
    for name in &names {
        let slot = match name.as_str() {
            "http1" => &mut protocols.http1,
            "h2" => &mut protocols.h2,
            "h3" => &mut protocols.h3,
            other => {
                reading.problem(
                    line,
                    format!("{place}: protocol `{other}` is not http1, h2 or h3"),
                );
                continue;
            }
        };
        if *slot {
            reading.problem(line, format!("{place}: protocol `{name}` is named twice"));
        }
        *slot = true;
    }
    if !(protocols.http1 || protocols.h2 || protocols.h3) {
        if names.is_empty() {
            reading.problem(line, format!("{place}: `protocols` names at least one"));
        }
        return Protocols::HTTP1;
    }
    let wanted = [protocols.http1, protocols.h2, protocols.h3];
    let have = [served.http1, served.h2, served.h3];
    for ((name, phase), (wanted, have)) in PHASE_OF.iter().zip(wanted.iter().zip(have)) {
        if *wanted && !have {
            reading.problem(
                line,
                format!("{place}: protocol `{name}` is not served by this build yet (docs/PHASES.md {phase})"),
            );
        }
    }
    if protocols.h3 && (protocols.http1 || protocols.h2) {
        reading.problem(
            line,
            format!("{place}: `h3` is QUIC over UDP and is not mixed with `http1` or `h2`: it takes a listener of its own"),
        );
    }
    protocols
}

/// An h3 listener's `quic`: `Some` for one, and refused on any other.
fn read_quic(table: &Table, place: &str, h3: bool, reading: &mut Reading) -> Option<Quic> {
    let quic = reading.table(table, place, "quic");
    if !h3 {
        if let Some(quic) = quic {
            reading.problem(
                quic.line,
                format!("{place}: `quic` is for a listener whose protocols are [\"h3\"]"),
            );
        }
        return None;
    }
    let mut retry = Retry::Always;
    if let Some(quic) = quic {
        reading.keys(quic, place, &["retry"]);
        match quic.get("retry") {
            None => {}
            Some(Item {
                value: Value::String(text),
                ..
            }) if text == "always" => retry = Retry::Always,
            Some(item) => {
                reading.problem(item.line, format!("{place}: `quic.retry` is \"always\""))
            }
        }
    }
    Some(Quic { retry })
}

fn read_listeners(
    root: &Table,
    grants: &Grants,
    served: Protocols,
    reading: &mut Reading,
) -> Vec<Listener> {
    let mut listeners: Vec<Listener> = Vec::new();
    for table in tables(root, "listener", reading) {
        let place = "[[listener]]";
        reading.keys(
            table,
            place,
            &[
                "name",
                "address",
                "protocols",
                "tls",
                "quic",
                "redirect_to_https",
                "max_connections",
                "max_connections_per_ip",
                "idle_timeout",
            ],
        );
        let name = reading.string(table, place, "name");
        let protocols = read_protocols(table, place, served, reading);
        let udp = protocols.h3;
        let address = reading.string(table, place, "address");
        let port = address.as_deref().and_then(|address| {
            let port = port_of(address);
            if port.is_none() {
                reading.problem(
                    table.line,
                    format!("{place}: address `{address}` is 0.0.0.0 and a port"),
                );
            }
            port
        });
        let (steered, transport) = if udp {
            (&grants.steered_udp, "UDP")
        } else {
            (&grants.steered, "TCP")
        };
        if let Some(port) = port
            && !steered.contains(&port)
        {
            reading.problem(
                table.line,
                format!("{place}: port {port} is not one the image steers to ferrgate ({transport}): nobody could reach it"),
            );
        }
        if udp && let Some(item) = table.get("tls") {
            reading.problem(
                item.line,
                format!("{place}: an h3 listener's TLS is QUIC's own: `tls` is for a TCP listener"),
            );
        }
        let tls = !udp && reading.boolean(table, place, "tls", false);
        if protocols.h2 && !tls && !udp {
            reading.problem(
                table.get("protocols").map_or(table.line, |item| item.line),
                format!("{place}: `h2` is only on a TLS listener: cleartext HTTP/2 (h2c) is off (docs/PHASES.md D-19)"),
            );
        }
        let quic = read_quic(table, place, udp, reading);
        let redirect_to_https = reading.boolean(table, place, "redirect_to_https", false);
        let max_connections =
            reading.integer(table, place, "max_connections", (1, 100_000), Some(2000));
        let per_ip = reading.integer(
            table,
            place,
            "max_connections_per_ip",
            (1, 10_000),
            Some(32),
        );
        let idle = reading.integer(table, place, "idle_timeout", (1, 3_600), Some(15));
        let (Some(name), Some(port), Some(max_connections), Some(per_ip), Some(idle)) =
            (name, port, max_connections, per_ip, idle)
        else {
            continue;
        };
        // One port each on TCP and UDP: QUIC's 443 sits beside TLS's 443.
        if listeners
            .iter()
            .any(|other| other.name == name || (other.port == port && other.udp() == udp))
        {
            reading.problem(
                table.line,
                format!("{place} `{name}`: its name or port is another listener's"),
            );
            continue;
        }
        listeners.push(Listener {
            name,
            port,
            tls,
            protocols,
            quic,
            redirect_to_https,
            max_connections: u32::try_from(max_connections).unwrap_or(u32::MAX),
            max_connections_per_ip: u32::try_from(per_ip).unwrap_or(u32::MAX),
            idle_timeout: u32::try_from(idle).unwrap_or(15),
        });
    }
    listeners
}

/// `[limits]`: the HTTP/2 and QUIC limits of `docs/CONFIG.md` §4, each under
/// its ceiling.
fn read_limits(root: &Table, reading: &mut Reading) -> Limits {
    let mut limits = Limits::default();
    let Some(table) = reading.table(root, "the file", "limits") else {
        return limits;
    };
    reading.keys(
        table,
        "[limits]",
        &["h2", "quic", "tls", "requests", "handshakes"],
    );
    limits.requests = read_rate(table, "requests", reading);
    limits.handshakes = read_rate(table, "handshakes", reading);
    if let Some(tls) = reading.table(table, "[limits]", "tls") {
        let place = "[limits.tls]";
        reading.keys(tls, place, &["sessions"]);
        limits.tls_sessions = reading
            .integer(tls, place, "sessions", (0, 10_000), Some(0))
            .and_then(|sessions| u32::try_from(sessions).ok())
            .unwrap_or(0);
    }
    if let Some(h2) = reading.table(table, "[limits]", "h2") {
        let place = "[limits.h2]";
        reading.keys(h2, place, &["concurrent_streams", "connection_window"]);
        let streams = reading.integer(h2, place, "concurrent_streams", (1, 1_000), Some(100));
        limits.h2_concurrent_streams = streams
            .and_then(|streams| u32::try_from(streams).ok())
            .unwrap_or(limits.h2_concurrent_streams);
        // At least RFC 9113's initial window, which it can only be raised
        // from; at most CONFIG.md's ceiling.
        let window = reading.measure(
            h2,
            place,
            "connection_window",
            size_of,
            "a size with its unit, like \"1MiB\"",
            (65_535, 16 << 20),
            say_size,
            u64::from(limits.h2_connection_window),
        );
        limits.h2_connection_window = u32::try_from(window).unwrap_or(limits.h2_connection_window);
    }
    if let Some(quic) = reading.table(table, "[limits]", "quic") {
        let place = "[limits.quic]";
        reading.keys(quic, place, &["streams"]);
        let streams = reading.integer(quic, place, "streams", (1, 1_000), Some(100));
        limits.quic_streams = streams
            .and_then(|streams| u32::try_from(streams).ok())
            .unwrap_or(limits.quic_streams);
    }
    limits
}

/// `limits.requests` or `limits.handshakes`: how many a second, and how many at
/// once after a pause, by default ten seconds' worth.
fn read_rate(limits: &Table, key: &str, reading: &mut Reading) -> Option<Rate> {
    let table = reading.table(limits, "[limits]", key)?;
    let place = format!("[limits.{key}]");
    reading.keys(table, &place, &["per_second", "burst"]);
    let steady = reading.integer(table, &place, "per_second", (1, 100_000), None)?;
    let steady = u32::try_from(steady).ok()?;
    let burst = i64::from(steady.saturating_mul(10));
    let burst = reading.integer(table, &place, "burst", (1, 1_000_000), Some(burst))?;
    Some(Rate {
        per_second: steady.saturating_mul(1_000),
        burst: u32::try_from(burst).ok()?,
    })
}

/// `[timeouts]`: the handshake's, between 100 ms and 24 h.
fn read_timeouts(root: &Table, reading: &mut Reading) -> Timeouts {
    let mut timeouts = Timeouts::default();
    let Some(table) = reading.table(root, "the file", "timeouts") else {
        return timeouts;
    };
    let place = "[timeouts]";
    reading.keys(table, place, &["handshake"]);
    let handshake = reading.measure(
        table,
        place,
        "handshake",
        duration_of,
        "a duration with its unit, like \"10s\"",
        (100, 86_400_000),
        say_duration,
        u64::from(timeouts.handshake_ms),
    );
    timeouts.handshake_ms = u32::try_from(handshake).unwrap_or(timeouts.handshake_ms);
    timeouts
}

fn read_certificates(root: &Table, reading: &mut Reading) -> Vec<Certificate> {
    let mut certificates: Vec<Certificate> = Vec::new();
    for table in tables(root, "certificate", reading) {
        let place = "[[certificate]]";
        reading.keys(table, place, &["name", "hosts", "chain", "key"]);
        let name = reading.string(table, place, "name");
        let hosts = reading.strings(table, place, "hosts");
        let chain = reading.string(table, place, "chain");
        let key = reading.string(table, place, "key");
        if hosts.is_empty() {
            reading.problem(
                table.line,
                format!("{place}: `hosts` names at least one host"),
            );
        }
        for host in hosts.iter().filter(|host| !is_host(host)) {
            reading.problem(table.line, format!("{place}: `{host}` is not a host name"));
        }
        let (Some(name), Some(chain), Some(key)) = (name, chain, key) else {
            continue;
        };
        if certificates.iter().any(|other| other.name == name) {
            reading.problem(table.line, format!("{place} `{name}`: named twice"));
            continue;
        }
        certificates.push(Certificate {
            name,
            hosts,
            chain,
            key,
        });
    }
    certificates
}

fn read_services(root: &Table, reading: &mut Reading) -> Vec<Service> {
    let mut services: Vec<Service> = Vec::new();
    for table in tables(root, "service", reading) {
        let place = "[[service]]";
        let name = reading.string(table, place, "name");
        let kind = match reading.string(table, place, "kind").as_deref() {
            Some("static") => {
                reading.keys(table, place, &["name", "kind", "digest", "hidden"]);
                let digest = reading.string(table, place, "digest");
                let hidden = reading.boolean(table, place, "hidden", false);
                match digest.as_deref().map(digest_of) {
                    Some(Some(digest)) => Some(ServiceKind::Static { digest, hidden }),
                    Some(None) => {
                        reading.problem(
                            table.line,
                            format!("{place}: `digest` is 64 hex digits, the bundle's SHA-256"),
                        );
                        None
                    }
                    None => None,
                }
            }
            Some("proxy") => {
                reading.keys(table, place, &["name", "kind", "upstream", "pass_host"]);
                let upstream = reading.string(table, place, "upstream");
                let pass_host = reading.boolean(table, place, "pass_host", true);
                match upstream.as_deref().map(socket_of) {
                    Some(Some((address, port))) => Some(ServiceKind::Proxy {
                        address,
                        port,
                        pass_host,
                    }),
                    Some(None) => {
                        reading.problem(
                            table.line,
                            format!("{place}: `upstream` is an IPv4 address and a port"),
                        );
                        None
                    }
                    None => None,
                }
            }
            Some("redirect") => {
                reading.keys(table, place, &["name", "kind", "to", "permanent"]);
                let to = reading.string(table, place, "to");
                let permanent = reading.boolean(table, place, "permanent", true);
                match to {
                    Some(to) if redirect_ok(&to) => Some(ServiceKind::Redirect { to, permanent }),
                    Some(_) => {
                        reading.problem(
                            table.line,
                            format!("{place}: `to` is https:// or http:// and a host name"),
                        );
                        None
                    }
                    None => None,
                }
            }
            Some(other) => {
                reading.problem(
                    table.line,
                    format!("{place}: kind `{other}` is not static, proxy or redirect"),
                );
                None
            }
            None => None,
        };
        let (Some(name), Some(kind)) = (name, kind) else {
            continue;
        };
        if services.iter().any(|other| other.name == name) {
            reading.problem(table.line, format!("{place} `{name}`: named twice"));
            continue;
        }
        services.push(Service { name, kind });
    }
    services
}

/// Whether a redirect's target is a scheme and a host, nothing else.
fn redirect_ok(to: &str) -> bool {
    let host = to
        .strip_prefix("https://")
        .or_else(|| to.strip_prefix("http://"));
    host.is_some_and(|host| is_host(host) && !host.starts_with("*."))
}

fn read_middlewares(root: &Table, reading: &mut Reading) -> Vec<Middleware> {
    let mut middlewares: Vec<Middleware> = Vec::new();
    for table in tables(root, "middleware", reading) {
        let place = "[[middleware]]";
        let name = reading.string(table, place, "name");
        let kind = match reading.string(table, place, "kind").as_deref() {
            Some("headers") => Some(read_headers(table, place, reading)),
            Some("strip_prefix") => {
                reading.keys(table, place, &["name", "kind", "prefix"]);
                reading.string(table, place, "prefix").and_then(|prefix| {
                    match prefix_segments(&prefix) {
                        Some(prefix) if !prefix.is_empty() => {
                            Some(MiddlewareKind::StripPrefix { prefix })
                        }
                        _ => {
                            reading.problem(
                                table.line,
                                format!("{place}: `prefix` is a path like /api/"),
                            );
                            None
                        }
                    }
                })
            }
            Some(other) => {
                reading.problem(
                    table.line,
                    format!("{place}: kind `{other}` is not headers or strip_prefix"),
                );
                None
            }
            None => None,
        };
        let (Some(name), Some(kind)) = (name, kind) else {
            continue;
        };
        if middlewares.iter().any(|other| other.name == name) {
            reading.problem(table.line, format!("{place} `{name}`: named twice"));
            continue;
        }
        middlewares.push(Middleware { name, kind });
    }
    middlewares
}

/// A header the `headers` middleware sets: a lower-case name and a printable
/// value.
fn header_field(name: &str, value: &Value) -> Option<(String, String)> {
    let good_name = !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
    match value {
        Value::String(text)
            if good_name && text.bytes().all(|byte| matches!(byte, 0x20..=0x7E)) =>
        {
            Some((name.to_string(), text.clone()))
        }
        _ => None,
    }
}

/// A `headers` middleware's table.
fn read_headers(table: &Table, place: &str, reading: &mut Reading) -> MiddlewareKind {
    reading.keys(table, place, &["name", "kind", "set"]);
    let mut set = Vec::new();
    match table.get("set") {
        Some(Item {
            value: Value::Table(fields),
            ..
        }) => {
            for (field, item) in fields.entries() {
                match header_field(field, &item.value) {
                    Some(pair) => set.push(pair),
                    None => reading.problem(
                        item.line,
                        format!(
                            "{place}: `set.{field}` is a lower-case name and a printable value"
                        ),
                    ),
                }
            }
        }
        Some(item) => reading.problem(item.line, format!("{place}: `set` is a table of headers")),
        None => {}
    }
    MiddlewareKind::Headers { set }
}

/// A path prefix's segments, by the path rules: `/` is none.
fn prefix_segments(prefix: &str) -> Option<Vec<String>> {
    let path = ferrgate_pathrules::CanonicalPath::parse(
        prefix.as_bytes(),
        &ferrgate_pathrules::Options::default(),
    )
    .ok()?;
    Some(path.segments().to_vec())
}

fn read_routers(
    root: &Table,
    services: &[Service],
    middlewares: &[Middleware],
    reading: &mut Reading,
) -> Vec<Router> {
    let mut routers: Vec<Router> = Vec::new();
    for table in tables(root, "router", reading) {
        let place = "[[router]]";
        reading.keys(
            table,
            place,
            &["name", "rule", "priority", "middlewares", "service"],
        );
        let name = reading.string(table, place, "name");
        let service_name = reading.string(table, place, "service");
        let service = service_name.as_deref().and_then(|wanted| {
            let at = services.iter().position(|service| service.name == wanted);
            if at.is_none() {
                reading.problem(
                    table.line,
                    format!("{place}: service `{wanted}` is not one"),
                );
            }
            at
        });
        let mut chain = Vec::new();
        for wanted in reading.strings(table, place, "middlewares") {
            match middlewares
                .iter()
                .position(|middleware| middleware.name == wanted)
            {
                Some(at) => chain.push(at),
                None => reading.problem(
                    table.line,
                    format!("{place}: middleware `{wanted}` is not one"),
                ),
            }
        }
        if chain.len() > 16 {
            reading.problem(table.line, format!("{place}: more than 16 middlewares"));
        }
        let rule = match table.get("rule") {
            Some(Item {
                value: Value::Table(rule),
                line,
            }) => {
                reading.keys(rule, "rule", &["host", "path_prefix", "method"]);
                let hosts = reading.strings(rule, "rule", "host");
                for host in hosts.iter().filter(|host| !is_host(host)) {
                    reading.problem(*line, format!("rule: `{host}` is not a host name"));
                }
                let path_prefix = match rule.get("path_prefix") {
                    None => Vec::new(),
                    Some(Item {
                        value: Value::String(prefix),
                        line,
                    }) => prefix_segments(prefix).unwrap_or_else(|| {
                        reading.problem(
                            *line,
                            "rule: `path_prefix` is a path like /api/".to_string(),
                        );
                        Vec::new()
                    }),
                    Some(item) => {
                        reading.problem(item.line, "rule: `path_prefix` is a string".to_string());
                        Vec::new()
                    }
                };
                let methods = reading.strings(rule, "rule", "method");
                Rule {
                    hosts,
                    path_prefix,
                    methods,
                }
            }
            Some(item) => {
                reading.problem(item.line, format!("{place}: `rule` is a table"));
                continue;
            }
            None => Rule {
                hosts: Vec::new(),
                path_prefix: Vec::new(),
                methods: Vec::new(),
            },
        };
        let default_priority = i64::try_from(rule.path_prefix.len()).unwrap_or(0);
        let priority = reading.integer(
            table,
            place,
            "priority",
            (0, 1_000_000),
            Some(default_priority),
        );
        let (Some(name), Some(service), Some(priority)) = (name, service, priority) else {
            continue;
        };
        routers.push(Router {
            name,
            rule,
            priority: u32::try_from(priority).unwrap_or(0),
            middlewares: chain,
            service,
        });
    }
    routers.sort_by_key(|router| core::cmp::Reverse(router.priority));
    routers
}

fn line_of(root: &Table, key: &str, name: &str) -> u32 {
    match root.get(key) {
        Some(Item {
            value: Value::Tables(tables),
            ..
        }) => tables
            .iter()
            .find(|table| {
                matches!(table.get("name"), Some(Item { value: Value::String(text), .. }) if text == name)
            })
            .map_or(root.line, |table| table.line),
        _ => root.line,
    }
}

fn check_coverage(plan: &Plan, root: &Table, reading: &mut Reading) {
    if !plan
        .listeners
        .iter()
        .any(|listener| listener.tls || listener.udp())
    {
        return;
    }
    if plan.certificates.is_empty() {
        reading.problem(
            root.line,
            "a TLS listener, and no [[certificate]]".to_string(),
        );
        return;
    }
    for router in &plan.routers {
        for host in &router.rule.hosts {
            let covered = plan.certificates.iter().any(|certificate| {
                certificate
                    .hosts
                    .iter()
                    .any(|pattern| covers(pattern, host) || pattern == host)
            });
            if !covered {
                reading.problem(
                    line_of(root, "router", &router.name),
                    format!(
                        "router `{}`: host `{host}` is covered by no certificate",
                        router.name
                    ),
                );
            }
        }
    }
}

/// Whether two routers' host sets can both match one host.
fn hosts_meet(one: &[String], other: &[String]) -> Option<String> {
    if one.is_empty() {
        return Some(
            other
                .first()
                .cloned()
                .unwrap_or_else(|| "example.org".to_string()),
        );
    }
    if other.is_empty() {
        return one.first().cloned();
    }
    for a in one {
        for b in other {
            let example = match (a.strip_prefix("*."), b.strip_prefix("*.")) {
                (None, None) => (a == b).then(|| a.clone()),
                (Some(_), None) => covers(a, b).then(|| b.clone()),
                (None, Some(_)) => covers(b, a).then(|| a.clone()),
                (Some(x), Some(y)) => (x == y).then(|| format!("a.{x}")),
            };
            if example.is_some() {
                return example;
            }
        }
    }
    None
}

fn check_ambiguity(plan: &Plan, root: &Table, reading: &mut Reading) {
    for (at, one) in plan.routers.iter().enumerate() {
        for other in plan.routers.iter().skip(at.saturating_add(1)) {
            if one.priority != other.priority {
                continue;
            }
            let Some(host) = hosts_meet(&one.rule.hosts, &other.rule.hosts) else {
                continue;
            };
            let longer = if one.rule.path_prefix.len() >= other.rule.path_prefix.len() {
                &one.rule.path_prefix
            } else {
                &other.rule.path_prefix
            };
            let shorter = if one.rule.path_prefix.len() >= other.rule.path_prefix.len() {
                &other.rule.path_prefix
            } else {
                &one.rule.path_prefix
            };
            if !longer.starts_with(shorter) {
                continue;
            }
            let method = match (one.rule.methods.is_empty(), other.rule.methods.is_empty()) {
                (true, true) => Some("GET".to_string()),
                (true, false) => other.rule.methods.first().cloned(),
                (false, true) => one.rule.methods.first().cloned(),
                (false, false) => one
                    .rule
                    .methods
                    .iter()
                    .find(|method| other.rule.methods.contains(method))
                    .cloned(),
            };
            let Some(method) = method else {
                continue;
            };
            let path: String = longer.iter().map(|segment| format!("/{segment}")).collect();
            reading.problem(
                line_of(root, "router", &other.name),
                format!(
                    "routers `{}` and `{}` both match {method} http://{host}{}/ at priority {}",
                    one.name, other.name, path, one.priority
                ),
            );
        }
    }
}

fn check_budget(plan: &Plan, grants: &Grants, root: &Table, reading: &mut Reading) {
    let connections = plan.listeners.iter().fold(0_u64, |sum, listener| {
        sum.saturating_add(u64::from(listener.max_connections))
    });
    let need = connections.saturating_mul(PER_CONNECTION);
    if need > grants.promise {
        reading.problem(
            root.line,
            format!(
                "the listeners' {connections} connections at {PER_CONNECTION} bytes each need {need} bytes, past the promise of {}",
                grants.promise
            ),
        );
    }
}
