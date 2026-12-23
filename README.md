# RattleRoute

[![CI](https://github.com/jdot-dev/rattleroute/actions/workflows/ci.yml/badge.svg)](https://github.com/jdot-dev/rattleroute/actions/workflows/ci.yml)

**What happens if the gateway dies after your provider accepts a request?**

`rr` is a local Rust gateway for OpenRouter. It records an attempt on disk before sending a chat and checks the provider's model, token counts and zero cost before returning the answer. If the process dies between those steps, the next start sees an unfinished request and blocks further dispatch on that ledger.

## Try a crash recovery offline

On Linux, use Rust 1.89 or newer and a C toolchain. The demo uses a temporary ledger. It needs no keys, models or other services.

```sh
git clone https://github.com/jdot-dev/rattleroute.git
cd rattleroute
cargo build --locked --bin rr
rr=./target/debug/rr
"$rr" demo
```

```text
Offline demo (no provider requests)
New ledger      remaining=4 state=ready
After reopen    remaining=3 state=review
Retry blocked. The first request has no verified receipt.
```

The demo simulates the missing receipt. To see the failure with real processes, run the [test](src/tests/http.rs) that kills a worker after a loopback provider accepts its POST, then reopens the ledger and checks the dispatch count.

```sh
cargo test --locked --bin rr kill_after_upstream_acceptance_cannot_repeat_a_dispatch
```

## Ask without HK

With a [configured listener](docs/operations.md#serve-one-model) running, set `RR_MODEL` and `RR_CLIENT_KEY` in a separate client shell. This command sends one prompt to OpenRouter through the listener. Add `--json` to see the verified usage.

```sh
printf '%s\n' 'What is 18 plus 24? Reply in digits.' | ./target/debug/rr ask
```

To [reuse instructions](docs/operations.md#send-one-live-request), run `./target/debug/rr ask --system-file review.md < diff.txt`. Check that both files are safe to share with OpenRouter.

The client needs no provider key or ledger access. An [MCP host](docs/operations.md#use-an-mcp-client) can launch `rr mcp` and call `rr_ask`. Scripts and [HK](docs/hk.md) can use the same [HTTP contract](docs/operations.md#client-contract).

## What a request goes through

1. Authenticate the local client. Accept bounded, non-streaming text for one exact `:free` model per listener.
2. Read a fresh catalog quote. Require zero prices, disable provider fallback and set explicit zero price caps.
3. Lock in one attempt by syncing the debit to disk. Send one POST without redirects or automatic retries.
4. Check the receipt and sync the settlement before releasing the answer. An uncertain outcome leaves the debit pending.

The trade-off is availability. Even a lost reply to a successful request can stop a lane. An unchanged ledger constrains attempts across restarts. It cannot enforce an account-wide billing cap, guarantee external prices or recover a lost answer. Keep provider-side limits in place.

## Use it

| Goal | Guide |
| --- | --- |
| Start one listener, send a request and interpret the ledger | [Operations](docs/operations.md) and [Python client](examples/ask.py) |
| Divide a budget among several listeners | [Pool configuration](docs/operations.md#run-a-pool) |
| Use the gateway with an agent swarm | [HK walkthrough](docs/hk.md) |
| Check the policy with a second implementation | [Rattle source, proofs and tests](rattle/README.md) |

The HTTP server, storage and default policy run in Rust. The optional native Rattle checker can veto decisions. The proof covers selected policy rules under stated assumptions. Network behavior, storage durability and provider billing remain outside that proof.

## Project status

This is an alpha for a trusted local operator. The API accepts a narrow subset of chat completions. Streaming, tools, automatic model selection and paid fallbacks are unsupported.

RattleRoute began as the `omni-hk` addition to a local fork of [omniroute-rs](https://github.com/ngnawfal/omniroute-rs). It builds independently and retains compatible headers for [HK](https://github.com/jdot-dev/hk). The [Rattle toolchain](https://github.com/anthropics/rattle) is a separate project.

[Contributing](CONTRIBUTING.md) · [Security](SECURITY.md) · [MIT license](LICENSE)
