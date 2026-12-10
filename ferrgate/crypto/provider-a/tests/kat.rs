//! Provider A's known answers, as a host test: the same self-test a process
//! runs before READY.

#[test]
fn provider_a_gives_every_known_answer() {
    assert_eq!(
        ferrgate_provider_a::self_test(&ferrgate_provider_a::PROVIDER),
        Ok(())
    );
}
