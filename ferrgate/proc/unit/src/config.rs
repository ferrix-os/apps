//! The plan a unit starts from: ferrgate's configuration (`docs/CONFIG.md`),
//! handed to the unit as a sealed data file (Ferrix's NS-4a handed files)
//! and read and validated whole by `fgconf` at the unit's start. A unit
//! with any problem in it does not start: it says each problem and ends,
//! and the service stays down after its restarts.
//!
//! What the image grants ferrgate is fixed here until the platform says it
//! (NS-6a's steered ports, NS-5a's promise): TCP 80 and 443, and a unit's
//! 32 MiB.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use ferrgate_fgconf::plan::{Grants, Plan, ServiceKind, read};
use ferrgate_fgconf::toml::parse;

/// The ports steered to ferrgate, until NS-6a's grant says them.
pub const STEERED: [u16; 2] = [80, 443];
/// The UDP ports steered to ferrgate where its configuration previews HTTP/3
/// (PHASES.md A8), whose service then declares UDP 443; none otherwise.
pub const PREVIEW_UDP: [u16; 1] = [443];
/// A unit's promise, bytes: its row's `limit_bytes`.
pub const PROMISE: u64 = 33_554_432;
/// The longest configuration read.
pub const MOST_BYTES: usize = 1_048_576;

/// The image's grants.
#[must_use]
pub fn grants() -> Grants {
    Grants {
        steered: STEERED.to_vec(),
        steered_udp: Vec::new(),
        promise: PROMISE,
    }
}

/// The plan in `bytes` (a data file's pages: its text, then zeros).
///
/// # Errors
///
/// Every problem, each a sentence with its line.
pub fn read_plan(bytes: &[u8]) -> Result<Plan, Vec<String>> {
    read_for(bytes, false)
}

pub(crate) fn read_for(bytes: &[u8], test_wire: bool) -> Result<Plan, Vec<String>> {
    let end = bytes
        .iter()
        .rposition(|&byte| byte != 0)
        .map_or(0, |last| last.saturating_add(1));
    let text = bytes.get(..end).unwrap_or(&[]);
    if text.len() > MOST_BYTES {
        return Err(vec![String::from("the configuration is longer than 1 MiB")]);
    }
    let text = core::str::from_utf8(text)
        .map_err(|_| vec![String::from("the configuration is not UTF-8")])?;
    let root = parse(text).map_err(|error| vec![format!("line {error}")])?;
    let mut grant = grants();
    if test_wire || ferrgate_fgconf::plan::previewed(&root).h3 {
        grant.steered_udp.extend(PREVIEW_UDP);
    }
    let result = if test_wire {
        let mut serving = ferrgate_fgconf::plan::SERVED;
        serving.h3 = true;
        ferrgate_fgconf::plan::read_serving(&root, &grant, serving)
    } else {
        read(&root, &grant)
    };
    result.map_err(|problems| {
        problems
            .into_iter()
            .map(|problem| format!("line {}: {}", problem.line, problem.what))
            .collect()
    })
}

/// The static service: its bundle's digest, and whether hidden names are
/// served.
#[must_use]
pub fn static_files(plan: &Plan) -> Option<([u8; 32], bool)> {
    plan.services.iter().find_map(|service| match service.kind {
        ServiceKind::Static { digest, hidden } => Some((digest, hidden)),
        _ => None,
    })
}

/// The proxy service's upstream: its IPv4 address, port, and whether the
/// client's `Host` goes up.
#[must_use]
pub fn upstream(plan: &Plan) -> Option<([u8; 4], u16, bool)> {
    plan.services.iter().find_map(|service| match service.kind {
        ServiceKind::Proxy {
            address,
            port,
            pass_host,
        } => Some((address, port, pass_host)),
        _ => None,
    })
}

/// The proxied route's prefix: the first segment of the path prefix of the
/// first router whose service is a proxy.
#[must_use]
pub fn proxied_prefix(plan: &Plan) -> Option<&str> {
    plan.routers.iter().find_map(|router| {
        let proxy = matches!(
            plan.services
                .get(router.service)
                .map(|service| &service.kind),
            Some(ServiceKind::Proxy { .. })
        );
        if proxy {
            router.rule.path_prefix.first().map(String::as_str)
        } else {
            None
        }
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::arithmetic_side_effects, reason = "test fixtures")]

    use super::*;

    const SERVE: &str = include_str!("../../../tests/serve.fgconf.toml");
    const HTTPS: &str = include_str!("../../../tests/https.fgconf.toml");
    const PROXY: &str = include_str!("../../../tests/proxy.fgconf.toml");
    const BROWSER: &str = include_str!("../../../tests/browser.fgconf.toml");
    const DEPLOY: &str = include_str!("../../../deploy/ferrgate.fgconf.toml");

    fn padded(text: &str) -> Vec<u8> {
        let mut bytes = text.as_bytes().to_vec();
        bytes.resize(bytes.len().next_multiple_of(4096), 0);
        bytes
    }

    #[test]
    fn the_test_configurations_are_plans() {
        let serve = read_plan(&padded(SERVE)).unwrap();
        assert_eq!(serve.listeners[0].port, 80);
        assert!(!serve.listeners[0].tls);
        assert_eq!(upstream(&serve), None);
        assert_eq!(proxied_prefix(&serve), None);

        let https = read_plan(&padded(HTTPS)).unwrap();
        assert!(!https.listeners[0].tls && https.listeners[0].redirect_to_https);
        assert_eq!(https.listeners[0].port, 80);
        assert!(https.listeners[1].tls);
        assert_eq!(https.listeners[1].port, 443);
        assert_eq!(
            https.certificates[0].hosts,
            ["ferrgate.test", "*.sites.test"]
        );
        assert_eq!(static_files(&https), static_files(&serve));

        let proxy = read_plan(&padded(PROXY)).unwrap();
        assert_eq!(upstream(&proxy), Some(([10, 0, 3, 2], 8080, true)));
        assert_eq!(proxied_prefix(&proxy), Some("app"));
        assert_eq!(proxy.middlewares.len(), 2);
        assert_eq!(proxy.listeners[0].max_connections_per_ip, 16);
    }

    #[test]
    fn every_shipped_configuration_is_a_plan_serving_http1_alone() {
        for (name, text) in [
            ("serve", SERVE),
            ("https", HTTPS),
            ("proxy", PROXY),
            ("browser", BROWSER),
            ("deploy", DEPLOY),
        ] {
            let plan =
                read_plan(&padded(text)).unwrap_or_else(|problems| panic!("{name}: {problems:?}"));
            for listener in &plan.listeners {
                assert_eq!(
                    listener.protocols,
                    ferrgate_fgconf::plan::Protocols::HTTP1,
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn private_udp_grant_does_not_change_the_deployment() {
        let config = include_str!("../../../tests/h3.fgconf.toml");
        let test = read_for(&padded(config), true).unwrap();
        assert_eq!(test.listeners.len(), 1);
        assert!(test.listeners[0].udp());
        assert_eq!(test.listeners[0].port, 443);
        assert!(read_plan(&padded(config)).is_err());
        assert!(read_for(&padded(&config.replace(":443", ":8443")), true).is_err());
        let files = read_plan(&padded(HTTPS)).unwrap();
        assert_eq!(static_files(&test), static_files(&files));
    }

    #[test]
    fn the_image_steers_no_udp_port_yet() {
        let quic = HTTPS.replacen("tls = true\n", "protocols = [\"h3\"]\n", 1);
        let problems = read_plan(quic.as_bytes()).unwrap_err();
        assert!(
            problems.iter().any(|problem| problem
                .contains("port 443 is not one the image steers to ferrgate (UDP)")),
            "{problems:?}"
        );
        // And, until QUIC is served, the gate says so too.
        assert_eq!(
            problems
                .iter()
                .any(|problem| problem.contains("`h3` is not served by this build yet")),
            !ferrgate_fgconf::plan::SERVED.h3,
            "{problems:?}"
        );
    }

    #[test]
    fn a_preview_opens_the_protocols_it_names_and_no_other() {
        let h2 = HTTPS.replacen(
            "tls = true\n",
            "tls = true\nprotocols = [\"http1\", \"h2\"]\n",
            1,
        );
        assert!(read_plan(h2.as_bytes()).is_err());
        let preview = |names: &str| {
            h2.replacen(
                "version = 1\n",
                &format!("version = 1\npreview = {names}\n"),
                1,
            )
        };
        let plan = read_plan(preview("[\"h2\"]").as_bytes()).unwrap();
        assert!(plan.listeners.iter().any(|listener| listener.protocols.h2));
        assert!(read_plan(preview("[\"h3\"]").as_bytes()).is_err());
        assert!(read_plan(preview("[\"h4\"]").as_bytes()).is_err());
        let deployed = include_str!("../../../deploy/oci/ferrgate.fgconf.toml")
            .replace("@SITE@", &"0".repeat(64));
        let plan = read_plan(deployed.as_bytes()).unwrap();
        assert!(
            plan.listeners
                .iter()
                .any(ferrgate_fgconf::plan::Listener::udp)
        );
        assert_eq!(proxied_prefix(&plan), Some("metrics"));
    }

    #[test]
    fn an_unsteered_port_and_an_inline_key_are_refused() {
        let unsteered = PROXY.replacen("0.0.0.0:443", "0.0.0.0:8443", 1);
        let problems = read_plan(unsteered.as_bytes()).unwrap_err();
        assert!(
            problems
                .iter()
                .any(|problem| problem.contains("port 8443 is not one the image steers")),
            "{problems:?}"
        );
        let inline = PROXY.replacen(
            "key = \"test-key\"",
            "key = \"-----BEGIN PRIVATE KEY----- MIGHAgEAMBMGByqGSM49\"",
            1,
        );
        let problems = read_plan(inline.as_bytes()).unwrap_err();
        assert!(
            problems
                .iter()
                .any(|problem| problem.contains("a private key written in the configuration")),
            "{problems:?}"
        );
        assert!(
            problems
                .iter()
                .all(|problem| !problem.contains("MIGHAgEAMBMGByqGSM49"))
        );
        assert!(read_plan(b"\xff\xfe").is_err());
        assert!(read_plan(&[]).is_err());
    }
}
