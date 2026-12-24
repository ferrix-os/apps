fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.is_empty() {
        let c = Client::new(&Os, Os.clock()).unwrap();
        for h in [
            KMS,
            "envsiizraagpe-management.kms.eu-frankfurt-1.oraclecloud.com",
        ] {
            let mut s = Os.open(h).unwrap();
            let result = c.exchange(
                &mut s,
                h,
                format!("GET / HTTP/1.1\r\nHost: {h}\r\nConnection: close\r\n\r\n").as_bytes(),
            );
            println!("{h} {:?}", result.map(|b| b.len()));
        }
        return;
    }
    let slot = match args[0].as_str() {
        "voice" => Slot::Voice,
        "web" => Slot::Web,
        _ => panic!("slot"),
    };
    let c = Client::new(&Os, Os.clock()).unwrap();
    let mut session = federate(&mut Os, &c, |_| {}).expect("federation");
    if args.len() == 1 {
        println!(
            "{}",
            session
                .public_pem(&mut Os, &c, slot)
                .expect("public metadata")
        );
    } else {
        assert_eq!(args[1].len(), 96);
        let mut digest = [0; 48];
        for (i, b) in digest.iter_mut().enumerate() {
            *b = u8::from_str_radix(&args[1][i * 2..i * 2 + 2], 16).unwrap();
        }
        for b in session
            .sign_digest(Os.clock(), slot, &digest, |request| {
                c.exchange(&mut Os.open(KMS)?, KMS, request)
            })
            .expect("sign")
        {
            print!("{b:02x}")
        }
        println!();
    }
}
