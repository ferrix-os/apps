//! ALPN as TLS.md §2.4 has it: the listener's protocols offered `h2` first,
//! then `http/1.1`; a client offering none is HTTP/1.1; a client offering
//! only protocols the listener does not serve is `no_application_protocol`.

#[cfg(test)]
mod common;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ferrgate_tls::conn::{Failure, Phase};
    use ferrgate_tls::{SetupError, Versions, alpn_offer};
    use rustls::AlertDescription;

    use crate::common::{LEAF, LEAF_KEY, client_config, handshake, provider, server_serving};

    const BOTH: Versions = Versions {
        http1: true,
        h2: true,
    };
    const H2: Versions = Versions {
        http1: false,
        h2: true,
    };

    fn config(versions: Versions) -> Arc<rustls::ServerConfig> {
        server_serving(LEAF, LEAF_KEY, versions).0.unwrap()
    }

    /// A client offering `offer`, in its order.
    fn offering(offer: &[&[u8]]) -> rustls::ClientConfig {
        let mut client = client_config(provider());
        client.alpn_protocols = offer.iter().map(|name| name.to_vec()).collect();
        client
    }

    #[test]
    fn the_offer_is_h2_first_then_http1() {
        assert_eq!(alpn_offer(BOTH), [b"h2".to_vec(), b"http/1.1".to_vec()]);
        assert_eq!(alpn_offer(Versions::HTTP1), [b"http/1.1".to_vec()]);
        assert_eq!(alpn_offer(H2), [b"h2".to_vec()]);
        assert!(
            alpn_offer(Versions {
                http1: false,
                h2: false
            })
            .is_empty()
        );
    }

    #[test]
    fn a_listener_with_no_version_is_refused_at_setup() {
        let (config, _) = server_serving(
            LEAF,
            LEAF_KEY,
            Versions {
                http1: false,
                h2: false,
            },
        );
        assert_eq!(config.err(), Some(SetupError::NoVersion));
    }

    #[test]
    fn h2_is_chosen_whatever_the_clients_order() {
        for offer in [&[&b"h2"[..], b"http/1.1"][..], &[b"http/1.1", b"h2"]] {
            let outcome = handshake(offering(offer), "ferrgate.test", config(BOTH));
            assert_eq!(outcome.client_error, None);
            assert_eq!(outcome.server.phase(), &Phase::Open);
            assert_eq!(outcome.server.alpn(), Some(&b"h2"[..]));
        }
        let outcome = handshake(offering(&[b"http/1.1"]), "ferrgate.test", config(BOTH));
        assert_eq!(outcome.server.alpn(), Some(&b"http/1.1"[..]));
    }

    #[test]
    fn h2_alone_does_not_fall_back_to_http1_without_alpn() {
        let outcome = handshake(offering(&[]), "ferrgate.test", config(H2));
        assert!(matches!(outcome.server.phase(), Phase::Failed(_)));
        assert!(outcome.client_error.is_some());
    }

    #[test]
    fn a_client_offering_none_is_http1() {
        for versions in [Versions::HTTP1, BOTH] {
            let outcome = handshake(offering(&[]), "ferrgate.test", config(versions));
            assert_eq!(outcome.client_error, None);
            assert_eq!(outcome.server.phase(), &Phase::Open);
            assert_eq!(outcome.server.alpn(), None);
        }
    }

    #[test]
    fn a_client_offering_only_what_is_not_served_is_no_application_protocol() {
        for (versions, offer) in [
            (BOTH, &[&b"spdy/3"[..], b"h3"][..]),
            (Versions::HTTP1, &[b"h2"]),
            (H2, &[b"http/1.1"]),
        ] {
            let outcome = handshake(offering(offer), "ferrgate.test", config(versions));
            assert_eq!(
                outcome.server.phase(),
                &Phase::Failed(Failure::Tls(rustls::Error::NoApplicationProtocol)),
                "{versions:?} {offer:?}"
            );
            assert_eq!(
                outcome.client_error,
                Some(rustls::Error::AlertReceived(
                    AlertDescription::NoApplicationProtocol
                ))
            );
        }
    }
}
