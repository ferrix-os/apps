#![allow(
    clippy::arithmetic_side_effects,
    reason = "test fixtures: small known numbers"
)]

use core::time::Duration;

use ferrix_restart::{Ended, Instant};

use super::*;

fn at(millis: u64) -> Instant {
    Instant::from_millis(millis)
}

#[test]
fn the_long_lived_children_start_after_config_with_listeners_last() {
    assert_eq!(Kind::ALL[0], Kind::Config);
    assert_eq!(Kind::START_ORDER.first(), Some(&Kind::Net));
    // fg-tls takes connections from listeners fg-net opens last, so it
    // starts after everything a request reaches.
    assert_eq!(Kind::START_ORDER.last(), Some(&Kind::Tls));
    let http = Kind::START_ORDER
        .iter()
        .position(|&kind| kind == Kind::Http);
    let files = Kind::START_ORDER
        .iter()
        .position(|&kind| kind == Kind::Files);
    let proxy = Kind::START_ORDER
        .iter()
        .position(|&kind| kind == Kind::Proxy);
    assert!(files < http && proxy < http);
    for kind in Kind::ALL {
        assert!(kind.image().starts_with("fg-"));
        assert_eq!(Kind::ALL[kind.index()], kind);
    }
}

#[test]
fn ready_is_said_once_every_long_lived_child_is() {
    let mut supervisor = Supervisor::new();
    assert!(!supervisor.all_ready());
    for kind in Kind::START_ORDER {
        assert!(supervisor.start(kind, at(0)));
        assert_eq!(supervisor.state(kind), State::Starting);
        supervisor.ready(kind);
        assert_eq!(supervisor.state(kind), State::Ready);
    }
    assert!(supervisor.all_ready());
}

#[test]
fn config_ending_on_purpose_is_left_ended() {
    let mut supervisor = Supervisor::new();
    assert!(supervisor.start(Kind::Config, at(0)));
    assert_eq!(
        supervisor.ended(Kind::Config, Ended::Success, at(10)),
        Action::Leave
    );
    assert_eq!(supervisor.state(Kind::Config), State::Stopped);
    // A failure restarts it.
    let mut supervisor = Supervisor::new();
    assert!(supervisor.start(Kind::Config, at(0)));
    assert!(matches!(
        supervisor.ended(Kind::Config, Ended::CoreDump, at(10)),
        Action::StartAt(_)
    ));
}

#[test]
fn a_faulted_child_restarts_with_a_doubling_delay_then_is_quarantined() {
    let mut supervisor = Supervisor::new();
    assert!(supervisor.start(Kind::Http, at(0)));
    let mut now = 0;
    let mut delays = Vec::new();
    // Four restarts fit in the window with the first start: five starts.
    for _ in 0..4 {
        now += 1;
        match supervisor.ended(Kind::Http, Ended::CoreDump, at(now)) {
            Action::StartAt(when) => {
                let delay = when.saturating_since(at(now));
                delays.push(delay);
                assert_eq!(supervisor.state(Kind::Http), State::Waiting(when));
                let due: Vec<Kind> = supervisor.due(when).collect();
                assert_eq!(due, [Kind::Http]);
                assert_eq!(supervisor.state(Kind::Http), State::Starting);
                now = when.as_nanos() / 1_000_000;
            }
            other => panic!("restart {} gave {other:?}", delays.len()),
        }
    }
    assert_eq!(
        delays,
        [
            Duration::from_millis(100),
            Duration::from_millis(200),
            Duration::from_millis(400),
            Duration::from_millis(800)
        ]
    );
    // The sixth start in ten seconds is not made.
    assert_eq!(
        supervisor.ended(Kind::Http, Ended::CoreDump, at(now + 1)),
        Action::Quarantine
    );
    assert_eq!(supervisor.state(Kind::Http), State::Quarantined);
    assert!(supervisor.degraded());
    assert_eq!(
        supervisor.ended(Kind::Http, Ended::CoreDump, at(now + 2)),
        Action::Quarantine
    );
    assert!(!supervisor.start(Kind::Http, at(now + 100_000)));
    // Its siblings are untouched.
    assert_eq!(supervisor.state(Kind::Net), State::Down);
}

#[test]
fn starts_spread_over_more_than_the_window_are_not_quarantined() {
    let mut supervisor = Supervisor::new();
    assert!(supervisor.start(Kind::Net, at(0)));
    let mut now = 0;
    for _ in 0..20 {
        now += 11_000;
        let action = supervisor.ended(Kind::Net, Ended::Signal, at(now));
        assert!(
            matches!(action, Action::StartAt(_) | Action::StartNow),
            "{action:?}"
        );
    }
    assert!(!supervisor.degraded());
}

#[test]
fn only_due_restarts_are_due() {
    let mut supervisor = Supervisor::new();
    assert!(supervisor.start(Kind::Net, at(0)));
    assert!(supervisor.start(Kind::Tls, at(0)));
    let Action::StartAt(net) = supervisor.ended(Kind::Net, Ended::Signal, at(1)) else {
        panic!("net was not restarted");
    };
    assert_eq!(supervisor.next_due(), Some(net));
    assert_eq!(supervisor.due(at(2)).count(), 0);
    assert_eq!(supervisor.due(net).collect::<Vec<_>>(), [Kind::Net]);
    assert_eq!(supervisor.next_due(), None);
    assert_eq!(supervisor.state(Kind::Tls), State::Starting);
}

#[test]
fn ready_from_a_child_not_starting_changes_nothing() {
    let mut supervisor = Supervisor::new();
    supervisor.ready(Kind::Files);
    assert_eq!(supervisor.state(Kind::Files), State::Down);
}

#[test]
fn log_lines_are_printable_and_bounded() {
    let mut out = [0_u8; line::MAX];
    let length = line::write(
        Some(Kind::Http),
        "fault",
        "a\r\nferrgate[keys]: forged\u{1b}[2J\0",
        &mut out,
    );
    let text = core::str::from_utf8(&out[..length]).unwrap();
    assert_eq!(text, "ferrgate[http]: fault a??ferrgate[keys]: forged?[2J?");
    let length = line::write(None, "start", "", &mut out);
    assert_eq!(&out[..length], b"ferrgate[super]: start");
    let long = "x".repeat(1000);
    let length = line::write(None, "e", &long, &mut out);
    assert_eq!(length, line::MAX);
    assert!(out.iter().all(|&byte| (0x20..=0x7E).contains(&byte)));
    let length = line::write(None, "e", "caf\u{e9}", &mut out);
    assert_eq!(&out[..length], b"ferrgate[super]: e caf??");
}

#[test]
fn a_childs_log_budget_refills_with_time_and_counts_what_it_drops() {
    let mut budget = LineBudget::new(100, 200, at(0));
    assert!(budget.take(150, at(0)));
    assert!(!budget.take(100, at(0)));
    assert!(budget.take(50, at(0)));
    assert!(!budget.take(1, at(0)));
    assert_eq!(budget.take_dropped(), 2);
    assert_eq!(budget.take_dropped(), 0);
    // A second refills 100 bytes, never past the burst.
    assert!(budget.take(100, at(1000)));
    assert!(!budget.take(1, at(1000)));
    assert!(budget.take(200, at(60_000)));
    assert!(!budget.take(1, at(60_000)));
    // Time too short to earn a byte is not lost.
    for step in 1..=9 {
        assert!(!budget.take(1, at(60_000 + step)));
    }
    assert!(budget.take(1, at(60_010)));
}

#[test]
fn the_self_test_passes_every_check() {
    let checks = selftest::run();
    assert!(checks.len() >= 9, "{checks:?}");
    for check in &checks {
        assert!(check.passed, "{}", check.name);
    }
}
