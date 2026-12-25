# RattleRoute

> **Offline-verified operator parity review candidate.** 92 Rust tests passed including trusted HK/Rattle fixtures; browser and terminal draft workflows verified using disposable loopback data. This is not a production rollout. See [verification gates](docs/wave2-verification.md).

[![CI](https://github.com/jdot-dev/rattleroute/actions/workflows/ci.yml/badge.svg)](https://github.com/jdot-dev/rattleroute/actions/workflows/ci.yml)

**Give a chat client one model name and control where its prompts can go.**

RattleRoute is a loopback inference gateway written in Rust. An operator can keep a route local, choose among cloud accounts or require a checked zero-cost OpenRouter receipt. Each attempt reaches disk before the request leaves. If a provider accepts a request and the gateway dies, the unfinished attempt survives the restart.

| Goal | Start here |
| --- | --- |
| Route by model capabilities, remaining requests or latency | [Named routes](docs/routing.md) with `rr routes serve` |
| Give clients a pinned Sonnet or Haiku alias | [Claude routes](docs/routing.md#pin-a-claude-route) with `rr routes example STATE --claude` |
| Check an exact OpenRouter model, price and receipt | [Checked gateway](docs/operations.md) with `rr serve` |
| Give an HK swarm a shared checked allowance | [HK walkthrough](docs/hk.md) with `rr serve` or `rr serve-pool` |

Named routes support OpenAI-style Chat Completions and buffered Anthropic Messages. The [endpoint presets](src/routes/providers.rs) include links to vendor documentation. A preset supplies an address and protocol. Your account determines access, pricing and model availability.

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

## Try named routes

Generate a [starter manifest](examples/routes.json) and inspect it offline. The sample keeps its cloud route disabled. Replace the example model IDs and local address before serving.

```sh
umask 077
d=$(mktemp -d)
"$rr" routes providers
"$rr" routes example "$d/attempts" > "$d/routes.json"
"$rr" routes init "$d/routes.json"
"$rr" routes explain "$d/routes.json" private --stream
```

The [routing guide](docs/routing.md) walks through a live local request, credentials, streaming, tool calls and recovery. After setup, clients can use `rr ask --route private`, `rr mcp --route private` or HTTP. Keep the state file across restarts.

## Operator interfaces

Each interface reads the same named-route planner and account ledger. Start the named listener from your private manifest using `rr routes serve FILE` with its client key in the environment. Confirm the listener owns its loopback port before entering the key in either browser interface.

- Desktop [web dashboard](docs/web-dashboard.md): `http://127.0.0.1:<port>/dashboard/`, including live routing metadata previews.
- Standalone [mobile operator app](docs/app.md): `http://127.0.0.1:<port>/app/`, including responsive routes and account views.
- [Terminal dashboard](docs/terminal-ui.md): `rr routes tui FILE` for disk state or `rr routes tui FILE --live` for the running listener. Add `--once` for a noninteractive report.
- [Routing compatibility](docs/omniroute-parity.md): authenticated aliases, flat combos, priority and durable round-robin, and metadata-only explain API.
- [Route drafts](docs/config-draft.md): validated revision-bound previews and separate create-only offline staging; no live activation.

The operator views are read-only. They do not dispatch inference, edit configuration, store provider credentials, acknowledge pending debits or estimate billing. The web preview sends only bounded request shape metadata. The standalone app is browser-installable on supported platforms, not a packaged native application. This is an operational parity slice, not yet a production replacement for all OmniRoute/OmniRoute-RS integrations.

## Ask the checked gateway without HK

With a [configured listener](docs/operations.md#serve-one-model) running, set `RR_MODEL` and `RR_CLIENT_KEY` in a separate client shell. This command sends one prompt to OpenRouter through the listener. Add `--json` to see the verified usage.

```sh
printf '%s\n' 'What is 18 plus 24? Reply in digits.' | ./target/debug/rr ask
```

To [reuse instructions](docs/operations.md#send-one-live-request), run `./target/debug/rr ask --system-file review.md < diff.txt`. Check that both files are safe to share with OpenRouter.

The client needs no provider key or ledger access. An [MCP host](docs/operations.md#use-an-mcp-client) can launch `rr mcp` and call `rr_ask`. Scripts and [HK](docs/hk.md) can use the same [HTTP contract](docs/operations.md#client-contract).

## How a checked OpenRouter request works

1. Authenticate the local client. Accept bounded, non-streaming text for one exact `:free` model per listener.
2. Read a fresh catalog quote. Require zero prices, disable provider fallback and set explicit zero price caps.
3. Lock in one attempt by syncing the debit to disk. Send one POST without redirects or automatic retries.
4. Check the receipt and sync the settlement before releasing the answer. An uncertain outcome leaves the debit pending.

The trade-off is availability. Even a lost reply to a successful request can stop a lane. An unchanged ledger constrains attempts across restarts. It cannot enforce an account-wide billing cap, guarantee external prices or recover a lost answer. Keep provider-side limits in place.

## Use it

| Goal | Guide |
| --- | --- |
| Inspect routes, serve model aliases and recover pending attempts | [Routing](docs/routing.md) |
| Start one checked listener, send a request and interpret the ledger | [Operations](docs/operations.md) and [Python client](examples/ask.py) |
| Divide a budget among several listeners | [Pool configuration](docs/operations.md#run-a-pool) |
| Use the gateway with an agent swarm | [HK walkthrough](docs/hk.md) |
| Check the policy with a second implementation | [Rattle source, proofs and tests](rattle/README.md) |

The HTTP server, storage and default policy run in Rust. The optional native Rattle checker can veto decisions. The proof covers selected policy rules under stated assumptions. Network behavior, storage durability and provider billing remain outside that proof.

## Project status

This is an alpha for a trusted local operator. Named routes can stream text, relay function calls and select eligible accounts. Cloud routes marked `unpriced` require explicit opt-in and can incur charges. The checked OpenRouter gateway keeps its narrower text-only contract and separate ledger.

RattleRoute began as the `omni-hk` addition to a local fork of [omniroute-rs](https://github.com/ngnawfal/omniroute-rs). It builds independently and retains compatible headers for [HK](https://github.com/jdot-dev/hk). The [Rattle toolchain](https://github.com/anthropics/rattle) is a separate project.

[Contributing](CONTRIBUTING.md) · [Security](SECURITY.md) · [MIT license](LICENSE)
