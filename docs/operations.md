# Running the checked OpenRouter gateway

This guide covers `rr serve` and `rr serve-pool`. For local models, multiple providers, streaming or tool calling, use the [named route guide](routing.md).

The examples use `rr=./target/debug/rr` from the [source build](../README.md#try-a-crash-recovery-offline). A lane is one listener with one model, one client key, one ledger and at most one request in flight.

## Practice without credentials

Run this in a disposable shell. `example/model-a:free` is a placeholder. Both commands are offline.

```sh
umask 077
rr=./target/debug/rr
dir=$(mktemp -d)
export RR_LEDGER="$dir/requests.ledger" RR_MAX_REQUESTS=4
export RR_MODEL=example/model-a:free
"$rr" init
"$rr" status --json
```

Expect `remaining` to be 4, `pending` to be false and `state` to be `ready`. The ledger binds the model and limit at creation. Repeating `init` cannot reset it. Exit this shell before configuring a live lane.

## Serve one model

Use a persistent private directory on a local filesystem. The path must be absolute with a canonical parent. The directory must have mode `0700`. The ledger, lease and pool manifest must be regular files with mode `0600`, one hard link and the same owner as their parent. Avoid symlinks.

In the server shell, set `RR_MODEL` to the exact ID you chose, such as `vendor/model:free`, without an `openrouter/` prefix. Confirm its current availability and account limits independently. Set the request limit once, from 1 to 256. The default is 16.

```sh
umask 077
rr=./target/debug/rr
mkdir -p "$HOME/.local/state/rattleroute"
export RR_LEDGER="$HOME/.local/state/rattleroute/requests.ledger"
export RR_MAX_REQUESTS=4
test -n "$RR_MODEL" && "$rr" init
```

Have your secret manager supply two distinct environment variables to the server. Use `RR_OPENROUTER_KEY` for the provider key and `RR_CLIENT_KEY` for an independently generated random client secret. Each must be 32–512 characters from ASCII letters, digits or `-._~+/=`. Never put their values in a manifest, command line or ticket.

Run `"$rr" serve` in the foreground. The listener binds `127.0.0.1:20138`. Set `RR_PORT` to change the port. On restart use the same model, limit and ledger and run `serve` directly.

### Send one live request

In a separate terminal, supply `RR_CLIENT_KEY`, `RR_MODEL` and the matching `RR_PORT` if changed. Keep the provider key in the server process. Only send material cleared for external inference.

```sh
printf '%s\n' 'What is 18 plus 24? Reply in digits.' | ./target/debug/rr ask --json
```

`rr ask` sends stdin as one user message in a single POST to the loopback listener. To reuse instructions, add `--system-file PATH`. The file becomes the first message with role `system`. Stdin follows with role `user`. The listener may forward both texts to OpenRouter and its selected provider.

```sh
./target/debug/rr ask --system-file review.md --json < diff.txt
```

Use a regular file for the instructions. The client rejects symlinks. Both inputs must contain nonblank UTF-8 text. The client preserves whitespace and rejects the request locally if the complete JSON, including escaping, exceeds 128 KiB.

`RR_MAX_TOKENS` defaults to 384 and accepts 1–4096. The client checks the settlement stage, model, usage and cost before printing. Omit `--json` for plain text. Model output remains untrusted.

An error leaves stdout empty unless the output stream itself failed. The client never retries. For uncertain outcomes, [inspect the ledger](#when-a-request-fails). For a minimal HTTP example using only the Python standard library, see [ask.py](../examples/ask.py).

### Use an MCP client

Start [one listener](#serve-one-model) first. In your MCP host, choose the stdio transport, set the command to the absolute path of `rr` and set the arguments to `["mcp"]`. Pass only the client settings from your environment.

| Variable | Value |
| --- | --- |
| `RR_MODEL` | The listener’s exact `vendor/model:free` ID |
| `RR_CLIENT_KEY` | The listener’s client secret, injected at launch |
| `RR_PORT` | Optional, defaults to 20138 |
| `RR_MAX_TOKENS` | Optional, defaults to 384 |

The host discovers one tool, `rr_ask`. Listing tools makes no provider call. **Invoking the tool sends the supplied text to the gateway for cloud inference** and can spend one request. Review both fields before sending.

```json
{"prompt":"What is 18 plus 24?", "system":"Reply in digits."}
```

`system` is optional inline text. The caller cannot choose files, credentials, routes or limits. A successful call returns the same structured JSON as `rr ask --json`. Treat the answer as untrusted data. The client accepts one request at a time and never retries. Allow for the 75-second HTTP timeout. If the host disconnects or the outcome is unclear, [check the ledger](#when-a-request-fails) before trying again.

### Client contract

Use exactly one `Authorization: Bearer …` header. Omit query strings and `Origin`. The process allows 30 authenticated attempts per rolling minute, including catalog checks. The rate window is in memory. It is separate from the persistent dispatch allowance.

| Request | Expected behavior |
| --- | --- |
| `GET /v1/models` | Checks the provider catalog, returns the exact model and an `hk` planning object. No chat debit. |
| `POST /v1/chat/completions` | Checks a fresh quote even after a successful GET. A settled answer has `x-hk-stage: settled`. |

The `hk` and `x-hk-stage` names are part of the wire format. Any client can use them without installing HK.

Use [the sample request](../examples/ask.py) as the schema. Send JSON up to 128 KiB and prefix the model with `openrouter/`. Supply 1–64 nonempty text messages using `system`, `assistant` or `user`, ending with `user`. Set `max_tokens` to 1–4096. Optional `temperature` is between 0 and 2. Include the sample's `stream`, `provider` and `usage` fields exactly. Unknown request fields are rejected.

## When a request fails

Read `x-hk-stage` together with `x-hk-code`. A missing response or stage leaves the outcome uncertain. **Do not replay a timed-out POST automatically.**

| Stage | Action |
| --- | --- |
| `refused` | This request was refused before dispatch. Check the code. A `review` code refers to an earlier debit. A `stale` ticket requires a new plan. |
| `pending` | An attempt was debited and its result could not be verified. Stop the lane and reconcile provider records. |
| `unknown` | A storage operation failed. Preserve the files and check the filesystem and provider records. |

Stop the server before `"$rr" status --json`. The command takes the same exclusive lock. `ready` permits further dispatch, `exhausted` ends the allowance, and `review` marks an unsettled debit. The ledger records the model, limit and a sequence of debits (`D`) and verified zero-cost settlements (`Z`). It stores neither prompts nor replies. A pending ordinal identifies a journal entry and cannot identify the originating client by itself.

There is no automatic refund, reset or repair. Preserve a disputed ledger. If you authorize a new allowance after reconciliation, give it a distinct path and account for all earlier attempts. Copying or rolling back a ledger defeats the bound.

## Replacing a legacy checked HK gateway

An older `omniroute-hk` listener uses the HK1 journal format and the checked API. Use `rr serve`, not the named-route listener, as its replacement. The environment prefix changes from `HK_GATEWAY_` to `RR_` (including the checker and lease configuration where supported). Keep the same journal, model, request limit and verifier requirements. Do not initialize a new allowance merely because the binary changes.

To check two binaries without touching an operational journal or sending inference, run the disposable fixture:

```sh
python3 tests/legacy_hk_journal.py --legacy /absolute/path/to/omniroute-hk \
  --rr /absolute/path/to/rr
```

This checks creation and rollback across ready, partially settled, exhausted and pending journals, and rejection of malformed journals or changed model and limit. It only runs the binaries' offline journal commands in a temporary directory with a minimal environment. It is not a live replacement test. Some legacy binaries expose only textual ledger status; use `--ledger-status` for those.

Drain and stop the old listener before switching the launcher. Verify the unchanged journal again with the new binary and obtain fresh planning tickets if the client uses them. If rollback is needed, stop the new listener first and point the old launcher at the current journal. Never restore an older copy. A pending debit remains pending and must be reconciled before dispatch. This applies only to the checked HK gateway, not the full OmniRoute service.

## Run a pool

Start from [lanes.json](../examples/lanes.json). Place your edited copy in a private directory. The manifest names environment variables for secrets. Set a total limit of 1–256, then assign at most that many attempts across 1–16 lanes. Give every lane a separate port, client secret, ledger and lease. Provider keys may be shared. Initialize each ledger once with `rr init` and the matching `RR_MODEL`, `RR_MAX_REQUESTS` and `RR_LEDGER`.

Each lease is a private JSON file of at most 512 bytes with a revision and a future Unix time in seconds. For example, inside the private directory, create a one-hour grant at a **new** path.

```sh
(umask 077; set -C; printf '{"revision":"trial-1","expires_at":%s}\n' \
  "$(( $(date +%s) + 3600 ))" > grant-A.json)
```

Use a unique grant file for each lane. A change, deletion or expiry observed by the process closes that grant until restart. An in-flight request may still finish. A single lane can opt in with `RR_LEASE`. Unset it for pools.

Use `rr pool-status /absolute/path/lanes.json` while stopped, then `rr serve-pool /absolute/path/lanes.json` with all named keys available. All listeners share the minute limit. Each keeps its own ledger, so an unsettled debit stops only that lane.
