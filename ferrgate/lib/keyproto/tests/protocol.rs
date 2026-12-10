//! The key holder's protocol: requests and responses round trip, every
//! length is checked, and the CertificateVerify content is RFC 8446's.

#[cfg(test)]
mod tests {
    use ferrgate_keyproto::{
        BadResponse, Refusal, Request, encode_request, encode_response, parse_request,
        parse_response, server_verify_content, transcript_hash_of,
    };

    #[test]
    fn requests_round_trip() {
        for request in [
            Request::SignTls13Server {
                key: 513,
                transcript_hash: &[9; 32],
            },
            Request::SignTls13Server {
                key: 0,
                transcript_hash: &[9; 48],
            },
            Request::Public { key: 65535 },
        ] {
            let bytes = encode_request(&request).unwrap();
            assert_eq!(parse_request(&bytes), Ok(request));
        }
        assert_eq!(
            encode_request(&Request::SignTls13Server {
                key: 1,
                transcript_hash: &[0; 20]
            }),
            Err(Refusal::BadHashLength)
        );
    }

    #[test]
    fn responses_round_trip_and_lies_are_caught() {
        let body = [7_u8; 70];
        assert_eq!(
            parse_response(&encode_response(Ok(&body))),
            Ok(Ok(&body[..]))
        );
        assert_eq!(
            parse_response(&encode_response(Err(Refusal::RateLimited))),
            Ok(Err(Refusal::RateLimited))
        );
        // A length that lies, a refusal with a body, an unknown code, a
        // body over the bound.
        assert_eq!(parse_response(&[1, 0, 5, 0, 1, 2]), Err(BadResponse));
        assert_eq!(parse_response(&[1, 6, 1, 0, 1]), Err(BadResponse));
        assert_eq!(parse_response(&[1, 99, 0, 0]), Err(BadResponse));
        let mut long = vec![1, 0, 200, 0];
        long.extend_from_slice(&[0; 200]);
        assert_eq!(parse_response(&long), Err(BadResponse));
        assert_eq!(
            parse_response(&encode_response(Ok(&[0; 200]))),
            Ok(Err(Refusal::SigningFailed))
        );
    }

    #[test]
    fn certificate_verify_content_is_rfc_8446s() {
        let content = server_verify_content(&[0xab; 32]);
        assert_eq!(content.len(), 64 + 33 + 1 + 32);
        assert!(content[..64].iter().all(|byte| *byte == 0x20));
        assert_eq!(&content[64..97], b"TLS 1.3, server CertificateVerify");
        assert_eq!(content[97], 0);
        assert_eq!(transcript_hash_of(&content), Some(&[0xab; 32][..]));
        // The client's context, a short pad, a trailing byte: not ours.
        let mut client = content.clone();
        client[64..97].copy_from_slice(b"TLS 1.3, client CertificateVerify");
        assert_eq!(transcript_hash_of(&client), None);
        assert_eq!(transcript_hash_of(&content[1..]), None);
        let mut longer = content;
        longer.push(0);
        assert_eq!(transcript_hash_of(&longer), None);
    }
}
