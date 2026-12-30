//! What this unit does between signatures: it looks in the bucket for a newer
//! site and a newer certificate chain, and has the certificate renewed. One
//! exchange at a time, so that a visitor waits for one at most.

use alloc::string::String;
use alloc::vec::Vec;

use ferrgate_crypto::Random;
use ferrgate_keys::backend::{BackendError, KeyBackend};
use ferrgate_keys::csr;
use ferrgate_keys_oci::acme::{self, Hands, Next, Order, Plan};
use ferrgate_keys_oci::journal::{self, Journal};
use ferrgate_keys_oci::{Client, Error, Network as _, Reply, Result, Service, Settings, store};
use ferrgate_latest::What;
use ferrgate_status_unit::PROOF;
use ferrgate_tls_unit::certificates;
use ferrgate_tls_unit::identity::RANDOM;
use ferrgate_unit::{LOG, LogRing, wall_seconds};
use ferrix_native_abi::types::LogLine;
use ferrix_rt::Kernel;
use ferrix_rt::native::channel::Channel;
use sha2::Digest as _;

use crate::{Tcp, Vault, millis, said};

/// Between two looks at the same object, milliseconds.
const LOOK: u64 = 60_000;
/// After a failed order the next waits this long, twice as long each time, a
/// day at most: the authority counts failures.
const AFTER_FAILURE: u64 = 3_600_000;
const LONGEST_WAIT: u64 = 86_400_000;
/// A certificate begins to be valid up to this long before it was asked for,
/// seconds: a wish for a renewal no later than that has been met by it.
const BACKDATED: u64 = 7_200;

/// The access log goes to the bucket this often, or when it is this long; past
/// the most, while the bucket is not reached, lines are lost.
const KEEP_LOG: u64 = 600_000;
const LONG_LOG: usize = 131_072;
const MOST_LOG: usize = 524_288;

/// One thing the bucket may have a newer one of.
struct Watched {
    object: &'static str,
    etag: Option<String>,
    look_at: u64,
    /// Its version: a chain's is when it begins to be valid, a site's when it
    /// was published. The image's own is not served from here.
    version: u64,
    bytes: Vec<u8>,
}

impl Watched {
    const fn new(object: &'static str, version: u64, look_at: u64) -> Self {
        Self {
            object,
            etag: None,
            look_at,
            version,
            bytes: Vec::new(),
        }
    }
}

/// The errands, and what came of them.
pub struct Errands<'s> {
    settings: &'s Settings,
    /// To the object store, and to the certificate authority.
    storekeeper: Option<Client>,
    authority: Option<Client>,
    spki: Vec<u8>,
    chain: Watched,
    site: Watched,
    /// The chain in use: valid from, until.
    valid: (u64, u64),
    /// A renewal asked for before it is due, and where that is looked for.
    wish: Watched,
    wished: u64,
    order: Option<Order>,
    /// When to go on with the order, or begin one.
    order_at: u64,
    failures_running: u32,
    log: LogRing<MOST_LOG, 8192>,
    log_at: u64,
    /// The machine's log, where this unit may read it.
    journal: Option<Journal>,
    looks: u64,
    look_failures: u64,
    renewals: u64,
    renewal_failures: u64,
}

impl<'s> Errands<'s> {
    /// The errands `settings` ask for: none, in a file without a store.
    pub fn new(
        settings: &'s Settings,
        chain: &str,
        leaf: &[u8],
    ) -> core::result::Result<Self, String> {
        let now = wall_seconds().unwrap_or(0);
        let client = |root: &[u8]| Client::new(&RANDOM, root, now, true).map_err(said);
        let valid = acme::validity(leaf).map_err(said)?;
        let spki = csr::certificate_spki(leaf)
            .map_err(|_| "the chain's leaf did not read")?
            .to_vec();
        let since = settings.store.as_ref().map_or(0, |store| store.since);
        let _ = chain;
        Ok(Self {
            settings,
            storekeeper: settings
                .store
                .as_ref()
                .map(|_| client(&settings.root))
                .transpose()?,
            authority: settings
                .authority
                .as_ref()
                .map(|authority| client(&authority.root))
                .transpose()?,
            spki,
            chain: Watched::new(store::CHAIN, valid.0, 0),
            site: Watched::new(store::SITE, since, LOOK / 2),
            valid,
            wish: Watched::new(store::RENEW, 0, LOOK / 4),
            wished: 0,
            order: None,
            // The bucket may have a renewed chain already: it is looked at first.
            order_at: 2 * LOOK,
            failures_running: 0,
            log: LogRing::default(),
            log_at: KEEP_LOG,
            journal: settings
                .store
                .as_ref()
                .map(|store| Journal::new(store.prompt.clone(), millis())),
            looks: 0,
            look_failures: 0,
            renewals: 0,
            renewal_failures: 0,
        })
    }

    /// What there is of `what` newer than the image's.
    pub fn latest(&self, what: What) -> Option<(u64, &[u8])> {
        let watched = match what {
            What::Chain => &self.chain,
            What::Site => &self.site,
        };
        (!watched.bytes.is_empty()).then_some((watched.version, watched.bytes.as_slice()))
    }

    /// For the figures: when the certificate ends, when the site was published
    /// (0 for the image's), looks at the bucket and those that failed, and
    /// certificates renewed and not, log bytes waiting and lines lost.
    pub fn facts(&mut self) -> [u64; 8] {
        self.log.expire(millis() / 1000);
        [
            self.valid.1,
            self.latest(What::Site).map_or(0, |(version, _)| version),
            self.looks,
            self.look_failures,
            self.renewals,
            self.renewal_failures,
            self.log.queued() as u64,
            self.log.lost(),
        ]
    }

    /// Do one thing that is due, if any is.
    pub fn run(&mut self, vault: &mut Vault<'_>, status: Option<&Channel<Kernel>>) {
        let t = millis();
        if self.order.is_some() {
            if t >= self.order_at {
                self.go_on(vault, status);
            }
        } else if self.storekeeper.is_some() && t >= self.chain.look_at {
            self.look(vault, What::Chain);
        } else if self.storekeeper.is_some() && t >= self.site.look_at {
            self.look(vault, What::Site);
        } else if self.authority.is_some() && t >= self.wish.look_at {
            self.look_for_wish(vault);
        } else if self.storekeeper.is_some()
            && self.log.queued() != 0
            && (t >= self.log_at
                || (self.log.queued() >= LONG_LOG && self.log_at <= t + KEEP_LOG - LOOK))
        {
            self.keep_log(vault);
        } else if self.journal.as_ref().is_some_and(|journal| journal.due(t)) {
            self.keep_journal(vault);
        } else if let Some(authority) = &self.settings.authority
            && t >= self.order_at
            && self.renewal_due(vault.reach.clock())
        {
            ferrix_rt::notice!("fg-keys-oci: has the certificate renewed");
            self.order = Some(Order::new(Plan {
                authority: match authority.host.1 {
                    443 => authority.host.0.clone(),
                    port => alloc::format!("{}:{port}", authority.host.0),
                },
                directory: authority.directory.clone(),
                account: authority.account_point.clone(),
                names: authority.names.clone(),
            }));
        }
    }

    /// Take lines of the access log.
    pub fn log(&mut self, message: &[u8]) {
        if self.storekeeper.is_some()
            && let Some(lines) = message.strip_prefix(LOG)
        {
            self.log.push(lines, millis() / 1000);
        }
    }

    /// Take what is new in the machine's log, a little at a time: a flood of it
    /// is no visitor's business.
    pub fn read_journal(&mut self, clock: u64) {
        let Some(journal) = self.journal.as_mut() else {
            return;
        };
        let mut bytes = [0_u8; LogLine::BYTES + journal::MOST_LINE + 1];
        for _ in 0..64 {
            let read = ferrix_rt::log::debug_log()
                .ok_or(ferrix_rt::native::Error::BadHandle)
                .and_then(|log| {
                    ferrix_rt::native::lift_calls::debug_read(Kernel, log, journal.next, &mut bytes)
                });
            let line = match read {
                Ok(length) => bytes.get(..length).and_then(LogLine::decode),
                Err(ferrix_rt::native::Error::ShouldWait) => return,
                // A service without `reads-log`, or a kernel without the call.
                Err(_) => None,
            };
            let Some((line, text)) = line else {
                self.journal = None;
                return;
            };
            let age = (ferrgate_unit::now() / 1000).saturating_sub(line.usec);
            journal.take(line.seq, (clock, age), line.is_kernels(), text, millis());
        }
    }

    /// Store the machine's log there is as an object of its own.
    fn keep_journal(&mut self, vault: &mut Vault<'_>) {
        let Some(mut journal) = self.journal.take() else {
            return;
        };
        let name = alloc::format!("system-{}.jsonl", vault.reach.clock());
        let settings = self.settings;
        let kept = self.at_store(vault, |session, clock| {
            session.store(settings, clock, &name, journal.lines())
        });
        let stored = matches!(&kept, Ok(reply) if reply.status == 200);
        journal.stored(stored, millis());
        self.journal = Some(journal);
        if !stored {
            self.look_failures += 1;
            if self.look_failures.is_power_of_two() {
                ferrix_rt::notice!("fg-keys-oci: the machine's log was not kept");
            }
        }
    }

    /// Write the lines there are to an object of their own.
    fn keep_log(&mut self, vault: &mut Vault<'_>) {
        self.log_at = millis() + KEEP_LOG;
        let name = alloc::format!("access-{}.jsonl", vault.reach.clock());
        let (settings, mut log) = (self.settings, core::mem::take(&mut self.log));
        let kept = self.at_store(vault, |session, clock| {
            session.store(settings, clock, &name, log.lines())
        });
        self.log = log;
        let why = match kept {
            Ok(reply) if reply.status == 200 => {
                self.log.delivered();
                return;
            }
            Ok(reply) => Error::Status(reply.status),
            Err(why) => why,
        };
        // Kept for the next time.
        self.look_failures += 1;
        if self.look_failures.is_power_of_two() {
            ferrix_rt::notice!("fg-keys-oci: the access log was not kept: {}", said(why));
        }
    }

    /// Whether two thirds of the certificate's time are over, or somebody wishes
    /// for a newer one than this.
    fn renewal_due(&self, clock: u64) -> bool {
        let (from, until) = self.valid;
        clock >= until.saturating_sub(until.saturating_sub(from) / 3)
            || self.wished > from.saturating_add(BACKDATED)
    }

    /// Whether somebody put a wish for a renewal into the bucket.
    fn look_for_wish(&mut self, vault: &mut Vault<'_>) {
        self.wish.look_at = millis() + LOOK;
        let etag = self.wish.etag.clone();
        let found = self.fetch(vault, store::RENEW, etag.as_deref());
        self.look_failures += u64::from(found.is_err());
        if let Ok(Some(reply)) = found {
            self.wish.etag.clone_from(&reply.etag);
            self.wished = core::str::from_utf8(&reply.body)
                .ok()
                .and_then(|when| when.trim().parse().ok())
                .unwrap_or(0);
        }
    }

    /// Ask the bucket for `what`, unless it is still what it was.
    fn look(&mut self, vault: &mut Vault<'_>, what: What) {
        self.looks += 1;
        let watched = match what {
            What::Chain => &mut self.chain,
            What::Site => &mut self.site,
        };
        watched.look_at = millis() + LOOK;
        let (object, etag) = (watched.object, watched.etag.clone());
        let found = self.fetch(vault, object, etag.as_deref());
        let news = match found {
            Ok(None) => return,
            Ok(Some(reply)) => {
                // Refused or not, the same bytes are not read again.
                let watched = match what {
                    What::Chain => &mut self.chain,
                    What::Site => &mut self.site,
                };
                watched.etag.clone_from(&reply.etag);
                match what {
                    What::Chain => self.take_chain(&reply.body, vault.reach.clock()),
                    What::Site => self.take_site(&reply.body),
                }
            }
            Err(why) => Err(why),
        };
        if let Err(why) = news {
            self.look_failures += 1;
            if self.look_failures.is_power_of_two() {
                ferrix_rt::notice!(
                    "fg-keys-oci: {object} not taken, {} so far: {}",
                    self.look_failures,
                    said(why)
                );
            }
        }
    }

    /// The object `name`, none if it is what `etag` names or is not there.
    fn fetch(
        &self,
        vault: &mut Vault<'_>,
        name: &str,
        etag: Option<&str>,
    ) -> Result<Option<Reply>> {
        let settings = self.settings;
        let reply = self.at_store(vault, |session, clock| {
            session.fetch(settings, clock, name, etag)
        })?;
        match reply.status {
            200 => Ok(Some(reply)),
            304 => Ok(None),
            // The store says 404 too to whom it lets see nothing.
            404 if store::is_missing(&reply.body) => Ok(None),
            status => Err(Error::Status(status)),
        }
    }

    fn at_store(
        &self,
        vault: &mut Vault<'_>,
        request: impl FnOnce(
            &mut ferrgate_keys_oci::Session,
            u64,
        ) -> Result<zeroize::Zeroizing<Vec<u8>>>,
    ) -> Result<Reply> {
        let client = self.storekeeper.as_ref().ok_or(Error::What("no store"))?;
        let store = self
            .settings
            .store
            .as_ref()
            .ok_or(Error::What("no store"))?;
        let clock = vault.reach.clock();
        client.set_time(clock)?;
        vault.session()?;
        let session = vault.session.as_mut().ok_or(Error::What("no login"))?;
        let request = request(session, clock)?;
        let mut link = client.link(&store.host.0)?;
        let mut stream: Tcp<'_> = vault.reach.open(Service::Store)?;
        let reply = link.exchange(&mut stream, &request, store::LARGEST)?;
        if reply.status == 401 {
            drop(stream);
            vault.session = None;
        }
        Ok(reply)
    }

    /// Take `text` for the chain, if it is for this key, valid now and newer.
    fn take_chain(&mut self, text: &[u8], clock: u64) -> Result<()> {
        let leaf = core::str::from_utf8(text)
            .ok()
            .and_then(|text| certificates(text).into_iter().next())
            .ok_or(Error::What("no certificate in it"))?;
        let valid = acme::validity(&leaf)?;
        if csr::certificate_spki(&leaf).ok() != Some(self.spki.as_slice()) {
            return Err(Error::What("a certificate for another key"));
        }
        if clock < valid.0 || clock >= valid.1 {
            return Err(Error::What("a certificate that is not valid now"));
        }
        if valid.0 > self.valid.0 {
            ferrix_rt::notice!("fg-keys-oci: a newer certificate, until {}", valid.1);
            self.valid = valid;
            self.chain.version = valid.0;
            self.chain.bytes = text.to_vec();
        }
        Ok(())
    }

    /// Take `object` for the site, if its publisher signed it and it is newer.
    fn take_site(&mut self, object: &[u8]) -> Result<()> {
        let store = self
            .settings
            .store
            .as_ref()
            .ok_or(Error::What("no store"))?;
        let verify = ferrgate_provider_a::PROVIDER.p384_sha384;
        let (when, bundle) = store::site(object, &store.publisher, verify)?;
        if when > self.site.version {
            ferrix_rt::notice!("fg-keys-oci: a newer site, published at {when}");
            self.site.version = when;
            self.site.bytes = bundle.to_vec();
        }
        Ok(())
    }

    /// The order's next step.
    fn go_on(&mut self, vault: &mut Vault<'_>, status: Option<&Channel<Kernel>>) {
        let (Some(mut order), Some(client), Some(authority)) = (
            self.order.take(),
            self.authority.as_ref(),
            self.settings.authority.as_ref(),
        ) else {
            return;
        };
        let mut here = Here {
            vault,
            client,
            host: &authority.host.0,
            account: &authority.account,
            names: &authority.names,
            spki: &self.spki,
            status,
        };
        let stepped = order.step(&mut here);
        let done = match stepped {
            Ok(Next::After(wait)) => {
                self.order_at = millis() + wait;
                self.order = Some(order);
                return;
            }
            Ok(Next::Done(chain)) => self.keep(vault, chain.as_bytes()),
            Err(why) => Err(why),
        };
        match done {
            Ok(()) => {
                self.renewals += 1;
                self.failures_running = 0;
                self.order_at = millis() + AFTER_FAILURE;
                ferrix_rt::notice!("fg-keys-oci: the certificate is renewed");
            }
            Err(why) => {
                self.renewal_failures += 1;
                let wait = AFTER_FAILURE
                    .saturating_mul(1 << self.failures_running.min(5))
                    .min(LONGEST_WAIT);
                self.failures_running += 1;
                self.order_at = millis() + wait;
                ferrix_rt::notice!(
                    "fg-keys-oci: no new certificate: {} {}; again in {} min",
                    said(why),
                    order.complaint(),
                    wait / 60_000
                );
            }
        }
    }

    /// Use the new chain, and put it into the bucket for the next start.
    fn keep(&mut self, vault: &mut Vault<'_>, chain: &[u8]) -> Result<()> {
        self.take_chain(chain, vault.reach.clock())?;
        let settings = self.settings;
        let stored = self.at_store(vault, |session, clock| {
            session.store(settings, clock, store::CHAIN, chain)
        });
        // Not kept, it still serves until this unit ends.
        match stored {
            Ok(reply) if reply.status == 200 => {}
            Ok(reply) => ferrix_rt::notice!(
                "fg-keys-oci: the new chain was not kept: {}",
                said(Error::Status(reply.status))
            ),
            Err(why) => {
                ferrix_rt::notice!("fg-keys-oci: the new chain was not kept: {}", said(why));
            }
        }
        Ok(())
    }
}

/// What an order uses of this machine.
struct Here<'a, 'v> {
    vault: &'a mut Vault<'v>,
    client: &'a Client,
    host: &'a str,
    account: &'a str,
    names: &'a [String],
    spki: &'a [u8],
    status: Option<&'a Channel<Kernel>>,
}

impl Hands for Here<'_, '_> {
    fn ask(&mut self, request: &[u8]) -> Result<Reply> {
        self.client.set_time(self.vault.reach.clock())?;
        let mut link = self.client.link(self.host)?;
        let mut stream = self.vault.reach.open(Service::Authority)?;
        link.exchange(&mut stream, request, acme::LARGEST)
    }

    fn sign(&mut self, digest: &[u8; 48]) -> Result<Vec<u8>> {
        self.vault.sign(self.account, digest)
    }

    fn request(&mut self) -> Result<Vec<u8>> {
        let names: Vec<&str> = self.names.iter().map(String::as_str).collect();
        let mut key = WebKey {
            vault: self.vault,
            spki: self.spki,
        };
        csr::request(&mut key, &names, &RANDOM)
            .map_err(|_| Error::What("the certificate request was not signed"))
    }

    fn show(&mut self, token: &str, proof: &str) {
        let told = [PROOF, token.as_bytes(), b" ", proof.as_bytes()].concat();
        if let Some(status) = self.status {
            let _ = status.write(&told);
        }
    }
}

/// The web key in the vault, for its own certificate request alone.
struct WebKey<'a, 'v> {
    vault: &'a mut Vault<'v>,
    spki: &'a [u8],
}

impl KeyBackend for WebKey<'_, '_> {
    fn spki(&self) -> &[u8] {
        self.spki
    }

    fn sign(
        &mut self,
        message: &[u8],
        _: &dyn Random,
    ) -> core::result::Result<Vec<u8>, BackendError> {
        let digest: [u8; 48] = sha2::Sha384::digest(message).into();
        let key = &self.vault.reach.settings.key;
        self.vault
            .sign(key, &digest)
            .map_err(|_| BackendError::Device)
    }
}
