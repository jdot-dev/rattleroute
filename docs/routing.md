# Named routes

A client asks for an alias such as `private` or `cloud`. The operator chooses the accounts and models behind it. RattleRoute checks the requested features and each account's current allowance before sending the prompt. It never asks a model to classify the prompt.

## Run a local model

Build [the binary](../README.md#try-a-crash-recovery-offline) and start a trusted OpenAI-compatible local server. These examples use Bash on Linux. The sample assumes that server listens at `http://127.0.0.1:8080/v1`.

```sh
rr=./target/debug/rr
umask 077
dir=$(mktemp -d "$HOME/.rr-example.XXXXXX")
file="$dir/routes.json"
"$rr" routes example "$dir/attempts" > "$file"
"$rr" routes models "$file" workstation
```

Use a fresh directory for setup. Change the address in the file first if your server uses another port. The last command asks the server for its model list. Set `replace-with-local-model` to a model ID it returned. If your server does not offer a catalog, use its configured ID. Turn off `stream` if that model lacks streaming.

```sh
"$rr" routes init "$file"
"$rr" routes status "$file"
"$rr" routes explain "$file" private --tokens 512 --stream
```

Run `init` **once**. It refuses to replace a state file. Keep the original state path and account IDs when editing the manifest. Restart the listener to load changes.

For this local example, generate a new client key and start the listener as a background job. The example includes no provider credentials.

```sh
export RR_CLIENT_KEY="$(openssl rand -hex 32)"
export RR_PORT=20139
"$rr" routes serve "$file" &
listener=$!
```

Wait for the listening message. Verify that the server you started owns the port before sending credentials. In the same shell, run a request and stop the listener when finished.

```sh
printf '%s\n' 'Which planet is closest to the Sun?' | "$rr" ask --route private --json
kill "$listener"
wait "$listener" || true
```

You can also run `rr mcp --route private` from an MCP host with just the client key, port and optional `RR_MAX_TOKENS`. It exposes one tool, `rr_ask`, with `prompt` and optional `system` text. The caller cannot change the alias. A named request may use several providers. Allow up to 500 seconds for the client and disable host retries.

## Interpret a named-route refusal

An unsuccessful named-route HTTP response includes `error.diagnostic` with a
fixed reason, dispatch certainty, the number of this request's confirmed local
ledger debits (or `null` if unknown), and an optional `retry_after_seconds`.
`rr ask` prints the diagnostic as a JSON line on stderr, followed by its ordinary
failure guidance, and exits unsuccessfully without answer text on stdout.
`rr_ask` reports the same safe JSON as an MCP tool error. The existing HTTP
status, stage and broad error code are unchanged. For older listeners without
these fields the client falls back to conservative failure guidance.

- `not_dispatched`: no upstream response was obtained and no accepted send is
  known. A local rejection such as `output_limit` debits zero; a connection
  failure or closed lease after reservation can still consume a local debit.
- `upstream_response`: a configured destination replied. A 429 or explicit
  validation rejection may consume a local debit. This does not prove the
  provider ran inference or charged money.
- `uncertain`: inspect the route ledger; an attempt may still be pending.
  Never automatically retry. `null` means a local debit count was not verified.

When present, Retry-After is the last refused account's cooldown hint (seconds),
not permission to retry or proof another route will be eligible. Responses
never include provider error bodies, credentials, or prompt text.

## Choose destinations

The [starter manifest](../examples/routes.json) includes two cloud placeholders so you can preview filtering before sharing any data. Run `rr routes providers` to list the built-in addresses, APIs and [vendor references](../src/routes/providers.rs). These are configuration presets. A provider can restrict a model, API operation, region, plan or feature independently.

| Account form | Destination | What RR sends |
| --- | --- | --- |
| `"provider": "groq"` or another preset | Fixed vendor HTTPS base URL | Preset protocol and the referenced account key |
| `"api": "openai"` | Custom HTTPS API base | Bearer key and `POST /chat/completions` |
| `"api": "anthropic"` | Custom HTTPS API base | `x-api-key` and versioned `POST /messages` with a separate system field |
| `"api": "local"` | Trusted model on `http://127.0.0.1` | Chat Completions, optional bearer key |
| `"api": "relay"` | Local forwarding gateway such as OmniRoute | Chat Completions with that gateway's client key and model or combination ID |
| `"api": "checked"` | Separate [checked listener](operations.md#serve-one-model) on loopback under `/v1` | Its client key, an exact `vendor/model:free` and zero price caps |

For explicit `api`, supply `base_url` without a final slash, query, embedded credential or fragment. Include any API version prefix. For a preset, omit both `api` and `base_url`. Never point a route at itself or create a cycle through another proxy.

Keep account credentials in separate `RR_KEY_*` environment variables in the server process. Set each account's `key_env` to the variable **name**. A missing key disables that account. Duplicate secret values, duplicate variable names and reuse of the client key fail validation. Use a unique `RR_CLIENT_KEY` of 32–512 bearer characters. It grants access to all enabled aliases on this listener.

| Route access | Permitted targets | What the operator approves |
| --- | --- | --- |
| `local` | Local only | Inference on the trusted local server |
| `checked` | Local or checked | Local inference or a checked OpenRouter request |
| `unpriced` | Any configured type | External requests with no cost guarantee. Requires `--allow-unpriced` |

A checked target requires a separate running `rr serve` or pool lane. Supply its client key as an account key on the router. The checked lane keeps its own stricter ledger and exact model check. Only a validated response from that lane gets `rr.verified_zero=true`. A local, relay or direct model named `free` receives no such endorsement. The named listener cannot issue HK tickets. Use the [checked interface](hk.md) for HK gateway workers.

## Enable a cloud route

In a server-only shell, load the sample's `RR_KEY_GROQ` and `RR_KEY_MISTRAL` from your secret manager. Supply your client key separately. You can use only one key while configuring the other account. These optional **GET** requests contact the selected vendor, return the first catalog page when available and never submit a chat.

```sh
"$rr" routes models "$file" primary --allow-unpriced
"$rr" routes models "$file" alternate --allow-unpriced
```

Replace the two cloud model placeholders, confirm support for each advertised feature and set the limits. Inspect eligibility before serving.

```sh
"$rr" routes explain "$file" cloud --tokens 512 --tools --allow-unpriced
"$rr" routes serve "$file" --allow-unpriced
```

The opt-in flag goes last. Previewing a route reads the local manifest, state, environment and leases. It makes no inference or catalog call. Serving with the flag enables **all** unpriced routes in that file. Any authorized client can then send material to those providers and incur charges. Use a separate client shell with no provider credentials to run `rr ask --route cloud`.

## Pin a Claude route

The [Claude example](../examples/claude.json) sends buffered text to the Anthropic Messages API. The `claude` alias selects `claude-sonnet-5-5` and `claude-haiku` selects `claude-haiku-5-5`. Both share one account with a sample limit of 10 attempts per UTC day and two per minute. Each request has one destination and no fallback.

With `rr` on your path, load `RR_KEY_ANTHROPIC` from your secret manager in the server shell. Set a separate random `RR_CLIENT_KEY` as in the [local example](#run-a-local-model). Check [model IDs](https://platform.claude.com/docs/en/models/overview) and access for your account before serving. To change a model, update both `model` and `expected_model`.

```sh
umask 077
dir=$(mktemp -d "$HOME/.rr-claude.XXXXXX")
file="$dir/routes.json"
rr routes example "$dir/attempts" --claude > "$file"
rr routes init "$file"  # once
rr routes explain "$file" claude --allow-unpriced
rr routes serve "$file" --allow-unpriced
```

After the listener starts, use a separate shell with only the client key and `RR_PORT=20139` exported. The following request can incur charges. Use `--route claude-haiku` to select Haiku.

```sh
printf '%s\n' 'In one sentence, what is a rolling limit?' | rr ask --route claude --json
```

For a relay such as OmniRoute, configure a trusted loopback `relay` account and its client key. Set `model` to the ID the relay accepts, for example `anthropic/claude-sonnet-5-5`, and `expected_model` to the exact ID it reports, such as `claude-sonnet-5-5`. Enable streaming and tools only if the relay supports them.

The optional `expected_model` checks the reported ID on each answer or stream event. A relay's empty transport keepalive carries no answer and is ignored. A missing, duplicate or different ID leaves the attempt pending with no replay. Buffered requests return HTTP 502 with `unverified_upstream_model`. A stream can end after partial output without `[DONE]`. This check depends on honest reporting by the upstream service. Checked OpenRouter targets already enforce their own model and reject this setting.

## Selection and limits

- An account has one active attempt at a time across all aliases. Set `daily` to 1–1,000,000 attempts per UTC day and `rpm` to 1–600 per rolling 60 seconds. Every dispatch consumes one attempt, including failures. These limits are local to this state file. Use provider-side controls for spending and account-wide usage.
- Each route has an `id`, `access` and ordered `targets`. A target specifies `account`, `model` and `max_tokens` from 1 to 65,536. Checked targets allow at most 4,096. Optional `max_input_bytes` applies to the encoded incoming JSON, up to 128 KiB. It is a byte limit, independent of a model's token context.
- Each target must explicitly enable `stream` and `tools` when supported. Set `completion_tokens` to send the output limit as `max_completion_tokens`. These three switches default to false and are unavailable on checked and Anthropic targets.
- Lower `priority` wins, starting at zero. At equal priority, the default `balanced` selects the least recently attempted account. Set `strategy` to `priority` for stable manifest order independent of recency (including ties), `latency` to try unseen accounts first and then favor lower smoothed completion times, or `round-robin` for a persistent independent rotation per route **and priority tier**. Balancing and latency use recorded account history, including other aliases. Every strategy uses the exact same access, capability, lease, pending, cooldown and quota checks.
- In `round-robin`, the next eligible target follows the last durably reserved account/model of that alias and priority tier in manifest order, wrapping to the first member. Blocked members are skipped, and a different alias's usage affects shared account eligibility but cannot advance this alias's rotation. A fallback to another priority tier advances only its own tier. Before each possible POST, the router persists the position with the pending account debit in the **same** state replacement. A definite refusal, unknown result, cancellation or later manual review never rolls back a consumed position. A pre-reservation rejection and every status/explain/catalog read consume no position. If the remembered member is removed, renamed or moved to a different tier, rotation for its former tier starts at the first remaining eligible member; this never resets account history. The protected live status and explain response expose `round_robin` (last reserved account/model/attempt by priority) for operator verification.
- `max_attempts` defaults to one. Raise it to at most four within the target count to permit fallback to a **different account** after a definite refusal. An eligible fallback receives the same prompt. A missing key, expired lease, unsupported capability, cooldown or exhausted budget skips a target before dispatch.
- Account `lease` optionally points to a private JSON file containing `revision` and Unix `expires_at` in seconds. Expiry or a detected change closes that grant until restart. The optional [Rattle checker](../rattle/README.md) can veto budget allocation, window and lease decisions. Network handling, target ranking and persistence run in Rust.

The manifest allows 128 accounts, 2,048 routes, 128 targets per route and 4,096 targets in total. Route and account IDs use 1–64 ASCII letters, digits, dots, hyphens or underscores and start with a letter or digit. Use absolute paths. The manifest, state and leases each require a single regular file with mode `0600` in a canonical directory with mode `0700`, under the same owner.

## HTTP clients

Use the configured loopback port with `Authorization: Bearer <client-key>`. Omit query strings and HK tickets. Browser `Origin` headers are refused except for the read-only shape preview POST with an exact `http://127.0.0.1:<port>` origin and matching Host. There is no CORS or cookie-based authorization; inference still rejects browser origins.

| Method | Effect |
| --- | --- |
| `GET /v1/models` | List aliases with at least one locally eligible target. |
| `GET /v1/models/{id}` | Retrieve an eligible alias, or 404 if it is unavailable/unknown. |
| `GET /v1/combos` | Read a client-facing, flat alias projection. No internal account IDs, endpoint URLs, credential references or quota details. |
| `GET /v1/routes` | Inspect eligibility, counters, pending attempts and recent outcomes. |
| `POST /v1/routes/explain` | Evaluate a metadata-only request shape against the same live selection policy, without sending a prompt or creating a debit. |
| `POST /v1/chat/completions` | Submit one JSON request using an alias in `model`. |

```json
{
  "model": "private",
  "messages": [{"role": "user", "content": "Summarize this change in one sentence."}],
  "max_tokens": 128,
  "stream": true,
  "stream_options": {"include_usage": true}
}
```

Send 1–128 text messages with optional leading `system`, ending in `user` or a matched `tool` result. Use one choice, optional `temperature` from 0 to 2 (up to 1 for Anthropic) and either `max_tokens` or `max_completion_tokens` (default 384). Function definitions, tool choice, assistant calls and matched results are supported on tool-enabled targets. RR never executes a function. Validate its name, arguments and authorization in the client. Images, arbitrary provider parameters and the Responses API are outside this contract.

Buffered answers include `rr.route`, `rr.account`, `rr.attempts`, `rr.requested_model`, `rr.provider` when set, `rr.api` and `rr.verified_zero`. The top-level `model` comes from the upstream reply. Successful responses carry `x-rr-stage`, `x-rr-account` and `x-rr-attempt`. For streaming, expect single-line OpenAI-style SSE data events. Text and tool fragments can arrive before settlement. Only `data: [DONE]` signals a completed stream.

Pinned answers also include `rr.expected_model`. Use `rr.timing_ms` on a buffered answer to locate time spent inside the listener.

| Field | Interval |
| --- | --- |
| `before_send` | Reading the request, checking eligibility, recording the debit and any earlier attempts |
| `upstream` | Sending the final request through reading its full reply, including any relay time |
| `after_read` | Checking the reply and recording the outcome |
| `total` | Sum of those intervals, excluding client startup and delivery back to the client |

Status and model discovery are snapshots. By default, `rr routes status FILE` and `explain FILE ID` inspect disk without contacting the listener. A persistent pending debit cannot distinguish a live request from an orphan, so its `pending_state` is `pending_unknown`; it remains blocked. Use `rr routes status FILE --live` with the client key for the trusted running listener on the manifest's port. This makes only an authenticated loopback GET of `/v1/routes`, checks the reported state-path fingerprint, and uses the running listener's actual access policy (no `--allow-unpriced` flag). A failed live query exits nonzero without substituting a disk snapshot. Verify the listener before sending its client key. The state-path fingerprint is not authentication or a guarantee that an edited manifest matches the running configuration.

The JSON view states its `source` (`live` or `disk`), `observed_at` and `state_updated_at` (Unix seconds). In a live view, `pending_state` is `busy` while a request owns the permit and `review` if it does not. It is reported independently of a target's first blocking reason. Any pending attempt stays debited and ineligible until settled or explicitly reviewed. Use disk-only `explain` with `--tokens`, `--bytes`, `--tools` or `--stream` to check a specific request shape. Counters repeat across aliases sharing one account. Count an account once. `usage_reports` records how many completed responses contributed to the token totals. Missing usage is unknown.

### Inspect a combo before dispatch

For a named route `work`, send only this shape to `POST /v1/routes/explain`:

```json
{"model":"work","max_tokens":384,"input_bytes":4096,"tools":true,"stream":false}
```

The model is the configured route ID, not a provider model override. Only `model` is required. The output limit defaults to 384; optional `input_bytes` is the full expected encoded chat request in bytes (1–131072; omit if unknown); `stream` and `tools` default false; optional `temperature` is 0–2. No messages, arbitrary provider parameters, access override or credential are accepted. The response includes `requirements`, `selected`, ordered candidates and reasons, actual access policy, `sequence`, `source` and observation times; `reservation:false` means no debit or dispatch. Even a successful preview with a selected model cannot promise later availability: the real request is validated again and reserves its own durable debit. When a route is known but no target qualifies, the response is 200 with `selected:null`. An unknown alias returns 404. Invalid shape returns 400; preview body is capped at 4096 bytes.

`GET /v1/combos` uses OmniRoute's client-facing flat `object:list` projection (`name`, `strategy`, model steps, `accountPinned`); it does **not** import nested combos or implement every OmniRoute strategy. It lists configured aliases in priority order for each route, with `rr.available` at the current generic eligibility snapshot. It conservatively reports the gateway's unproven/nonadvertised vision, reasoning and caching capabilities as false; `rr.tools` and `rr.stream` are true only when every declared target supports them. A configured alias is not a proof of provider health. Use the shape preview and live route status to understand blocking. No account names or private connection details are required by this client-facing projection.

## Recover a pending attempt

A connection failure, expired grant before send, explicit direct 401/403/429 or checked pre-dispatch refusal can allow a different account to be tried. The router observes `Retry-After` on eligible refusals. A direct validation rejection consumes its attempt and ends that request. Relay HTTP errors, server failures, malformed responses and incomplete streams can leave an attempt pending. Never automatically replay a POST after a timeout, disconnect or missing completion marker.

1. Inspect `rr routes status "$file" --live` (or authenticated `GET /v1/routes`) while running. A busy account may still finish. Stop the listener after work drains.
2. Run `rr routes status "$file"`. This disk view cannot certify whether the process has stopped; confirm that independently. Check the affected account, pending attempt number and provider records. A pending account is blocked across every alias. Other eligible accounts can take new work.
3. Once you have reconciled the outcome or accepted the unresolved risk, run `rr routes ack "$file" ACCOUNT ATTEMPT` while stopped. Supply the exact account and number. The debit stays counted. The command neither resends the prompt nor recovers the answer.

Round-robin uses an optional `round_robin` map in the existing checksummed RR1 state body. Empty maps are omitted, so all legacy RR1 files without cursors remain readable and unchanged. After any round-robin debit, pre-round-robin binaries reject the unfamiliar field and must **fail closed**. Do not downgrade them onto the new file, delete state, restore an old allowance, or manually remove a cursor to force startup. Use an up-to-date compatible reader for recovery and retain the current durable snapshot and any pending debit. No checked HK1 journal format changes.

On storage errors, preserve the files and investigate first. Never delete state to clear a block. The state contains counters and outcomes, without API keys, prompts or replies. It relies on a trusted local filesystem and clock. See [deployment assumptions](../SECURITY.md).
