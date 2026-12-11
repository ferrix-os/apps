//! `fg-proxy-selftest`: the app test `proxy`'s program in the guest (see
//! the lib target for what it does). Its heap, lines and clock are
//! `ferrgate-guest-glue`'s. Exit status 0 when every step passed.

#![no_std]
#![no_main]

// The heap is the glue crate's global allocator: linked for it.
use ferrgate_guest_glue as _;
use ferrix_rt::Bootstrap;

ferrix_rt::entry!(main);

fn main(_: Bootstrap) -> i32 {
    let now = ferrgate_guest_glue::realtime().map_or(0, |(seconds, _)| seconds);
    let passed = ferrgate_guest_proxy::run(now, &mut ferrgate_guest_glue::say);
    i32::from(!passed)
}
