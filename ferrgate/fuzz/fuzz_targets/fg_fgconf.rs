//! The configuration reader: no panic on any bytes; a plan it accepts
//! listens on the image's steered ports alone, each listener's limits in
//! range, and every router's service and middlewares exist.

#![no_main]

use ferrgate_fgconf::plan::{Grants, read};
use ferrgate_fgconf::toml::parse;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = core::str::from_utf8(data) else {
        return;
    };
    let Ok(root) = parse(text) else {
        return;
    };
    let grants = Grants {
        steered: vec![80, 443],
        promise: 1 << 30,
    };
    let Ok(plan) = read(&root, &grants) else {
        return;
    };
    for listener in &plan.listeners {
        assert!(grants.steered.contains(&listener.port));
        assert!(listener.max_connections >= 1 && listener.idle_timeout >= 1);
    }
    for router in &plan.routers {
        assert!(router.service < plan.services.len());
        assert!(router.middlewares.iter().all(|&at| at < plan.middlewares.len()));
    }
});
