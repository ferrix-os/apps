//! Render the public telemetry counters without platform or key access.
use alloc::{format, string::String};
use core::fmt::Write;
pub struct Counters {
    pub rx: u64,
    pub tx: u64,
    pub rx_frames: u64,
    pub tx_frames: u64,
    pub open: usize,
    pub refused: u64,
    pub replies: u64,
    pub quic: [u64; 3],
    pub log_lost: u64,
    pub failed: u64,
    pub detail: [u64; 4],
    pub reasons: [u64; 6],
    pub drops: [u64; 3],
    pub driver_drops: u64,
    pub tx_drops: u64,
    pub sample: [u8; 34 * 8],
}
impl Default for Counters {
    fn default() -> Self {
        Self {
            rx: 0,
            tx: 0,
            rx_frames: 0,
            tx_frames: 0,
            open: 0,
            refused: 0,
            replies: 0,
            quic: [0; 3],
            log_lost: 0,
            failed: 0,
            detail: [0; 4],
            reasons: [0; 6],
            drops: [0; 3],
            driver_drops: 0,
            tx_drops: 0,
            sample: [0; 34 * 8],
        }
    }
}
impl Counters {
    pub fn render(&self, now: u64) -> Option<String> {
        let c = self;
        let mut w = [0u64; 34];
        for (v, b) in w.iter_mut().zip(c.sample.chunks_exact(8)) {
            let Ok(bytes) = b.try_into() else {
                return None;
            };
            *v = u64::from_le_bytes(bytes);
        }
        let [managed, free, load, sampled_ms, switches, peak, ..] = w;
        let sampled = sampled_ms / 1000;
        let uptime = now / 1000;
        if managed == 0 || free > managed || now.abs_diff(sampled_ms) > 4000 {
            return None;
        }
        let mut services = String::new();
        for (name, row) in ["net", "web", "signer", "lode"]
            .iter()
            .zip(w[12..].chunks_exact(5))
        {
            if !services.is_empty() {
                services.push(',');
            }
            let _ = write!(
                services,
                r#""{name}":{{"uptimeMs":{},"cpuNs":{},"rssKiB":{},"peakKiB":{},"restarts":{}}}"#,
                row[0],
                row[1],
                row[2] * 4,
                row[3] * 4,
                row[4]
            );
        }
        let body = format!(
            concat!(
                r#"{{"uptime":{},"sampled":{},"managedKiB":{},"freeKiB":{},"cpuBp":{},"switches":{},"#,
                r#""rx":{},"tx":{},"rxFrames":{},"txFrames":{},"open":{},"refused":{},"replies":{},"quicRx":{},"quicTx":{},"h3Replies":{},"#,
                r#""logResets":{},"serialDrops":{},"logDropped":{},"kernelMs":{},"peakKiB":{},"success":{},"failure":{},"services":{{{}}},"#,
                r#""programFrameRefusals":{},"quotaRefusals":{{"memory":{},"objects":{},"tasks":{},"kernel":{},"tables":{}}},"#,
                r#""httpErrors":{{"client":{},"server":{},"s404":{},"s500":{},"s503":{}}},"#,
                r#""unmatched":{{"tcp":{},"backlog":{},"charge":{},"udp":{},"icmp":{},"protocol":{}}},"#,
                r#""drops":{{"noSocket":{},"malformed":{},"notOurs":{},"driverQueue":{},"txQueue":{}}}}}"#
            ),
            uptime,
            sampled,
            managed * 4,
            free * 4,
            load,
            switches,
            c.rx,
            c.tx,
            c.rx_frames,
            c.tx_frames,
            c.open,
            c.refused,
            c.replies,
            c.quic[0],
            c.quic[1],
            c.quic[2],
            w[32],
            w[33],
            c.log_lost,
            now,
            peak * 4,
            c.replies.saturating_sub(c.failed),
            c.failed,
            services,
            w[11],
            w[6],
            w[7],
            w[8],
            w[9],
            w[10],
            c.detail[0],
            c.failed.saturating_sub(c.detail[0]),
            c.detail[1],
            c.detail[2],
            c.detail[3],
            c.reasons[0],
            c.reasons[1],
            c.reasons[2],
            c.reasons[3],
            c.reasons[4],
            c.reasons[5],
            c.drops[0],
            c.drops[1],
            c.drops[2],
            c.driver_drops,
            c.tx_drops
        );
        Some(body)
    }
}
