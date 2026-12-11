//! `fg-tls`'s own look at the first record (`hello::peek`) and its name
//! matching, on OpenSSL's ClientHellos and on cut and altered ones.

#[cfg(test)]
mod common;

#[cfg(test)]
mod tests {
    use ferrgate_tls::hello::{Peek, matches, peek};

    use crate::common::hex;

    fn hello() -> Vec<u8> {
        hex(include_str!("data/hello-x25519.hex"))
    }

    #[test]
    fn reads_the_server_name_of_a_whole_client_hello() {
        assert_eq!(
            peek(&hello()),
            Peek::Hello {
                server_name: Some("ferrgate.test".into())
            }
        );
        // The large hybrid ClientHello too (over 1,200 bytes of key share).
        assert_eq!(
            peek(&hex(include_str!("data/hello-rsasig.hex"))),
            Peek::Hello {
                server_name: Some("ferrgate.test".into())
            }
        );
    }

    #[test]
    fn waits_for_the_whole_first_record() {
        let bytes = hello();
        for cut in [0, 1, 4, 5, 6, bytes.len() - 1] {
            assert_eq!(peek(&bytes[..cut]), Peek::NeedMore, "cut at {cut}");
        }
    }

    #[test]
    fn refuses_what_is_not_one_whole_client_hello() {
        let bytes = hello();
        let mut other_type = bytes.clone();
        other_type[0] = 23;
        assert!(matches!(peek(&other_type), Peek::Refused(_)));
        let mut too_long = bytes.clone();
        too_long[3] = 0x40;
        too_long[4] = 0x01;
        assert!(matches!(peek(&too_long), Peek::Refused(_)));
        // The handshake message claims one byte more than the record holds:
        // a ClientHello split over records.
        let mut split = bytes.clone();
        split[8] = split[8].wrapping_add(1);
        assert!(matches!(peek(&split), Peek::Refused(_)));
        // Not a ClientHello (a ServerHello's type).
        let mut server_hello = bytes;
        server_hello[5] = 2;
        assert!(matches!(peek(&server_hello), Peek::Refused(_)));
    }

    #[test]
    fn exact_names_and_one_wildcard_label() {
        let names = ["ferrgate.test".to_owned(), "*.sites.test".to_owned()];
        assert!(matches(&names, "ferrgate.test"));
        assert!(matches(&names, "FERRGATE.test"));
        assert!(matches(&names, "a.sites.test"));
        assert!(!matches(&names, "sites.test"));
        assert!(!matches(&names, "a.b.sites.test"));
        assert!(!matches(&names, ".sites.test"));
        assert!(!matches(&names, "ferrgate.test.evil"));
    }
}
