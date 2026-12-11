use crate::plan::{Grants, ServiceKind, covers, is_host, read};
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
        promise: 1_536 * 1_048_576,
    }
}

fn good() -> String {
    format!(
        "[ferrgate]\nversion = 1\n\n\
         [[listener]]\nname = \"http\"\naddress = \"0.0.0.0:80\"\nredirect_to_https = true\nmax_connections = 1000\n\n\
         [[listener]]\nname = \"https\"\naddress = \"0.0.0.0:443\"\ntls = true\nmax_connections = 2000\n\n\
         [[certificate]]\nname = \"site\"\nhosts = [\"example.org\", \"*.example.org\"]\nchain = \"tls/chain.pem\"\nkey = \"site-p256\"\n\n\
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
            "key = \"site-p256\"",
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
        "key = \"site-p256\"",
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

const KEY: &str = "04\
6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296\
4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5";

/// The good configuration with an admin listener on 9180 and `[live]`.
fn live(admin: &str, live: &str) -> Result<crate::plan::Plan, Vec<String>> {
    let text = format!(
        "{}\n[[listener]]\nname = \"admin\"\naddress = \"0.0.0.0:9180\"\n{admin}\n\n{live}",
        good()
    );
    let grants = Grants {
        steered: vec![80, 443, 9180],
        promise: 1_536 * 1_048_576,
    };
    read(&parse(&text).unwrap(), &grants)
        .map_err(|problems| problems.into_iter().map(|problem| problem.what).collect())
}

const ADMIN: &str = "admin = true\nallow_from = \"10.8.0.0/24\"";

fn live_table(site: &str, key: &str) -> String {
    format!("[live]\nsite = \"{site}\"\nrelease_key = \"{key}\"\nmin_version = 4\nmin_serial = 2\n")
}

#[test]
fn an_admin_listener_and_live_become_the_plans() {
    let plan = live(ADMIN, &live_table("example.org", KEY)).unwrap();
    let admin = plan.listeners.iter().find(|listener| listener.admin).unwrap();
    assert_eq!(admin.port, 9180);
    assert_eq!(admin.allow_from, Some(([10, 8, 0, 0], 24)));
    let live = plan.live.unwrap();
    assert_eq!(live.site, "example.org");
    assert_eq!((live.min_version, live.min_serial), (4, 2));
    assert_eq!(live.release_key[0], 4);
    assert_eq!(live.release_key[64], 0xf5);
    assert!(plan.listeners.iter().filter(|listener| !listener.admin).all(|listener| listener.allow_from.is_none()));
}

#[test]
fn live_and_the_admin_listener_refuse_with_a_sentence() {
    let table = live_table("example.org", KEY);
    let cases: [(&str, String, &str); 8] = [
        ("admin = true", table.clone(), "the admin listener needs `allow_from`"),
        (ADMIN, String::new(), "an admin listener needs [live]"),
        ("", table.clone(), "[live] needs an admin listener"),
        (
            "admin = true\nallow_from = \"10.8.0.1/24\"",
            table.clone(),
            "`allow_from` is an IPv4 prefix",
        ),
        ("admin = true\nallow_from = \"10.8.0.0/33\"", table.clone(), "`allow_from` is an IPv4 prefix"),
        (ADMIN, live_table("example.org", &KEY[2..]), "`release_key` is 130 hex digits"),
        (ADMIN, live_table("example.org", &KEY.replacen("04", "02", 1)), "`release_key` is 130 hex digits"),
        (ADMIN, live_table("a.very.long.name.that.is.past.32.bytes.example", KEY), "`site` is a host name"),
    ];
    for (admin, live_text, expected) in cases {
        let problems = live(admin, &live_text).expect_err(expected);
        assert!(
            problems.iter().any(|problem| problem.contains(expected)),
            "{expected}: {problems:?}"
        );
    }
    let missing = "[live]\nsite = \"example.org\"\nrelease_key = \"KEY\"\nmin_version = 4\n".replace("KEY", KEY);
    let problems = live(ADMIN, &missing).unwrap_err();
    assert!(problems.iter().any(|problem| problem.contains("`min_serial` is missing")), "{problems:?}");
}
