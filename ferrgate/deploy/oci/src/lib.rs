//! Oracle's key management service, as a signer: the machine proves who it is
//! with the certificate Oracle's metadata service gives it, gets a short-lived
//! token for it, and asks the vault to sign a digest with a key that stays in
//! the vault's HSM.
//!
//! * [`Settings`]: where the services are and which key, a handed file, so the
//!   program tested against stand-ins is the one deployed.
//! * [`dns`]: the services' addresses, asked of the machine's own resolver.
//!   They are not trusted: TLS holds each service to its name.
//! * [`Client`] and [`Link`]: TLS 1.3 to a service, one request at a time.
//! * [`Session`]: the token, and [`Session::sign_digest`].
//! * [`journal`]: the machine's own log, on its way to the bucket.
//!
//! It holds no platform code: a [`Network`] opens streams. No redirects, no
//! URL from outside, and nothing secret is ever put in an [`Error`].

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod acme;
pub mod dns;
mod http;
pub mod journal;
mod kx;
#[cfg(test)]
mod live;
mod session;
mod settings;
pub mod store;
mod tls;

pub use http::Reply;
pub use session::{Session, login};
pub use settings::{Authority, Settings, SettingsError, Store};
pub use tls::{Client, Link};

/// What went wrong, for the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The service answered, with this status and not 200.
    Status(u16),
    /// Anything else, in words.
    What(&'static str),
}

/// This crate's results.
pub type Result<T> = core::result::Result<T, Error>;

/// `map_err` with a word for it.
fn what<E>(word: &'static str) -> impl FnOnce(E) -> Error {
    move |_| Error::What(word)
}

/// A connection's bytes, each call bounded in time by its maker.
pub trait Stream {
    /// Send all of `data`.
    ///
    /// # Errors
    ///
    /// The connection failed or took too long.
    fn send(&mut self, data: &[u8]) -> Result<()>;

    /// The next bytes into `into`: how many, 0 at the end.
    ///
    /// # Errors
    ///
    /// The connection failed or took too long.
    fn receive(&mut self, into: &mut [u8]) -> Result<usize>;
}

/// What the machine gives the client.
pub trait Network {
    /// A connection.
    type Connection<'a>: Stream
    where
        Self: 'a;

    /// Connect to `service`.
    ///
    /// # Errors
    ///
    /// It was not reached.
    fn open(&mut self, service: Service) -> Result<Self::Connection<'_>>;

    /// The wall clock, seconds since the epoch.
    fn clock(&self) -> u64;
}

/// The services the client speaks to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Service {
    /// The machine's metadata, in clear on its own link.
    Metadata,
    /// The identity service, which turns the machine's certificate into a
    /// token.
    Identity,
    /// The vault's signing endpoint.
    Vault,
    /// The object store.
    Store,
    /// The certificate authority.
    Authority,
}
