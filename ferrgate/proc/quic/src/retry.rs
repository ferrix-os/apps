//! Address validation before allocating TLS or reassembly state.
use super::{Error, packet::long};
use alloc::{sync::Arc, vec::Vec};
use core::net::{IpAddr, SocketAddr};
use ferrgate_crypto::{Provider, Random};
use ferrgate_quic::Packet;
use ferrgate_tlsglue::quic::retry_integrity_tag;
use rustls::ServerConfig;

/// Shared listener state. Use an independent random key per listener.
pub struct Listener {
    pub(super) config: Arc<ServerConfig>,
    pub(super) random: &'static dyn Random,
    crypto: &'static Provider,
    key: [u8; 16],
}

fn aad(peer: SocketAddr, retry: &[u8], client: &[u8]) -> Vec<u8> {
    // Four bytes or sixteen, which tell the family too: the rest has its own lengths.
    let mut a = match peer.ip() {
        IpAddr::V4(address) => address.octets().to_vec(),
        IpAddr::V6(address) => address.octets().to_vec(),
    };
    a.push(u8::from(peer.is_ipv6()));
    a.extend_from_slice(&peer.port().to_be_bytes());
    a.extend_from_slice(retry);
    a.extend_from_slice(client);
    a
}

impl Listener {
    /// Require a dedicated h3 configuration with resumption disabled.
    pub fn new(
        config: Arc<ServerConfig>,
        random: &'static dyn Random,
        crypto: &'static Provider,
    ) -> Result<Self, Error> {
        if config.alpn_protocols.as_slice() != [b"h3"]
            || config.max_early_data_size != 0
            || config.send_tls13_tickets != 0
        {
            return Err(Error::Parameter);
        }
        let mut key = [0; 16];
        random.fill(&mut key).map_err(|_| Error::Crypto)?;
        Ok(Self {
            config,
            random,
            crypto,
            key,
        })
    }
    pub(super) fn cid(&self) -> Result<[u8; 16], Error> {
        let mut id = [0; 16];
        self.random.fill(&mut id).map_err(|_| Error::Crypto)?;
        Ok(id)
    }
    pub(super) fn retry(
        &self,
        peer: SocketAddr,
        now: u64,
        p: &Packet<'_>,
    ) -> Result<Vec<u8>, Error> {
        let id = self.cid()?;
        let mut out = long(0xf0, p.src, &id);
        let mut nonce = [0; 12];
        self.random.fill(&mut nonce).map_err(|_| Error::Crypto)?;
        let mut token = now.to_be_bytes().to_vec();
        token.extend_from_slice(p.dst);
        self.crypto
            .aes128_gcm
            .seal(&self.key, &nonce, &aad(peer, &id, p.src), &mut token)
            .map_err(|_| Error::Crypto)?;
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&token);
        let tag = retry_integrity_tag(self.crypto, p.dst, &out).map_err(|_| Error::Crypto)?;
        out.extend_from_slice(&tag);
        Ok(out)
    }
    pub(super) fn validate(&self, peer: SocketAddr, now: u64, p: &Packet<'_>) -> Option<Vec<u8>> {
        if p.dst.len() != 16 || !(44..=56).contains(&p.token.len()) {
            return None;
        }
        let (nonce, body) = p.token.split_first_chunk::<12>()?;
        let mut body = body.to_vec();
        let size = self
            .crypto
            .aes128_gcm
            .open(&self.key, nonce, &aad(peer, p.dst, p.src), &mut body)
            .ok()?;
        let (time, original) = body.get(..size)?.split_first_chunk::<8>()?;
        (now.checked_sub(u64::from_be_bytes(*time))? <= 10000).then(|| original.to_vec())
    }
}
