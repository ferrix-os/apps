use crate::plan::{
    Grants, Limits, Protocols, Quic, Retry, SERVED, ServiceKind, Timeouts, covers, duration_of,
    is_host, read, read_serving, size_of,
};
use crate::toml::{Error, Value, parse};

fn error(text: &str) -> Error {
    parse(text).expect_err(text)
}

#[test]
fn tables_keys_and_values_read() {
    let root = parse(
        "# a comment\n\
         title = \"ferr\\tgate \\u00e9\"\n\
         literal = 'C:\\path'\n\
         n = -1_000\n\
         flag = true\n\
         list = [ 1, 2,\n  3, # three\n]\n\
         inline = { a = 1, b.c = \"x\" }\n\
         [server]\n\
         port = 443\n\
         \"quoted key\" = 'v'\n\
         [server.tls]\n\
         on = false\n\
         [[route]]\n\
         name = \"a\"\n\
         [[route]]\n\
         name = \"b\"\n\
         [[route.step]]\n\
         x = 1\n",
    )
    .unwrap();
    assert_eq!(
        root.get("title").unwrap().value,
        Value::String("ferr\tgate é".into())
    );
    assert_eq!(
        root.get("literal").unwrap().value,
        Value::String("C:\\path".into())
    );
    assert_eq!(root.get("n").unwrap().value, Value::Integer(-1000));
    assert_eq!(root.get("flag").unwrap().value, Value::Boolean(true));
    let Value::Array(list) = &root.get("list").unwrap().value else {
        panic!("list");
    };
    assert_eq!(list.len(), 3);
    let Value::Table(inline) = &root.get("inline").unwrap().value else {
        panic!("inline");
    };
    let Value::Table(b) = &inline.get("b").unwrap().value else {
        panic!("b");
    };
    assert_eq!(b.get("c").unwrap().value, Value::String("x".into()));
    let Value::Table(server) = &root.get("server").unwrap().value else {
        panic!("server");
    };
    assert_eq!(server.get("port").unwrap().value, Value::Integer(443));
    assert_eq!(server.get("port").unwrap().line, 11);
    assert!(server.get("quoted key").is_some());
    let Value::Tables(routes) = &root.get("route").unwrap().value else {
        panic!("route");
    };
    assert_eq!(routes.len(), 2);
    assert!(routes[1].get("step").is_some());
    assert!(routes[0].get("step").is_none());
}

#[test]
fn what_toml_forbids_is_refused_with_its_place() {
    assert_eq!(error("a = 1\na = 2\n").line, 2);
    assert_eq!(error("a = 1\na = 2\n").what, "a key defined twice");
    assert_eq!(error("[a]\n[a]\n").what, "a table defined twice");
    assert_eq!(error("a = 1\n[a]\n").what, "a table defined twice");
    assert_eq!(error("a = { b = 1 }\n[a]\n").what, "a table defined twice");
    assert_eq!(
        error("a = { b = 1 }\na.c = 2\n").what,
        "a dotted key into a table defined elsewhere"
    );
    assert_eq!(
        error("[a.b]\n[a]\nb.c = 1\n").what,
        "a dotted key into a table defined elsewhere"
    );
    assert_eq!(error("a = \"x\ny\"\n").what, "a string not closed");
    assert_eq!(error("a = \"\\q\"\n").what, "an escape TOML does not have");
    assert_eq!(
        error("a = \"\u{1}\"\n").what,
        "a control character in a string"
    );
    assert_eq!(error("a = 1 b = 2\n").what, "expected the end of the line");
    assert_eq!(error("a = [1 2]\n").what, "expected , or ] in an array");
    assert_eq!(error("a\n").what, "expected = after a key");
    assert_eq!(error("= 1\n").what, "expected a key");
    assert_eq!(error("a = 1\rb = 2\n").what, "expected the end of the line");
}

#[test]
fn what_ferrgate_does_not_take_is_refused_by_name() {
    for (text, what) in [
        ("a = 1.5\n", "floats, dates and times are not taken"),
        ("a = 1979-05-27\n", "floats, dates and times are not taken"),
        ("a = inf\n", "floats, dates and times are not taken"),
        ("a = 0x1F\n", "only decimal integers are taken"),
        ("a = \"\"\"x\"\"\"\n", "multi-line strings are not taken"),
        ("a = 01\n", "not a value TOML has"),
        ("a = 1__0\n", "not a value TOML has"),
        ("a = _1\n", "not a value TOML has"),
        ("a = yes\n", "not a value TOML has"),
        ("a = 9223372036854775808\n", "an integer out of range"),
    ] {
        assert_eq!(error(text).what, what, "{text:?}");
    }
    assert_eq!(
        parse("a = -9223372036854775808\n")
            .unwrap()
            .get("a")
            .unwrap()
            .value,
        Value::Integer(i64::MIN)
    );
}

#[test]
fn the_bounds_hold() {
    let deep = format!("a = {}1{}\n", "[".repeat(10), "]".repeat(10));
    assert_eq!(error(&deep).what, "a value nested deeper than 8");
    let key = format!("{} = 1\n", "k".repeat(129));
    assert_eq!(error(&key).what, "a key longer than 128 bytes");
    let string = format!("a = \"{}\"\n", "s".repeat(65_537));
    assert_eq!(error(&string).what, "a string longer than 64 KiB");
    let items = format!("a = [{}]\n", "1,".repeat(4097));
    assert_eq!(error(&items).what, "an array of more than 4096 items");
    let big = format!("# {}\n", "x".repeat(1_048_576));
    assert_eq!(error(&big).what, "a file larger than 1 MiB");
}

const DIGEST: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

fn grants() -> Grants {
    Grants {
        steered: vec![80, 443],
        steered_udp: vec![443],
        promise: 1_536 * 1_048_576,
    }
}

fn good() -> String {
    format!(
        "[ferrgate]\nversion = 1\n\n\
         [[listener]]\nname = \"http\"\naddress = \"0.0.0.0:80\"\nredirect_to_https = true\nmax_connections = 1000\n\n\
         [[listener]]\nname = \"https\"\naddress = \"0.0.0.0:443\"\ntls = true\nmax_connections = 2000\n\n\
         [[certificate]]\nname = \"site\"\nhosts = [\"example.org\", \"*.example.org\"]\nchain = \"tls/chain.pem\"\nkey = \"site-p384\"\n\n\
         [[service]]\nname = \"files\"\nkind = \"static\"\ndigest = \"{DIGEST}\"\n\n\
         [[service]]\nname = \"app\"\nkind = \"proxy\"\nupstream = \"10.0.0.11:8080\"\n\n\
         [[middleware]]\nname = \"api\"\nkind = \"strip_prefix\"\nprefix = \"/api/\"\n\n\
         [[middleware]]\nname = \"extra\"\nkind = \"headers\"\nset = {{ x-site = \"ferrgate\" }}\n\n\
         [[router]]\nname = \"site\"\nrule = {{ host = [\"example.org\", \"www.example.org\"] }}\nservice = \"files\"\nmiddlewares = [\"extra\"]\n\n\
         [[router]]\nname = \"api\"\nrule = {{ host = [\"example.org\"], path_prefix = \"/api/\" }}\nmiddlewares = [\"api\"]\nservice = \"app\"\n"
    )
}

#[test]
fn a_good_configuration_becomes_a_plan() {
    let plan = read(&parse(&good()).unwrap(), &grants()).unwrap();
    assert_eq!(plan.listeners.len(), 2);
    assert!(plan.listeners[1].tls);
    assert_eq!(plan.listeners[0].max_connections_per_ip, 32);
    assert!(matches!(
        plan.services[0].kind,
        ServiceKind::Static { hidden: false, .. }
    ));
    assert!(matches!(
        plan.services[1].kind,
        ServiceKind::Proxy {
            address: [10, 0, 0, 11],
            port: 8080,
            pass_host: true
        }
    ));
    // The longer prefix is tried first.
    assert_eq!(plan.routers[0].name, "api");
    assert_eq!(plan.routers[0].rule.path_prefix, ["api"]);
    assert_eq!(plan.routers[1].middlewares, [1]);
}

/// The problems of the good configuration with `from` replaced by `to`.
fn problems(from: &str, to: &str) -> Vec<String> {
    let text = good();
    assert!(text.contains(from), "{from}");
    let changed = text.replacen(from, to, 1);
    match read(&parse(&changed).unwrap(), &grants()) {
        Ok(_) => Vec::new(),
        Err(problems) => problems.into_iter().map(|problem| problem.what).collect(),
    }
}

#[test]
fn every_rule_refuses_with_a_sentence() {
    let cases = [
        ("version = 1", "version = 2", "`version` is between 1 and 1"),
        (
            "max_connections = 1000",
            "max_conections = 1000",
            "`max_conections` is not a key it has",
        ),
        (
            "address = \"0.0.0.0:80\"",
            "address = \"0.0.0.0:8080\"",
            "port 8080 is not one the image steers",
        ),
        (
            "address = \"0.0.0.0:80\"",
            "address = \"10.0.0.2:80\"",
            "is 0.0.0.0 and a port",
        ),
        (
            "address = \"0.0.0.0:443\"",
            "address = \"0.0.0.0:80\"",
            "its name or port is another listener's",
        ),
        (
            "service = \"files\"",
            "service = \"nothing\"",
            "service `nothing` is not one",
        ),
        (
            "middlewares = [\"extra\"]",
            "middlewares = [\"none\"]",
            "middleware `none` is not one",
        ),
        (
            "kind = \"proxy\"",
            "kind = \"cache\"",
            "kind `cache` is not static, proxy or redirect",
        ),
        (DIGEST, "xyz", "`digest` is 64 hex digits"),
        (
            "upstream = \"10.0.0.11:8080\"",
            "upstream = \"10.0.0.256:8080\"",
            "`upstream` is an IPv4 address and a port",
        ),
        (
            "\"www.example.org\"",
            "\"WWW.example.org\"",
            "`WWW.example.org` is not a host name",
        ),
        (
            "\"*.example.org\"]",
            "\"other.org\"]",
            "host `www.example.org` is covered by no certificate",
        ),
        (
            "prefix = \"/api/\"",
            "prefix = \"/a/../b\"",
            "`prefix` is a path like /api/",
        ),
        (
            "max_connections = 2000",
            "max_connections = 9000",
            "past the promise",
        ),
        (
            "key = \"site-p384\"",
            "key = \"-----BEGIN PRIVATE KEY-----\"",
            "a private key written in the configuration",
        ),
        (
            ", path_prefix = \"/api/\" }",
            " }",
            "both match GET http://example.org/ at priority 0",
        ),
    ];
    for (from, to, expected) in cases {
        let found = problems(from, to);
        assert!(
            found.iter().any(|problem| problem.contains(expected)),
            "{from} -> {to}: {found:?}"
        );
    }
    // The secret's value is never repeated.
    let found = problems(
        "key = \"site-p384\"",
        "key = \"-----BEGIN PRIVATE KEY----- MC4CAQ\"",
    );
    assert!(found.iter().all(|problem| !problem.contains("MC4CAQ")));
}

#[test]
fn every_problem_is_reported_not_only_the_first() {
    let mut text = good().replacen("version = 1", "version = 3", 1);
    text = text.replacen("service = \"files\"", "service = \"gone\"", 1);
    text = text.replacen("address = \"0.0.0.0:80\"", "address = \"0.0.0.0:81\"", 1);
    let problems = read(&parse(&text).unwrap(), &grants()).unwrap_err();
    assert!(problems.len() >= 3, "{problems:?}");
    assert!(problems.windows(2).all(|pair| pair[0].line <= pair[1].line));
}

#[test]
fn hosts_and_wildcards() {
    assert!(is_host("example.org"));
    assert!(is_host("*.example.org"));
    assert!(is_host("10.0.0.2"));
    assert!(!is_host("*.*.example.org"));
    assert!(!is_host("a..b"));
    assert!(!is_host("-a.b"));
    assert!(!is_host("Example.org"));
    assert!(covers("*.example.org", "www.example.org"));
    assert!(!covers("*.example.org", "example.org"));
    assert!(!covers("*.example.org", "a.b.example.org"));
    assert!(covers("example.org", "example.org"));
}

/// Every protocol served: the gate opened, as the phases that serve them
/// will open it.
const ALL: Protocols = Protocols {
    http1: true,
    h2: true,
    h3: true,
};

/// The good configuration with `from` replaced by `to`, read as a build
/// serving `served`.
fn read_changed(from: &str, to: &str, served: Protocols) -> Result<crate::plan::Plan, Vec<String>> {
    let text = good();
    assert!(text.contains(from), "{from}");
    let changed = text.replacen(from, to, 1);
    read_serving(&parse(&changed).unwrap(), &grants(), served)
        .map_err(|problems| problems.into_iter().map(|problem| problem.what).collect())
}

const HTTPS: &str = "tls = true\nmax_connections = 2000\n";
const QUIC: &str = "[[listener]]\nname = \"quic\"\naddress = \"0.0.0.0:443\"\nprotocols = [\"h3\"]\nquic.retry = \"always\"\nmax_connections = 500\n\n";

#[test]
fn a_listener_serves_http1_alone_by_default_and_the_defaults_are_config_mds() {
    let plan = read(&parse(&good()).unwrap(), &grants()).unwrap();
    for listener in &plan.listeners {
        assert_eq!(listener.protocols, Protocols::HTTP1);
        assert_eq!(listener.quic, None);
        assert!(!listener.udp());
    }
    assert_eq!(
        plan.limits,
        Limits {
            h2_concurrent_streams: 100,
            h2_connection_window: 1 << 20,
            quic_streams: 100,
            requests: None,
            handshakes: None,
            tls_sessions: 0,
        }
    );
    assert_eq!(
        plan.timeouts,
        Timeouts {
            handshake_ms: 10_000
        }
    );
    let plan = read_changed(
        HTTPS,
        "tls = true\nprotocols = [\"http1\"]\nmax_connections = 2000\n",
        SERVED,
    )
    .unwrap();
    assert_eq!(plan.listeners[1].protocols, Protocols::HTTP1);
}

#[test]
fn a_protocol_the_build_does_not_serve_is_refused_by_name() {
    let h2 = |served| {
        read_changed(
            HTTPS,
            "tls = true\nprotocols = [\"h2\", \"http1\"]\nmax_connections = 2000\n",
            served,
        )
    };
    let h3 = |served| read_changed("[[certificate]]", &format!("{QUIC}[[certificate]]"), served);
    assert_eq!(
        h2(Protocols::HTTP1).unwrap_err(),
        ["[[listener]]: protocol `h2` is not served by this build yet (docs/PHASES.md A3)"]
    );
    assert_eq!(
        h3(Protocols::HTTP1).unwrap_err(),
        ["[[listener]]: protocol `h3` is not served by this build yet (docs/PHASES.md A8)"]
    );
    // `read` is the build's gate, `SERVED`: each protocol passes exactly
    // when its line says it is served.
    assert_eq!(crate::plan::served_protocols(), SERVED);
    for (name, served, text) in [
        ("h2", SERVED.h2, h2(ALL).map(|_| ()).err()),
        ("h3", SERVED.h3, h3(ALL).map(|_| ()).err()),
    ] {
        assert_eq!(text, None, "{name}");
        let changed = if name == "h2" {
            good().replacen(
                HTTPS,
                "tls = true\nprotocols = [\"h2\", \"http1\"]\nmax_connections = 2000\n",
                1,
            )
        } else {
            good().replacen("[[certificate]]", &format!("{QUIC}[[certificate]]"), 1)
        };
        assert_eq!(
            read(&parse(&changed).unwrap(), &grants()).is_ok(),
            served,
            "{name}"
        );
    }
}

#[test]
fn with_the_gate_open_h2_and_h3_listeners_become_a_plan() {
    let text = format!(
        "{}\n[limits]\nh2.concurrent_streams = 250\nh2.connection_window = \"16MiB\"\n\n[limits.quic]\nstreams = 1000\n\n[timeouts]\nhandshake = \"500ms\"\n",
        good()
            .replacen(
                HTTPS,
                "tls = true\nprotocols = [\"http1\", \"h2\"]\nmax_connections = 2000\n",
                1
            )
            .replacen("[[certificate]]", &format!("{QUIC}[[certificate]]"), 1)
    );
    let plan = read_serving(&parse(&text).unwrap(), &grants(), ALL).unwrap();
    let https = &plan.listeners[1];
    assert!(https.tls && https.protocols.h2 && https.protocols.http1 && !https.udp());
    // UDP 443 beside TCP 443.
    let quic = &plan.listeners[2];
    assert_eq!((quic.name.as_str(), quic.port), ("quic", 443));
    assert!(quic.udp() && !quic.tls);
    assert_eq!(
        quic.protocols,
        Protocols {
            http1: false,
            h2: false,
            h3: true
        }
    );
    assert_eq!(
        quic.quic,
        Some(Quic {
            retry: Retry::Always
        })
    );
    assert_eq!(
        plan.limits,
        Limits {
            h2_concurrent_streams: 250,
            h2_connection_window: 16 << 20,
            quic_streams: 1000,
            requests: None,
            handshakes: None,
            tls_sessions: 0,
        }
    );
    assert_eq!(plan.timeouts.handshake_ms, 500);
    // `quic.retry` defaults to always.
    let plan = read_changed(
        "[[certificate]]",
        &format!(
            "{}[[certificate]]",
            QUIC.replacen("quic.retry = \"always\"\n", "", 1)
        ),
        ALL,
    )
    .unwrap();
    assert_eq!(
        plan.listeners[2].quic,
        Some(Quic {
            retry: Retry::Always
        })
    );
}

#[test]
fn every_protocol_rule_refuses_with_a_sentence() {
    let quic = |to: &str| {
        format!(
            "{}[[certificate]]",
            QUIC.replacen("protocols = [\"h3\"]\n", to, 1)
        )
    };
    let cases: Vec<(&str, String, &str)> = vec![
        (
            "redirect_to_https = true\n",
            "protocols = [\"h2\"]\n".into(),
            "`h2` is only on a TLS listener: cleartext HTTP/2 (h2c) is off",
        ),
        (
            "[[certificate]]",
            quic("protocols = [\"h3\", \"h2\"]\n"),
            "`h3` is QUIC over UDP and is not mixed with `http1` or `h2`",
        ),
        (
            "[[certificate]]",
            quic("protocols = [\"http1\", \"h3\"]\n"),
            "`h3` is QUIC over UDP and is not mixed",
        ),
        (
            "[[certificate]]",
            quic("protocols = [\"h3\"]\ntls = true\n"),
            "an h3 listener's TLS is QUIC's own",
        ),
        (
            HTTPS,
            "tls = true\nquic.retry = \"always\"\nmax_connections = 2000\n".into(),
            "`quic` is for a listener whose protocols are [\"h3\"]",
        ),
        (
            "[[certificate]]",
            quic("protocols = [\"h3\"]\n").replacen("\"always\"", "\"never\"", 1),
            "`quic.retry` is \"always\"",
        ),
        (
            "[[certificate]]",
            quic("protocols = [\"h3\"]\n").replacen("quic.retry", "quic.migration", 1),
            "`migration` is not a key it has",
        ),
        (
            HTTPS,
            "tls = true\nprotocols = [\"http2\"]\nmax_connections = 2000\n".into(),
            "protocol `http2` is not http1, h2 or h3",
        ),
        (
            HTTPS,
            "tls = true\nprotocols = [\"h2\", \"h2\"]\nmax_connections = 2000\n".into(),
            "protocol `h2` is named twice",
        ),
        (
            HTTPS,
            "tls = true\nprotocols = []\nmax_connections = 2000\n".into(),
            "`protocols` names at least one",
        ),
        (
            "[[certificate]]",
            quic("protocols = [\"h3\"]\n").replacen("0.0.0.0:443", "0.0.0.0:80", 1),
            "port 80 is not one the image steers to ferrgate (UDP)",
        ),
        (
            "[[certificate]]",
            format!(
                "{}{}",
                quic("protocols = [\"h3\"]\n").replacen("[[certificate]]", "", 1),
                quic("protocols = [\"h3\"]\n").replacen("\"quic\"", "\"quic2\"", 1)
            ),
            "`quic2`: its name or port is another listener's",
        ),
        (
            "[[certificate]]",
            "[limits]\nh2.concurrent_streams = 1001\n\n[[certificate]]".into(),
            "[limits.h2]: `concurrent_streams` is between 1 and 1000",
        ),
        (
            "[[certificate]]",
            "[limits]\nh2.connection_window = \"32MiB\"\n\n[[certificate]]".into(),
            "[limits.h2]: `connection_window` is between 65535B and 16MiB",
        ),
        (
            "[[certificate]]",
            "[limits]\nh2.connection_window = 1048576\n\n[[certificate]]".into(),
            "`connection_window` is a size with its unit, like \"1MiB\"",
        ),
        (
            "[[certificate]]",
            "[limits.quic]\nstreams = 0\n\n[[certificate]]".into(),
            "[limits.quic]: `streams` is between 1 and 1000",
        ),
        (
            "[[certificate]]",
            "[limits]\nheader_count = 100\n\n[[certificate]]".into(),
            "[limits]: `header_count` is not a key it has",
        ),
        (
            "[[certificate]]",
            "[timeouts]\nhandshake = \"25h\"\n\n[[certificate]]".into(),
            "[timeouts]: `handshake` is between 100ms and 24h",
        ),
        (
            "[[certificate]]",
            "[timeouts]\nhandshake = \"10 s\"\n\n[[certificate]]".into(),
            "`handshake` is a duration with its unit, like \"10s\"",
        ),
        (
            "[[certificate]]",
            "limits = 1\n\n[[certificate]]".into(),
            "`limits` is",
        ),
    ];
    for (from, to, expected) in &cases {
        let found = read_changed(from, to, ALL).err().unwrap_or_default();
        assert!(
            found.iter().any(|problem| problem.contains(expected)),
            "{from} -> {to}: {found:?}"
        );
    }
}

#[test]
fn a_protocol_problem_is_reported_on_its_line() {
    let text = good().replacen(
        "redirect_to_https = true\n",
        "redirect_to_https = true\nprotocols = [\"h2\"]\n",
        1,
    );
    let at = text
        .lines()
        .position(|line| line.starts_with("protocols"))
        .unwrap();
    let problems = read_serving(&parse(&text).unwrap(), &grants(), ALL).unwrap_err();
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0].line, u32::try_from(at + 1).unwrap());
    // Gate closed, the same line says both.
    let problems = read_serving(&parse(&text).unwrap(), &grants(), Protocols::HTTP1).unwrap_err();
    assert_eq!(problems.len(), 2, "{problems:?}");
    assert!(
        problems
            .iter()
            .all(|problem| problem.line == u32::try_from(at + 1).unwrap())
    );
}

#[test]
fn sizes_and_durations_read_with_their_units() {
    assert_eq!(size_of("64KiB"), Some(65_536));
    assert_eq!(size_of("1MiB"), Some(1 << 20));
    assert_eq!(size_of("1GiB"), Some(1 << 30));
    assert_eq!(size_of("65535B"), Some(65_535));
    for bad in [
        "",
        "MiB",
        "1",
        "1mib",
        "1 MiB",
        "-1MiB",
        "1.5MiB",
        "9999999999999GiB",
    ] {
        assert_eq!(size_of(bad), None, "{bad}");
    }
    assert_eq!(duration_of("500ms"), Some(500));
    assert_eq!(duration_of("10s"), Some(10_000));
    assert_eq!(duration_of("5m"), Some(300_000));
    assert_eq!(duration_of("24h"), Some(86_400_000));
    assert_eq!(duration_of("365d"), Some(31_536_000_000));
    for bad in ["", "s", "10", "10S", "1h30m"] {
        assert_eq!(duration_of(bad), None, "{bad}");
    }
}

#[test]
fn a_clients_limits_and_the_sessions_kept_are_read_and_bounded() {
    let with = |limits: &str| {
        read_changed(
            "[[certificate]]",
            &format!("{limits}\n[[certificate]]"),
            SERVED,
        )
    };
    let limits = with(
        "[limits]\nrequests = { per_second = 50, burst = 200 }\nhandshakes = { per_second = 2 }\ntls = { sessions = 500 }",
    )
    .unwrap()
    .limits;
    let rate = |per_second, burst| Some(ferrgate_pace::Rate { per_second, burst });
    assert_eq!(limits.requests, rate(50_000, 200));
    assert_eq!(limits.handshakes, rate(2_000, 20));
    assert_eq!(limits.tls_sessions, 500);
    for bad in [
        "requests = { burst = 5 }",
        "requests = { per_second = 0 }",
        "requests = 5",
        "handshakes = { per_second = 1, burst = 0 }",
        "handshakes = { per_minute = 1 }",
        "tls = { sessions = 10001 }",
    ] {
        assert!(with(&format!("[limits]\n{bad}")).is_err(), "{bad}");
    }
}

#[test]
fn the_access_log_is_off_until_asked_for() {
    let with = |log: &str| {
        read_changed("version = 1\n", &format!("version = 1\n{log}\n"), SERVED)
            .map(|plan| plan.access_log)
    };
    assert_eq!(with("").ok(), Some(false));
    assert_eq!(with("log = { access = \"json\" }").ok(), Some(true));
    assert!(with("log = { access = \"text\" }").is_err());
    assert!(with("log = { access = \"json\", query = \"keep\" }").is_err());
}
