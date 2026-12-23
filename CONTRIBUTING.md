# Working on RattleRoute

Run the default suite on Linux with stable Rust. Use a synthetic catalog and a loopback mock for provider changes. The default tests and CI need no API keys, external inference, HK or Rattle installation.

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo run --locked --bin rr -- demo
```

CI also checks Rust 1.89. With Python 3, exercise the one-shot client against a mock.

```sh
cargo test --locked --bin rr standalone_client_sends_one_chat -- --ignored
```

With a trusted HK binary that supports `swarm init --gateway-model`, check that the standalone client and an HK task consume the same two-request allowance.

```sh
HK_TEST_BINARY=/absolute/path/to/hk cargo test --locked --bin rr hk_generated_plan -- --ignored
```

## Pick a boundary to test

- [Named routes](src/routes) share quotas across aliases. Exercise filtering, conservative failover, redaction, restart behavior and both clients. Add first-party endpoint references for presets. Test new wire behavior on loopback.
- [Wire format](src/wire.rs) checks requests, catalog entries and replies. Add a case for both the accepted input and the nearest ambiguous one.
- [Ledger](src/ledger.rs) owns the durable debit and settlement. Test how many POSTs reach the mock, what survives a restart and whether the client sees any text.
- [Admission](src/admission.rs) and [pool](src/pool.rs) manage tickets, rate capacity and lane ownership. Exercise stale planning data and competing requests.
- [Policy](src/policy.rs) has a matching [Rattle implementation](rattle/src/lib.rt). For rule changes, update both implementations, contracts and comparison vectors. Include the [verification results](rattle/README.md).

Use temporary private directories and ephemeral ports. Include the observable behavior and tests in a pull request. Report vulnerabilities [privately](SECURITY.md).
