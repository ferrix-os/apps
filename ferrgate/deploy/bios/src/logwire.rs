//! One fixed-size record per channel message. No variable-length fields.
//! Each binary uses only its half of this codec.
#![allow(dead_code)]
pub fn encode(
    protocol: u8,
    status: u16,
    labels: [u8; 2],
    reason: u8,
    count: u64,
    at: u64,
) -> [u8; 32] {
    let mut b = [0u8; 32];
    b[..4].copy_from_slice(b"FGL1");
    b[4..6].copy_from_slice(&status.to_le_bytes());
    b[6..10].copy_from_slice(&[protocol, labels[0], labels[1], reason]);
    b[16..24].copy_from_slice(&count.to_le_bytes());
    b[24..].copy_from_slice(&at.to_le_bytes());
    b
}
type Fields = (
    u16,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    u64,
    u64,
);
pub fn decode(data: &[u8; 32]) -> Option<Fields> {
    if data[..4] != *b"FGL1" {
        return None;
    }
    let status = u16::from_le_bytes([data[4], data[5]]);
    let protocol = *["ops", "http1", "h3", "tls", "ip", "h2"].get(usize::from(data[6]))?;
    let method = *["unknown", "GET", "HEAD", "other"].get(usize::from(data[7]))?;
    let route = *[
        "unknown", "root", "static", "metrics", "health", "control", "other",
    ]
    .get(usize::from(data[8]))?;
    let reason = *[
        "response",
        "tls_failure",
        "quic_failure",
        "dropped",
        "tcp_unmatched",
        "backlog",
        "resource",
        "udp_unbound",
        "icmp",
        "protocol",
        "logger_attached",
        "malformed",
        "not_ours",
        "driver_queue",
        "tx_queue",
        "quic_close",
        "stream_cancel",
    ]
    .get(usize::from(data[9]))?;
    if (data[9] == 0 && !(200..600).contains(&status)) || (data[9] != 0 && status != 0) {
        return None;
    }
    let count = u64::from_le_bytes(data[16..24].try_into().ok()?);
    let at = u64::from_le_bytes(data[24..32].try_into().ok()?);
    if data[10..16] != [0; 6] || count == 0 {
        return None;
    }
    Some((status, protocol, method, route, reason, count, at))
}
